//! `jobs.complete_linked_step` — a closing Job completes the open step
//! it was authorized by, on the Job its declared edge names.
//!
//! The gap this closes: `ship-a-change` declares a `backlog_item` job
//! edge at the Job's metadata (migration 104, dialed to `abort` by
//! 105), pointing at the `user-feedback` packet the change answers.
//! Nothing read it. So a change could be scoped, built, gated,
//! reviewed, merged, deployed and observed working while the feedback
//! packet that asked for it sat at `submitted` — sixteen of them, on
//! 2026-08-11. The loop closed only when a person remembered.
//!
//! David ratified the rule this implements: "Once the user feedback
//! results in either a shipped change or some other terminal state, it
//! can be closed without the filer approving." So the system completes
//! the branch step triage opened, and the Workflow's own `ready_when`
//! does the rest — `closed` fires off `steps.investigate.done OR
//! steps.design-review.done OR steps.build.done OR
//! steps.needs-info.done`. Nothing here knows the feedback Job closes;
//! it completes a step, and the state machine draws the conclusion.
//!
//! ## Why this is a handler and not feedback-specific code
//!
//! Every noun is a rule arg. The handler knows "follow the edge named
//! by `link`, complete whichever of the steps named by `steps` is open
//! on the far end, stamp the evidence under `evidence_key`" — which is
//! a shape, not a policy. Which edge, which steps, and which Workflows
//! it applies to are the rule row's business (migration 117). Point it
//! at a different edge and it answers a different obligation.
//!
//! Rule shape:
//! ```toml
//! [[rule]]
//! on_event = "jobs.job.closed"
//! when = "kind = \"ship-a-change\" AND outcome = \"merged\""
//! [[rule.do]]
//! handler = "jobs.complete_linked_step"
//! args = { link = "\"backlog_item\"", steps = "\"investigate,design-review,build\"" }
//! ```
//!
//! ## Routing (v3, dda0713c)
//!
//! A car parked with `--park-backlog-item` names a `backlog-item`
//! whose triage nobody has done — the route asks an operator to
//! measure a claim, and a car that landed and was PROVEN (ship-a-
//! change's `merged` terminal is `ready_when = "steps.proven.done"`,
//! so this close is that moment) is the measurement. Five items were
//! closed by hand that way in one night. The optional `route` arg is
//! that routing as data: `{"kind", "step", "metadata"}` — the kind
//! whose triage vocabulary it speaks, the routing step, and what that
//! step requires at done. When none of `steps` is open and the
//! routing step is, the handler completes it, re-reads the packet,
//! and completes the branch the fork opened. Any other kind keeps the
//! v2 answer (a noop note): a filer's decision is theirs.
//!
//! ## One route per kind (v4, 1c704bb8)
//!
//! `route` is a LIST — a JSON array of the object above, one entry per
//! kind — and the single object is still accepted as a list of one. v3
//! named `backlog-item` alone and left `user-feedback` to its filer;
//! that held for feedback nobody had acted on, and inverted the moment
//! a car was PARKED AGAINST the packet: the build decision was made by
//! whoever linked the car, the landed and proven car is the evidence,
//! and David ratified exactly this close ("once the user feedback
//! results in a shipped change it can be closed without the filer
//! approving"). On 2026-09-14 his own feedback 9827c699 had its car
//! landed and proven inside seventy minutes and stayed open at triage
//! while the obligation wrote a noop on the car — closed by hand ten
//! minutes after the proof, the act this rule exists to remove. The
//! handler matches the packet's kind against the list; a kind no entry
//! names still keeps the v2 answer.
//!
//! ## Saying so on BOTH ends (ca76d8f9)
//!
//! When the obligation can act on neither the branch nor the route, the
//! note lands on the car AND on the item. It used to land only on the
//! car, so the ITEM — the side that still reads as unfinished work, and
//! the side whoever triages it next opens — carried no trace that a
//! change answering it had shipped. "A component that waited instead of
//! speaking" is the shape CLAUDE.md §Diagnosis names, and the item is
//! where that silence was paid for. The common case is fixed upstream
//! of this handler now: a park states the item's route when it files the
//! car (`boss_jobs::car::triage_on_park`), so what reaches here is the
//! residue that remains — an item a person routed somewhere this
//! obligation cannot act, or a kind whose triage is not its to make.
//!
//! ## Reading the answer (v5, 05d301be)
//!
//! A closing packet may carry the FACTS the step needs — an ops-request
//! whose verb read something back from a host — and until this version
//! the only substitutions were the car's own (`{branch}`, `{car}`,
//! `{title}`). The tag-release verb prints `tag-release: v1.2.3 at
//! <sha> (packet <id>)` as its last line, the release packet's `tag`
//! step requires exactly `tag` and `sha`, and "never a sha you did not
//! read from git" is that step's own procedure. Two optional args, in
//! `ops.judge`'s vocabulary so a rule author learns one:
//!
//! - `verb` — the closing packet's `metadata.verb` must equal it, or
//!   the close is not this rule's (every answered ops-request fires a
//!   `kind = "ops-request" AND outcome = "answered"` rule; the closed
//!   marker carries no metadata to select on).
//! - `verdict_pattern` — a regex with NAMED groups over the closing
//!   packet's `execute` step `output`; the LAST matching line is the
//!   answer, and each group substitutes `{name}` in `done_metadata`
//!   beside the car facts. No line matching means the verb did not
//!   answer (a refusal prints `REFUSED`, which no answer pattern
//!   matches): the obligation completes nothing and notes why on both
//!   ends, the way a dead link is noted. A pattern that is not a regex
//!   is rule authoring — `Permanent`, never retried.
//!
//! ## Reading the failure (v6, f47861a5)
//!
//! An ops-request closes `answered` when its verb RAN — the runner
//! records how it went as `exit_code` on the execute step, and nothing
//! in v5 read it. Measured 2026-09-19 on publish 254177e2: the
//! publish-github-pr verb printed `FAILED — … dubious ownership …`,
//! exited 1, and its request closed `answered`; v5 found no answer
//! line, noted the noop on both ends, and the publish's open-pr step
//! sat `ready` for five hours with nothing on it and no packet filed —
//! the yard drew a healthy publish. One optional arg:
//!
//! - `on_failure = "annotate-and-alert"` — when the closing packet's
//!   execute step records a non-zero exit, the step on the far end is
//!   NOT completed (it is not done) and NOT left alone: the verb's
//!   last FAILED line lands on it as `failed` (with `failed_exit`,
//!   `failed_source` = the request, and `alert`), and an URGENT
//!   backlog-item naming the verb, the request and the line is filed
//!   to the platform owner through the door every alarm handler uses.
//!   One alert per failed request (`for_request` dedups while open),
//!   and since fd808d90 one per troubled STEP: an open alert the same
//!   verb filed for the same step of the same packet is reused, so a
//!   verb re-filed on a clock that keeps failing is one alert, not one
//!   per firing.
//!
//! ## The mode is the DEFAULT (v7, f47861a5)
//!
//! v6 shipped it opt-in, and opt-in covered the two rules whose author
//! had just watched the silence — and no other. The release rule
//! (`complete-release-tag-on-tag-release-answered`, landed the day
//! before) names no mode, so a `tag-release` that ran and FAILED
//! matched no answer line, wrote v5's dead-link note on both ends, and
//! left the release packet's `tag` step `ready` with nothing on it: the
//! measured shape of this packet on another verb, another protocol and
//! another step. A behaviour every rule author must remember to ask for
//! is the defect (CLAUDE.md §9a), and the default that makes a failure
//! loud is the one to make free. So `on_failure` is now an OPT-OUT: a
//! rule whose linked step is genuinely not troubled by its verb failing
//! writes `on_failure = "note"` and gets v5's answer; everything else,
//! including every rule written from here on, troubles the step it
//! would have completed. Only a closing packet with an `execute` step
//! recording a non-zero exit is a failure at all, so the rules that
//! react to a car, a gate-run or a design are untouched.
//!
//! ## Where the edge LIVES (v7, dd6d44b7)
//!
//! Every version above reads the link off the closing packet's JOB
//! metadata, which is where a car declares its `backlog_item` and
//! where `boss gate` stamps a gate-run's `agent_run`. One shape of
//! edge cannot live there: the one that names which agent-run is
//! executing a particular STEP. A packet hosts a run per step — the
//! page march dispatches `measure` and `file` on the same page-audit —
//! so a single job-level key could not say which, and an analyst run
//! (a measure, a draft, a judgement) ships no car and launches no
//! gate, so neither landing rule can ever fire for it. Until this
//! version every one of them needed a hand at the end, and roughly 94
//! were queued behind the page march.
//!
//! - `link_from = "step"` — read `link` off the COMPLETING STEP's
//!   metadata instead, which the `step.done.<kind>` payload already
//!   carries whole (`boss-jobs`'s step-done builder puts the step's
//!   `metadata` on the marker). `boss dispatch` writes the key there
//!   at the claim, so the step says which run is executing it — a
//!   fact, where the crew board's BUILDING lane used to infer one
//!   from a branch with no gate-run behind it. Default `"job"`: every
//!   rule authored before this names no `link_from` and is untouched.
//!
//! The edge is read BEFORE any request, because the rule that uses it
//! rides `step.done.*` — every completed step in the system — and only
//! a claimed one carries the key. Everything after that point is the
//! same handler: the same guards in the same order, the same evidence,
//! the same note on both ends. The evidence gains one field, the
//! completing `step`, for the same reason the edge cannot be
//! job-level.
//!
//! ## Every item the close answers (v8, a994f533)
//!
//! - `also_link = "<key>"` — a `job_id_list` edge on the closing
//!   packet naming every OTHER item it answers. Each gets the same
//!   guards, route and completion the primary `link` gets, in order,
//!   after it. A car's `backlog_item` holds one id, so a change that
//!   answered two left the second open, and `boss dispatch` handed that
//!   landed-but-unclosed item to a builder twice on 2026-09-23. Absent,
//!   nothing is read: every rule before v8 is untouched.
//!
//! ## What the evidence calls the closing packet (backlog 65d7de09)
//!
//! - `evidence_id = "<key>"` — the key, inside the evidence, that names
//!   the closing packet. Absent, it is `car`, which is what the closing
//!   packet was when this handler was written and still is for every
//!   rule a car's close fires. A gate-run is not a car: a run's
//!   `building` read `gate_run.car = 387162a9` while its car was
//!   6032a604, so the three rules a gate's close fires name it `id`
//!   (`boss_jobs::gate_handoff::EVIDENCE_ID`, the key `boss gate`'s
//!   hand-off writes). Guard 3 reads the same key.
//!
//! ## A gate moved to another host (backlog 7fe00359)
//!
//! - `unless_moved = "true"` — a closing gate-run whose own record says it
//!   was withdrawn for its successor on another host
//!   (`boss_jobs::gate_move::departed_as`) completes nothing: the
//!   successor carries the same run, and its verdict is the run's. The
//!   linked packet gets the note naming it. A move that does not read is
//!   refused, never taken as an ending. Absent, every rule is as it was.
//!
//! ## A design answered otherwise (backlog 541db596)
//!
//! - `judged_step = "<slug>"` — that step of the closing packet, a
//!   `review-design` step, is judged before anything is completed
//!   (`boss_jobs::design_answer`). Every answer the proposal itself, or
//!   no question asked, is every rule as it was. Any other answer, or one
//!   that cannot be read, is not an approval: the linked packet is made
//!   to wait on the closing packet's step `held_until = "<slug>"`
//!   (`answer_hold`) BEFORE the step completes, and the step completes
//!   with `otherwise_metadata` in place of `done_metadata`, its
//!   `{otherwise}` the words the answers carry, and the key
//!   `answered_otherwise` beside it. All three args or none: a rule that
//!   judges and could not hold is refused as authoring. A packet already
//!   waiting on something else is left at its open step with the note on
//!   both ends, for the published-time rule to complete.
//!
//! ## A step completed on somebody's behalf (backlog 04b65791)
//!
//! - `by_result = "{…}"` — for `link_from = "step"`: a JSON object keyed
//!   by the completing step's own `metadata.result`, each value the args
//!   that ending writes in place of the rule's (`done_metadata`,
//!   `evidence_key`). A rerail step a closing car completes `overtaken`
//!   carries the builder's run like any other, and the run was recorded
//!   `delivered` with nothing of it landed. A result the object does not
//!   name, or a step with none, is the rule as it was. An object that does
//!   not read is refused as authoring: read as absent it would record a
//!   delivery again.
//!
//! ## Idempotence
//!
//! JetStream is at-least-once and the close marker is emitted from
//! three sites, so this WILL run more than once for one merge. Three
//! guards, cheapest first:
//!
//! 1. The linked Job is already closed → nothing open to complete.
//! 2. No step named by `steps` is `ready`/`active` → the branch was
//!    already completed (by us on the first delivery, or by a person).
//!    A completed step is never re-completed, so no second
//!    `step.done.*` marker fires and no second re-evaluation runs.
//! 3. The step already carries the closing packet's id under
//!    `evidence_key`, as `evidence_id` → belt to (2)'s braces, and the
//!    stamp that makes the write self-describing about which delivery
//!    wrote it.

use super::answer_hold::{self, Hold};
use super::common::{dispatcher_actor_header, dispatcher_reader_header, sim_origin_value};
use async_trait::async_trait;
use boss_dispatcher::rules::expr::Value;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext, arg, arg_string};
use boss_jobs::channels::InputChannel;
use boss_jobs::design_answer::{self, Answer, Otherwise};
use serde_json::json;
use std::sync::Arc;

/// Default metadata key the arrival evidence lands under on the
/// completed step. Overridable per rule via the `evidence_key` arg.
const DEFAULT_EVIDENCE_KEY: &str = "arrived_from";

/// Default key, inside the evidence, naming the closing packet.
/// Overridable per rule via the `evidence_id` arg (backlog 65d7de09).
const DEFAULT_EVIDENCE_ID: &str = "car";

/// Step statuses that mean "open" — the branch triage actually opened
/// is `ready` (nobody claimed it) or `active` (someone did). A
/// `pending` branch is one the disposition did NOT open, and
/// completing it would fabricate work that was never routed.
const OPEN_STATUSES: [&str; 2] = ["ready", "active"];

pub struct JobsCompleteLinkedStep {
    client: boss_core::machine_token::Client,
    jobs_base: String,
    /// Who the failure alert (v6) is filed to — the platform owner as
    /// the port answers it, resolved per invocation by
    /// `common::owner_for_filing`; never a literal (3c23662d).
    owner: Arc<dyn boss_core::platform_owner::PlatformOwner>,
}

impl JobsCompleteLinkedStep {
    pub fn new(
        jobs_base: impl Into<String>,
        owner: Arc<dyn boss_core::platform_owner::PlatformOwner>,
    ) -> Arc<Self> {
        Arc::new(Self {
            client: crate::handlers::common::api_client(),
            jobs_base: jobs_base.into(),
            owner,
        })
    }

    /// Construct with a custom reqwest client (tests point it at a
    /// local stand-in for jobs-api).
    pub fn with_client(
        client: boss_core::machine_token::Client,
        jobs_base: impl Into<String>,
        owner: Arc<dyn boss_core::platform_owner::PlatformOwner>,
    ) -> Arc<Self> {
        Arc::new(Self {
            client,
            jobs_base: jobs_base.into(),
            owner,
        })
    }

    /// Record that the obligation could not act — on BOTH ends of the
    /// dead link, `on` naming the Job annotated and `counterpart_key` /
    /// `counterpart` naming the other.
    ///
    /// ONE DEFINITION, TWO DIRECTIONS. The note went only on the CAR
    /// until now: the side that made the claim, and the side a reviewer
    /// opens. But the ITEM is the side that looks like unfinished work,
    /// and the side whoever eventually triages it is reading — and it
    /// said nothing at all, so a packet whose change was built, landed
    /// and proven carried no trace of any of it (backlog ca76d8f9; the
    /// `obligation_noop` key is now written from both ends, `packet` on
    /// the car and `car` on the item).
    ///
    /// The write goes through `PATCH /api/jobs/{id}/metadata` — the
    /// door built for a partial metadata write, merge semantics, and
    /// it works on a closed packet (the car always IS closed here).
    /// The first version PUT `/api/jobs/{id}` with a metadata-only
    /// body, which `Json<Job>` 422s at the extractor for its ten
    /// missing required fields — so the note never landed once, and
    /// the failure drowned in a dispatcher warn (c65110d6).
    async fn note_noop(
        &self,
        on: &str,
        counterpart_key: &str,
        counterpart: &str,
        why: &str,
        rule: &str,
    ) -> Result<(), HandlerError> {
        // Idempotent under redelivery: the same pair, the same note.
        // The PATCH merge would write the same value harmlessly, but
        // each write is an audit event — one is truth, three are noise.
        let job = self.get_job(on, rule).await?;
        if job
            .get("metadata")
            .and_then(|m| m.get("obligation_noop"))
            .and_then(|n| n.get(counterpart_key))
            .and_then(|v| v.as_str())
            == Some(counterpart)
        {
            return Ok(());
        }
        let url = format!(
            "{}/api/jobs/{}/metadata",
            self.jobs_base.trim_end_matches('/'),
            on
        );
        let resp = self
            .client
            .patch(&url)
            .header("content-type", "application/json")
            .header("x-boss-user", dispatcher_actor_header(rule))
            .header("x-sim-origin", sim_origin_value())
            .json(&json!({
                "obligation_noop": { counterpart_key: counterpart, "rule": rule, "why": why }
            }))
            .send()
            .await
            .map_err(|e| HandlerError::Downstream(format!("PATCH {url}: {e}")))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(HandlerError::Downstream(format!(
                "PATCH {url} returned {status}: {text}"
            )));
        }
        Ok(())
    }

    async fn get_job(&self, job_id: &str, rule: &str) -> Result<serde_json::Value, HandlerError> {
        let url = format!(
            "{}/api/jobs/{}",
            self.jobs_base.trim_end_matches('/'),
            job_id
        );
        let resp = self
            .client
            .get(&url)
            .header("x-boss-user", dispatcher_reader_header())
            .header("x-sim-origin", sim_origin_value())
            .send()
            .await
            .map_err(|e| HandlerError::Downstream(format!("GET {url} (rule {rule}): {e}")))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(HandlerError::Downstream(format!(
                "GET {url} returned {status}: {body}"
            )));
        }
        let body = resp
            .json()
            .await
            .map_err(|e| HandlerError::Downstream(format!("GET {url} response not JSON: {e}")))?;
        // A body that is not a job is a bad answer, not a job to
        // judge (backlog 602640e1).
        super::common::row_or_refuse(body, &format!("GET {url}")).map_err(HandlerError::Downstream)
    }
}

/// The generation a train carried, out of its `deployed` step's
/// evidence (`main@<sha>; …`). `None` when the summary is absent or
/// shaped differently — evidence never guesses.
///
/// The `main@<sha>` shape is the conductor's, and `boss-cli`'s
/// arrival report parses it the same way. Two readers of one written
/// format that cannot be collapsed today (the other lives in a binary
/// crate's private fn), so it is pinned by a test here instead
/// (CLAUDE.md §9a).
fn deployed_generation(summary: &str) -> Option<&str> {
    summary
        .strip_prefix("main@")
        .and_then(|rest| rest.split([';', ' ']).next())
        .filter(|sha| !sha.is_empty())
}

/// Why did the obligation complete nothing, and is that worth saying?
///
/// Falling through GUARD 2 covers two situations that look identical
/// from inside the handler and want opposite treatment.
///
/// A REDELIVERY finds the branch it already completed. JetStream is
/// at-least-once and `jobs.job.closed` has three emit sites, so this
/// is the common case and must stay silent — a warning per redelivery
/// is a warning nobody reads.
///
/// A CAR NAMING A PACKET WITH NO ACTIONABLE STEP is a different fact
/// and currently produces nothing at all. `complete-feedback-branch-on-car-merged`
/// names investigate / design-review / build; `triage` is deliberately
/// not among them, because choosing a disposition is the routing
/// decision the whole protocol exists to record and an obligation must
/// not make it. So a car whose `backlog_item` points at an untriaged
/// packet merges, does its work, and the packet stays exactly where it
/// was — with no record on either side that anything was attempted.
/// Observed on 3adc2c49, David's own directive to retire
/// emp-bootstrap-admin: car 80345764 named it, merged in PR40, and the
/// packet was still sitting at `triage` an hour later (c80f08b8).
///
/// The distinction is mechanical: if any named step exists and has
/// already been completed, the work was done. If none of the named
/// steps is open AND the packet still has some OTHER step open, the
/// link pointed somewhere the obligation cannot act.
///
/// A COUNTERPART THE PACKET ALREADY TOOK IN is not a dead link either
/// (backlog ac141c99). A design that asks no question is recorded on
/// the answered item's draft — `design_id` names it, `disposition =
/// "recorded"` — and the item's own route skips `design-review` and
/// opens `build` at filing. When that design publishes, the backstop
/// rule finds no review and the build open; the packet's completed
/// draft already names this very design, so the route answered it and
/// silence is right. Read off any completed step's top-level values,
/// not off a named key: what the packet recorded is the fact.
fn noop_reason(target: &serde_json::Value, allowed: &[&str], closing_id: &str) -> Option<String> {
    let named: Vec<&serde_json::Value> = allowed
        .iter()
        .filter_map(|slug| step_by_slug(target, slug))
        .collect();

    // A named step is OPEN: there was something to do and the caller
    // does it, so reaching here would be a bug in the caller rather
    // than a dead link. Checked first so this function is honest on
    // its own — the caller's control flow is not part of its contract,
    // and a predicate that only tells the truth from one call site is
    // one that lies at the next.
    if named.iter().any(|s| {
        s.get("status")
            .and_then(|v| v.as_str())
            .is_some_and(|st| OPEN_STATUSES.contains(&st))
    }) {
        return None;
    }

    // The work was already done — by an earlier delivery, or by a
    // person. Nothing to say.
    if named
        .iter()
        .any(|s| s.get("status").and_then(|v| v.as_str()) == Some("completed"))
    {
        return None;
    }

    // The packet's own route already took this counterpart in: a
    // completed step records its id (see above).
    let recorded_here = target
        .get("steps")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter(|s| s.get("status").and_then(|v| v.as_str()) == Some("completed"))
        .filter_map(|s| s.get("metadata").and_then(|m| m.as_object()))
        .flat_map(|m| m.values())
        .any(|v| v.as_str() == Some(closing_id));
    if recorded_here {
        return None;
    }

    // What IS open on the packet? If nothing, the packet is between
    // states and a later event will carry this; silence is right.
    let open: Vec<&str> = target
        .get("steps")
        .and_then(|v| v.as_array())
        .map(|steps| {
            steps
                .iter()
                .filter(|s| {
                    s.get("status")
                        .and_then(|v| v.as_str())
                        .is_some_and(|st| OPEN_STATUSES.contains(&st))
                })
                .filter_map(|s| s.get("spec_slug").and_then(|v| v.as_str()))
                .collect()
        })
        .unwrap_or_default();
    if open.is_empty() {
        return None;
    }

    Some(format!(
        "no actionable step: this obligation completes one of [{}], and the packet's open \
         step{} [{}] — most often because nobody has triaged it yet, and triage is a routing \
         decision an obligation must not make",
        allowed.join(", "),
        if open.len() == 1 { " is" } else { "s are" },
        open.join(", "),
    ))
}

/// Find a Job's step by `spec_slug` — the stable machine-facing
/// identifier, distinct from the rendered `title`.
///
/// Shared with `jobs_complete_step_matching`, along with `is_open`,
/// `is_unset` and `template_arg`: the two handlers complete a step the
/// same way and differ only in how they find the packet (c34583cb).
pub(crate) fn step_by_slug<'a>(
    job: &'a serde_json::Value,
    slug: &str,
) -> Option<&'a serde_json::Value> {
    job.get("steps")?
        .as_array()?
        .iter()
        .find(|s| s.get("spec_slug").and_then(|v| v.as_str()) == Some(slug))
}

/// Which side of the triggering event holds the declared edge (v7,
/// dd6d44b7). `Job` is every rule authored before it: the link is a
/// key on the closing packet's job metadata. `Step` is the link on the
/// step that just completed, which is the only place an edge naming
/// one run of several on one packet can live.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LinkFrom {
    Job,
    Step,
}

/// The words a rule file spells the two sources as.
const LINK_FROM_JOB: &str = "job";
const LINK_FROM_STEP: &str = "step";

impl LinkFrom {
    /// Absent is `Job` — the shape every rule before v7 authored.
    /// Anything else is rule authoring, identical on every redelivery,
    /// so it is `Permanent` rather than a silent fall back to the job
    /// metadata: a rule that meant `step` and mis-spelled it would
    /// otherwise complete nothing forever and say nothing about why.
    fn from_args(args: &[(String, Value)]) -> Result<Self, HandlerError> {
        match arg(args, "link_from") {
            Some(Value::String(s)) if s == LINK_FROM_STEP => Ok(Self::Step),
            Some(Value::String(s)) if s == LINK_FROM_JOB || s.is_empty() => Ok(Self::Job),
            Some(Value::String(s)) => Err(HandlerError::Permanent(format!(
                "link_from {s:?} is not a source this handler knows; the two are \
                 {LINK_FROM_JOB:?} (the closing packet's metadata, the default) and \
                 {LINK_FROM_STEP:?} (the completing step's)"
            ))),
            _ => Ok(Self::Job),
        }
    }
}

/// PURE over a `step.done.<kind>` payload: the edge the completing
/// step declares, trimmed, or `None` when it declares none. The
/// marker carries the step's whole `metadata`, so this needs no read.
fn link_on_completing_step<'a>(payload: &'a serde_json::Value, link: &str) -> Option<&'a str> {
    payload
        .get("metadata")?
        .get(link)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// The rule's `args` with those `by_result` gives for the completing
/// step's own result put in place of the same names, or `None` where it
/// gives none (backlog 04b65791).
fn args_by_result(
    args: &[(String, Value)],
    payload: &serde_json::Value,
) -> Result<Option<Vec<(String, Value)>>, HandlerError> {
    type Endings = std::collections::BTreeMap<String, serde_json::Map<String, serde_json::Value>>;
    let endings: Endings = match arg(args, "by_result") {
        None => return Ok(None),
        Some(Value::String(source)) => serde_json::from_str(source)
            .map_err(|error| HandlerError::Permanent(format!("by_result: {error}")))?,
        _ => {
            return Err(HandlerError::Permanent(
                "by_result must be a JSON object, as a string".into(),
            ));
        }
    };
    let Some(ending) = payload["metadata"]["result"]
        .as_str()
        .and_then(|result| endings.get(result))
    else {
        return Ok(None);
    };
    let instead = ending.iter().map(|(name, value)| {
        let value = value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_string);
        (name.clone(), Value::String(value))
    });
    Ok(Some(
        args.iter()
            .filter(|(name, _)| !ending.contains_key(name))
            .cloned()
            .chain(instead)
            .collect(),
    ))
}

/// PURE over the closing packet's metadata: the usable ids of the
/// `job_id_list` edge under `key`, in order, trimmed. An element that
/// cannot name a Job is skipped the way an unusable single edge is. A
/// value that is not an array is said and read as empty — the write
/// path's trigger skips a non-array `job_id_list` without ref-checking
/// it, so nothing vouches for what it holds.
fn listed_links(meta: &serde_json::Value, key: &str, rule: &str) -> Vec<String> {
    match meta.get(key) {
        None | Some(serde_json::Value::Null) => Vec::new(),
        Some(serde_json::Value::Array(ids)) => ids
            .iter()
            .filter_map(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .filter_map(|id| usable_link(id, key, rule))
            .map(str::to_string)
            .collect(),
        Some(other) => {
            tracing::warn!(rule = %rule, link = %key,
                "list edge is not an array ({other}) — reading no items from it");
            Vec::new()
        }
    }
}

/// `unusable_link` as a filter: the id when it can name a Job, `None`
/// with the warning already said when it cannot. One definition, used
/// by both edge sources — a link that cannot name a Job is a skip, not
/// a failure, because retrying a 400 costs eight deliveries and then
/// drops the event for every OTHER handler on it.
fn usable_link<'a>(id: &'a str, link: &str, rule: &str) -> Option<&'a str> {
    match unusable_link(id) {
        Some(why) => {
            tracing::warn!(rule = %rule, link = %link, "{why}");
            None
        }
        None => Some(id),
    }
}

/// Can this string possibly name a Job, or is following it a wasted
/// request that ends in a dead letter?
///
/// `GET /api/jobs/{id}` requires a full UUID and answers anything else
/// with `400 invalid job id`. A 400 is not a transient failure, so the
/// runner's redelivery does not help: it NAKs eight times and drops the
/// event — and dropping it takes every OTHER handler's effect on that
/// event with it, which is a large blast radius for one bad string.
///
/// This is not hypothetical. `job_edges` documents that a stored edge
/// may be a `>= 8-char` prefix, and seven cars stored one. When train
/// 20260815-0621 merged, car bc6c061a's `backlog_item` — the string
/// `bb86d687` — did exactly the above (finding `d99b310d`).
///
/// So an unusable link is SKIPPED and said out loud, not retried. The
/// obligation cannot be discharged against a Job nobody can identify,
/// and pretending a retry might fix it only delays the same answer by
/// eight deliveries. 136-job-edges-backfill.sql normalises the stored
/// rows and 125's trigger stops new ones; this makes the handler
/// correct on its own rather than merely protected by them.
pub(crate) fn unusable_link(id: &str) -> Option<String> {
    let ok = id.len() == 36
        && id.chars().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        });
    (!ok).then(|| {
        format!(
            "link {id:?} is not a full Job id ({} chars) — skipping rather than              dead-lettering the event; the edge needs normalising",
            id.len()
        )
    })
}

#[async_trait]
impl Handler for JobsCompleteLinkedStep {
    fn name(&self) -> &'static str {
        "jobs.complete_linked_step"
    }

    async fn invoke(
        &self,
        args: &[(String, Value)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let ended = args_by_result(args, &ctx.event_payload)?;
        let args = ended.as_deref().unwrap_or(args);
        let link = arg_string(args, "link")?;
        let allowed: Vec<&str> = arg_string(args, "steps")?
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if allowed.is_empty() {
            return Err(HandlerError::MissingArg("steps".to_string()));
        }
        let evidence_key = match arg(args, "evidence_key") {
            Some(Value::String(s)) if !s.is_empty() => s.as_str(),
            _ => DEFAULT_EVIDENCE_KEY,
        };
        let evidence_id = match arg(args, "evidence_id") {
            Some(Value::String(s)) if !s.is_empty() => s.as_str(),
            _ => DEFAULT_EVIDENCE_ID,
        };
        // Parsed before any read: a bad regex is the same on every
        // delivery, and dying on it after the reads wastes them. So is
        // a `link_from` nobody spells.
        let answer = AnswerSpec::from_args(args)?;
        let link_from = LinkFrom::from_args(args)?;
        let judged = JudgedStep::from_args(args)?;

        // The `jobs.job.closed` payload carries the closing Job's id;
        // a `step.done.<kind>` marker carries the same Job under
        // `job_id` (backlog 8f83cade: a design DECIDES its linked
        // packet at its review's completion, minutes to hours before
        // it closes, and the rule that says so listens on the step).
        // A malformed marker is not something a redelivery can fix, so
        // it is a no-op rather than an error that retries forever.
        let Some(closing_id) = ctx
            .event_payload
            .get("id")
            .or_else(|| ctx.event_payload.get("job_id"))
            .and_then(|v| v.as_str())
        else {
            return Ok(());
        };

        // A STEP-SOURCED EDGE IS READ BEFORE ANY REQUEST (v7). The
        // rule that uses it rides `step.done.*` — every completed step
        // in the system — and only a step `boss dispatch` claimed for
        // a run carries the key, so a packet fetch here would be a
        // cost paid on every step done for an obligation that exists
        // on almost none of them. The marker carries the step's whole
        // metadata, so there is nothing to fetch.
        let step_link = match link_from {
            LinkFrom::Step => {
                match link_on_completing_step(&ctx.event_payload, link)
                    .and_then(|id| usable_link(id, link, &ctx.rule_name))
                {
                    Some(id) => Some(id),
                    None => return Ok(()),
                }
            }
            LinkFrom::Job => None,
        };

        let closing = self.get_job(closing_id, &ctx.rule_name).await?;
        let raw_meta = closing.get("metadata").cloned().unwrap_or(json!({}));
        let moved_to = match arg(args, "unless_moved") {
            None => None,
            Some(Value::String(on)) if on == "true" => {
                let gate = uuid::Uuid::parse_str(closing_id).map_err(|error| {
                    HandlerError::Permanent(format!("the closing packet's id: {error}"))
                })?;
                // A move that ended with no successor submitted leaves the
                // run no other gate to wait for: an ending like any other.
                boss_jobs::gate_move::departed_as(gate, &raw_meta)
                    .map_err(HandlerError::Permanent)?
                    .filter(|moved| !boss_jobs::gate_move::ended_unsent(moved, &closing))
            }
            _ => {
                return Err(HandlerError::Permanent(
                    "unless_moved must be \"true\" or absent".into(),
                ));
            }
        };
        let closing_meta = match arg(args, "metadata_envelope") {
            None => raw_meta,
            Some(Value::String(envelope)) if !envelope.is_empty() => {
                let pointer = arg_string(args, "metadata_pointer")?;
                let version = arg_string(args, "metadata_version")?
                    .parse::<u32>()
                    .map_err(|error| {
                        HandlerError::Permanent(format!("metadata_version is invalid: {error}"))
                    })?;
                let equal = match arg(args, "metadata_equal") {
                    None => Vec::new(),
                    Some(Value::String(keys)) => keys
                        .split(',')
                        .map(str::trim)
                        .filter(|key| !key.is_empty())
                        .collect(),
                    _ => {
                        return Err(HandlerError::Permanent(
                            "metadata_equal must name comma-separated locator fields".into(),
                        ));
                    }
                };
                boss_jobs::metadata_immutability::view(
                    &raw_meta, envelope, pointer, version, &equal,
                )
                .map_err(HandlerError::Permanent)?
                .clone()
            }
            _ => {
                return Err(HandlerError::Permanent(
                    "metadata_envelope must name an immutable field".into(),
                ));
            }
        };

        // Not this rule's verb: another answered request on the same
        // topic, possibly carrying the same edge. Silent — it is
        // somebody else's close, not a dead link.
        if let Some(verb) = &answer.verb
            && closing_meta.get("verb").and_then(|v| v.as_str()) != Some(verb.as_str())
        {
            return Ok(());
        }

        // No declared edge → no obligation. This is the legacy /
        // free-text case: a car whose motivating item is named only in
        // `backlog_text` prose, or one filed against nothing at all.
        // Both ship exactly as before.
        let primary: Option<String> = match step_link {
            Some(id) => Some(id.to_string()),
            None => closing_meta
                .get(link)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|id| usable_link(id, link, &ctx.rule_name))
                .map(str::to_string),
        };
        // The list edge (v8, a994f533): every OTHER item the close
        // answers, read only when the rule row names its key. A car's
        // `backlog_item` holds one id, so a change that answered two
        // items left the second open as landed-but-unclosed residue —
        // and `boss dispatch` handed it to a builder, twice on
        // 2026-09-23 (5994de6d, cab50f4c), each run spent rediscovering
        // a landing. Ids repeated, or equal to the primary, are read once.
        let items: Vec<String> = match arg(args, "also_link") {
            Some(Value::String(key)) if !key.is_empty() => {
                listed_links(&closing_meta, key, &ctx.rule_name)
                    .into_iter()
                    .fold(primary.into_iter().collect(), |mut seen, id| {
                        if !seen.contains(&id) {
                            seen.push(id);
                        }
                        seen
                    })
            }
            _ => primary.into_iter().collect(),
        };

        if let Some(moved) = moved_to {
            let why = format!(
                "gate-run {closing_id} was moved from {} to {} as gate-run {}, which carries \
                 this packet's gate; its verdict is the one owed here",
                moved.from_node, moved.to_node, moved.to
            );
            for target_id in &items {
                self.note_noop(target_id, "packet", closing_id, &why, &ctx.rule_name)
                    .await?;
            }
            return Ok(());
        }

        let close = Close {
            id: closing_id,
            job: closing,
            meta: closing_meta,
            allowed,
            evidence_key,
            evidence_id,
            answer,
            judged,
            args,
        };
        // EVERY ITEM THE CLOSE ANSWERS (v8, a994f533). The primary
        // edge first, then each id on the list the rule names in
        // `also_link`, and each gets exactly the obligation the primary
        // gets. A failure on one returns the error and the event
        // redelivers; the items already answered fall out at their own
        // guards, so the retry costs the list nothing but reads.
        for target_id in &items {
            self.answer_item(&close, target_id, ctx).await?;
        }
        Ok(())
    }
}

/// What the close carries into every item it answers — read once off
/// the closing packet and the rule row, shared across the list (v8,
/// a994f533).
struct Close<'a> {
    id: &'a str,
    job: serde_json::Value,
    meta: serde_json::Value,
    allowed: Vec<&'a str>,
    evidence_key: &'a str,
    evidence_id: &'a str,
    answer: AnswerSpec,
    judged: Option<JudgedStep>,
    args: &'a [(String, Value)],
}

impl JobsCompleteLinkedStep {
    /// The obligation, discharged against ONE item: every guard, the
    /// route, the completion, the note on both ends — unchanged from
    /// the single-item handler it was cut out of, so an item named on
    /// the list is answered exactly as the primary is.
    async fn answer_item(
        &self,
        close: &Close<'_>,
        target_id: &str,
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let closing_id: &str = close.id;
        let closing = &close.job;
        let closing_meta = &close.meta;
        let allowed: &[&str] = &close.allowed;
        let evidence_key: &str = close.evidence_key;
        let evidence_id: &str = close.evidence_id;
        let answer = &close.answer;
        let args = close.args;

        // The rule may require evidence on the linked packet before an
        // external step can deliver it. Reuse the rule expression language;
        // protocol/profile names remain registry data, never handler branches.
        let target_when = match arg(args, "target_when") {
            None => None,
            Some(Value::String(source)) if !source.trim().is_empty() => Some(
                boss_dispatcher::rules::expr::parse(source)
                    .map_err(|error| HandlerError::Permanent(format!("target_when: {error}")))?,
            ),
            _ => {
                return Err(HandlerError::Permanent(
                    "target_when must be a nonempty expression".into(),
                ));
            }
        };
        let target = self.get_job(target_id, &ctx.rule_name).await?;
        if let Some(predicate) = target_when {
            let decision = {
                let context = boss_dispatcher::rules::expr::Context {
                    payload: &target,
                    helpers: &boss_dispatcher::rules::expr::NoHelpers,
                };
                boss_dispatcher::rules::expr::eval(&predicate, &context)
                    .map_err(|error| HandlerError::Permanent(format!("target_when: {error}")))?
            };
            match decision {
                Value::Bool(true) => {}
                Value::Bool(false) => {
                    // A withheld delivery is evidence too. Reuse the
                    // deduplicated metadata note, rather than leave a
                    // run open with no explanation (f87641ae N2).
                    self.note_noop(
                        target_id,
                        "packet",
                        closing_id,
                        "not delivered: target_when evidence predicate is false",
                        &ctx.rule_name,
                    )
                    .await?;
                    return Ok(());
                }
                _ => {
                    return Err(HandlerError::Permanent(
                        "target_when must return a boolean".into(),
                    ));
                }
            }
        }

        // GUARD 1 — a packet that already reached a terminal is
        // untouched. Its filer got their answer from whatever closed
        // it; re-opening that decision is not this handler's business.
        let target_status = target.get("status").and_then(|v| v.as_str()).unwrap_or("");
        if matches!(target_status, "closed" | "cancelled") {
            return Ok(());
        }

        // THE FAILURE (v6, f47861a5; the default since v7). A verb that
        // RAN and exited non-zero is an answered request — the outcome
        // says the verb ran, the execute step says how it went — and
        // the failure mode is read here, before the answer pattern is
        // consulted: a FAILED verb has no answer line, and v5's "no
        // line matched" note on both ends is what left the publish step
        // ready and silent for five hours.
        if let (Some(OnFailure::AnnotateAndAlert), Some(failure)) =
            (answer.on_failure, verb_failure(closing))
        {
            return self
                .annotate_and_alert(
                    closing_id,
                    closing_meta,
                    target_id,
                    &target,
                    allowed,
                    &failure,
                    ctx,
                )
                .await;
        }

        // THE ANSWER (v5). A rule that asked for one gets it or gets
        // nothing: a closing packet whose recorded output carries no
        // line the pattern matches did not answer — the verb refused,
        // or was killed before its last line — and the step it would
        // have completed stays with its person. Said on both ends, like
        // a dead link; idempotent under redelivery like it too.
        let answer_groups = match answer.groups(closing) {
            Ok(groups) => groups,
            Err(why) => {
                tracing::warn!(
                    rule = %ctx.rule_name,
                    car = %closing_id,
                    packet = %target_id,
                    "obligation completed nothing — {why}"
                );
                for (on, key, counterpart) in [
                    (closing_id, "packet", target_id),
                    (target_id, "car", closing_id),
                ] {
                    if let Err(e) = self
                        .note_noop(on, key, counterpart, &why, &ctx.rule_name)
                        .await
                    {
                        tracing::warn!(rule = %ctx.rule_name, job = %on,
                            "could not record the no-op note: {e}");
                    }
                }
                return Ok(());
            }
        };

        // The rule row's translation of "this shipped" into the step
        // kind's own completion vocabulary (0ab5fa3a, accepted (a)).
        // user-feedback v11 makes design-review an `answer-question`
        // step, whose `verdict` + `answer` are required at done — and
        // this handler used to write only evidence, so its completion
        // would 400 and the feedback loop would break exactly where it
        // was fixed. `done_metadata` is a JSON object on the rule row:
        // the TRANSLATION IS DATA, the handler stays generic. String
        // values substitute {branch}/{car}/{title} from facts already
        // in hand. Fills ABSENT keys only — metadata a person already
        // wrote is their record, not this obligation's to overwrite.
        let done_metadata = template_arg(args, "done_metadata", &ctx.rule_name);
        let routes = parse_routes(args, &ctx.rule_name);

        // GUARD 2 — the open branch, the route to one, or nothing.
        // Exactly one of the named steps is open on a live packet (the
        // fork's `ready_when` guarantees it: each branch gates on a
        // different disposition value). A re-delivery finds the branch
        // already `completed` and falls out here.
        let mut shipped: Option<Shipped> = None;
        let step = match open_step(&target, allowed).cloned() {
            Some(step) => step,
            None => {
                // THE ROUTE (v3, dda0713c). No branch is open because
                // nobody has triaged the packet — and for a kind the
                // rule row names, a landed, proven car IS the
                // measurement triage was waiting for. Complete the
                // routing step with the row's disposition + evidence,
                // re-read, and the fork's own `ready_when` has opened
                // the branch this obligation completes. Scoped to the
                // kinds the list names (v4, 1c704bb8: one entry per
                // kind): every other kind keeps the answer below — a
                // filer's routing decision stays theirs.
                let routable = routes
                    .iter()
                    .find(|r| target.get("kind").and_then(|v| v.as_str()) == Some(r.kind.as_str()))
                    .and_then(|r| {
                        step_by_slug(&target, &r.step)
                            .filter(|s| is_open(s))
                            .map(|s| (r, s.clone()))
                    });
                let Some((route, routing_step)) = routable else {
                    // Silent on a redelivery; loud when the link
                    // pointed at a packet this obligation cannot act
                    // on. See `noop_reason`.
                    if let Some(why) = noop_reason(&target, allowed, closing_id) {
                        tracing::warn!(
                            rule = %ctx.rule_name,
                            car = %closing_id,
                            packet = %target_id,
                            "obligation completed nothing — {why}"
                        );
                        // A dispatcher log line is not something a car
                        // author or a triager reads, so the note lands
                        // on BOTH ends of the link: the car — the side
                        // that made the claim, and the side a reviewer
                        // opens — and the ITEM, the side that still
                        // looks like unfinished work and the side
                        // whoever triages it next is reading. Until now
                        // the item got nothing at all, which is the
                        // "waited instead of speaking" shape CLAUDE.md
                        // names (backlog ca76d8f9). Best-effort, each
                        // independently: failing to annotate must not
                        // fail the obligation, which has already done
                        // all it can, and one end failing must not cost
                        // the other.
                        for (on, key, counterpart) in [
                            (closing_id, "packet", target_id),
                            (target_id, "car", closing_id),
                        ] {
                            if let Err(e) = self
                                .note_noop(on, key, counterpart, &why, &ctx.rule_name)
                                .await
                            {
                                tracing::warn!(rule = %ctx.rule_name, job = %on,
                                    "could not record the no-op note: {e}");
                            }
                        }
                    }
                    return Ok(());
                };
                let facts = self.shipped(close, &answer_groups, ctx).await;
                self.complete_step(
                    target_id,
                    &routing_step,
                    Some(&route.metadata),
                    &facts,
                    evidence_key,
                    &ctx.rule_name,
                )
                .await?;
                shipped = Some(facts);
                let routed = self.get_job(target_id, &ctx.rule_name).await?;
                match open_step(&routed, allowed).cloned() {
                    Some(step) => step,
                    // The route wrote a disposition none of `steps`
                    // answers to — rule authoring, pinned by
                    // feedback_obligation_rules.rs, and not something
                    // a redelivery fixes. The routing step's write is
                    // a true record either way.
                    None => {
                        tracing::warn!(
                            rule = %ctx.rule_name,
                            car = %closing_id,
                            packet = %target_id,
                            "routed through `{}` but no branch in [{}] opened",
                            route.step,
                            allowed.join(", ")
                        );
                        return Ok(());
                    }
                }
            }
        };

        // GUARD 3 — already stamped by this same closing packet, read
        // under the key the rule names it by. Cheap, and it makes the
        // write self-describing about which delivery wrote it.
        if stamped_by(&step, evidence_key, evidence_id, closing_id) {
            return Ok(());
        }

        // ANSWERED OTHERWISE (backlog 541db596): the closing packet's
        // answers are judged before its step is completed, and an answer
        // that is not the proposal opens nothing it proposes. The wait is
        // recorded FIRST, so there is no moment in which the step this
        // completes has opened work a pull could take.
        let otherwise = close.judged.as_ref().and_then(|judged| {
            match design_answer::judge(closing, &judged.step) {
                Answer::AsProposed => None,
                Answer::Otherwise(o) => Some((judged, o)),
            }
        });
        if let Some((judged, o)) = &otherwise {
            let why = judged.why(closing_id, o);
            let base = self.jobs_base.trim_end_matches('/');
            match answer_hold::hold(
                &self.client,
                base,
                closing,
                &judged.held_until,
                &target,
                &why,
                ctx,
            )
            .await?
            {
                Hold::Settled => {}
                Hold::Refused(cannot) => {
                    let why = format!(
                        "the design was answered otherwise than it proposed and the packet cannot \
                         be made to wait for its {}: {cannot}. The step stays open until the \
                         design publishes",
                        judged.held_until
                    );
                    tracing::warn!(rule = %ctx.rule_name, car = %closing_id,
                        packet = %target_id, "obligation completed nothing — {why}");
                    for (on, key, counterpart) in [
                        (closing_id, "packet", target_id),
                        (target_id, "car", closing_id),
                    ] {
                        self.note_noop(on, key, counterpart, &why, &ctx.rule_name)
                            .await?;
                    }
                    return Ok(());
                }
            }
        }

        let mut facts = match shipped {
            Some(f) => f,
            None => self.shipped(close, &answer_groups, ctx).await,
        };
        let done_metadata = match &otherwise {
            Some((judged, o)) => {
                facts.answer.insert("otherwise".into(), json!(o.said()));
                Some(judged.done_metadata(closing_id, o))
            }
            None => done_metadata,
        };
        self.complete_step(
            target_id,
            &step,
            done_metadata.as_ref(),
            &facts,
            evidence_key,
            &ctx.rule_name,
        )
        .await
    }
}

/// What shipped, read once from the car (and its train) and written
/// wherever the obligation completes a step: the substitution facts a
/// template names, and the evidence object itself.
struct Shipped {
    car: String,
    branch: String,
    title: String,
    evidence: serde_json::Value,
    /// The named groups of the closing packet's answer line (v5) —
    /// empty when the rule asked for none.
    answer: serde_json::Map<String, serde_json::Value>,
}

/// What a rule asked the obligation to JUDGE before it completes
/// anything (backlog 541db596): which step of the closing packet carries
/// the answers, which one states what they mean for the linked packet,
/// and what is written when they are not the proposals.
struct JudgedStep {
    step: String,
    held_until: String,
    otherwise: serde_json::Map<String, serde_json::Value>,
}

/// The key an otherwise-answered completion records beside its answer.
const ANSWERED_OTHERWISE: &str = "answered_otherwise";

impl JudgedStep {
    /// All three args or none. Rule authoring, identical on every
    /// redelivery, so a partial or malformed set is `Permanent`: run
    /// without it, the rule would write the approval it exists to refuse.
    fn from_args(args: &[(String, Value)]) -> Result<Option<Self>, HandlerError> {
        let named = |name: &str| match arg(args, name) {
            Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
            _ => None,
        };
        let spelled = ["judged_step", "held_until", "otherwise_metadata"]
            .iter()
            .any(|name| arg(args, name).is_some());
        if !spelled {
            return Ok(None);
        }
        match (
            named("judged_step"),
            named("held_until"),
            named("otherwise_metadata").and_then(|src| serde_json::from_str(&src).ok()),
        ) {
            (Some(step), Some(held_until), Some(otherwise)) => Ok(Some(Self {
                step,
                held_until,
                otherwise,
            })),
            _ => Err(HandlerError::Permanent(
                "a rule that judges a closing packet's answers names judged_step, held_until and \
                 otherwise_metadata (a JSON object) together"
                    .into(),
            )),
        }
    }

    /// The reason the wait carries.
    fn why(&self, closing_id: &str, o: &Otherwise) -> String {
        let id8 = closing_id.get(..8).unwrap_or(closing_id);
        format!(
            "design {id8} was answered otherwise than it proposed ({} of {} in the decider's own \
             words, {} not readable), so what is built here is what its {} states (backlog \
             541db596)",
            o.own_words.len(),
            o.asked,
            o.unreadable.len(),
            self.held_until
        )
    }

    fn done_metadata(
        &self,
        closing_id: &str,
        o: &Otherwise,
    ) -> serde_json::Map<String, serde_json::Value> {
        let mut fields = self.otherwise.clone();
        fields.insert(
            ANSWERED_OTHERWISE.into(),
            json!({
                "design": closing_id,
                "asked": o.asked,
                "own_words": o.own_words.len(),
                "unreadable": o.unreadable.len(),
                "stated_by": self.held_until,
            }),
        );
        fields
    }
}

/// What a rule asked the obligation to READ off the closing packet
/// (v5, 05d301be): which verb's answers are its business, and the
/// pattern whose named groups are the facts. Both optional; the
/// pattern's spelling is `ops.judge`'s.
struct AnswerSpec {
    verb: Option<String>,
    pattern: Option<regex::Regex>,
    /// What to do when the closing packet's verb FAILED (v6) — the
    /// DEFAULT since v7, `None` only where a rule opted out.
    on_failure: Option<OnFailure>,
}

/// The failure mode (v6, f47861a5): the verb's last FAILED line is
/// written onto the still-open step and an urgent backlog-item is
/// filed for it. A second mode is a new variant here and a new word in
/// `from_args`, never a string compared elsewhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OnFailure {
    AnnotateAndAlert,
}

/// The word a rule file spells the mode as — the default, so a rule
/// says it only to be explicit.
const ANNOTATE_AND_ALERT: &str = "annotate-and-alert";

/// The word a rule spells the OPT-OUT as: keep v5's dead-link note and
/// leave the step alone. Nothing in the tree asks for it today; it
/// exists so a rule whose linked step is genuinely not troubled by its
/// verb failing can say so in one word instead of by silence.
const NOTE: &str = "note";

impl AnswerSpec {
    fn from_args(args: &[(String, Value)]) -> Result<Self, HandlerError> {
        let verb = match arg(args, "verb") {
            Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
            _ => None,
        };
        let pattern = match arg(args, "verdict_pattern") {
            Some(Value::String(src)) if !src.is_empty() => {
                Some(regex::Regex::new(src).map_err(|e| {
                    HandlerError::Permanent(format!("verdict_pattern {src:?} is not a regex: {e}"))
                })?)
            }
            _ => None,
        };
        // THE MODE IS THE DEFAULT (v7, f47861a5). v6 made it opt-in,
        // which covered the two rules whose author had just been burned
        // and no other: the release rule (written a day earlier) still
        // answered a FAILED tag-release with a noop note on both ends,
        // leaving the release packet's `tag` step `ready` and silent —
        // the same defect the mode exists to refuse, one verb over. A
        // behaviour every rule must remember to ask for is the defect
        // (CLAUDE.md §9a), so the rules stop asking and a rule that
        // does not want it says `note`.
        let on_failure = match arg(args, "on_failure") {
            None => Some(OnFailure::AnnotateAndAlert),
            Some(Value::String(s)) if s.is_empty() || s == ANNOTATE_AND_ALERT => {
                Some(OnFailure::AnnotateAndAlert)
            }
            Some(Value::String(s)) if s == NOTE => None,
            // Rule authoring, identical on every redelivery.
            Some(other) => {
                return Err(HandlerError::Permanent(format!(
                    "on_failure {other:?} is not a mode this handler knows; the modes are \
                     {ANNOTATE_AND_ALERT:?} (the default) and {NOTE:?}"
                )));
            }
        };
        Ok(Self {
            verb,
            pattern,
            on_failure,
        })
    }

    /// PURE over the closing packet: the answer's named groups, or why
    /// there is no answer. No pattern asked for means no groups and no
    /// complaint. The line is the LAST one the pattern matches in the
    /// `execute` step's recorded `output` (`ops_judge::verdict_groups`,
    /// one definition), because the ops-runner records the two streams
    /// merged and a verb says its answer last.
    fn groups(
        &self,
        closing: &serde_json::Value,
    ) -> Result<serde_json::Map<String, serde_json::Value>, String> {
        let Some(pattern) = &self.pattern else {
            return Ok(serde_json::Map::new());
        };
        let output = step_by_slug(closing, super::ops_judge::REPORT_STEP)
            .and_then(|s| s.get("metadata"))
            .and_then(|m| m.get("output"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        match super::ops_judge::verdict_groups(pattern, output) {
            Some((_, serde_json::Value::Object(groups))) => Ok(groups),
            _ => Err(format!(
                "no line of the closing packet's {} output matches the answer pattern {:?} — \
                 the verb refused or never reached its answer line, so nothing was read back \
                 and the step stays with its person",
                super::ops_judge::REPORT_STEP,
                pattern.as_str()
            )),
        }
    }
}

/// The routing a rule row may ask for (v3, dda0713c): when none of
/// `steps` is open because the packet has not been triaged, complete
/// `step` on a packet of `kind` with `metadata` — the step kind's
/// required vocabulary, `{branch}`/`{car}`/`{title}` substituted — and
/// let the fork open the branch `steps` then completes. A rule row
/// carries one per kind (v4, 1c704bb8).
pub struct Route {
    pub kind: String,
    pub step: String,
    metadata: serde_json::Map<String, serde_json::Value>,
}

/// A rule-row arg holding a JSON object as a string (`done_metadata`,
/// and the route's `metadata`). Bad rule authoring is permanent —
/// redelivery cannot fix a malformed template, and dying on it would
/// also kill the evidence write — so a malformed one is a warning and
/// `None`, never an error.
pub(crate) fn template_arg(
    args: &[(String, Value)],
    name: &str,
    rule: &str,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    let Some(Value::String(src)) = arg(args, name) else {
        return None;
    };
    match serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(src) {
        Ok(m) => Some(m),
        Err(e) => {
            tracing::warn!(
                rule = %rule,
                "{name} is not a JSON object ({e}) — completing with evidence only"
            );
            None
        }
    }
}

/// The `route` arg: a JSON array of `{kind, step, metadata}` objects,
/// or a single such object read as a list of one (the v3 shape, still
/// accepted so a tenant's own rule row keeps parsing). Bad rule
/// authoring is permanent, so a malformed value — or one malformed
/// entry — is a warning and an EMPTY list, never an error: the
/// obligation then runs as v2 did.
fn parse_routes(args: &[(String, Value)], rule: &str) -> Vec<Route> {
    let Some(Value::String(src)) = arg(args, "route") else {
        return Vec::new();
    };
    match parse_route_literal(src) {
        Some(routes) => routes,
        None => {
            tracing::warn!(
                rule = %rule,
                "route is not a JSON object (or a non-empty array of objects) with \
                 kind/step/metadata — completing without routing"
            );
            Vec::new()
        }
    }
}

/// Decode the rule's literal route for both invocation and tenant check.
/// A single object is a list of one. An empty list or a malformed entry
/// makes the entire literal unreadable.
pub fn parse_route_literal(src: &str) -> Option<Vec<Route>> {
    let entries = match serde_json::from_str::<serde_json::Value>(src).ok()? {
        serde_json::Value::Array(list) if !list.is_empty() => list,
        one @ serde_json::Value::Object(_) => vec![one],
        _ => return None,
    };
    entries
        .iter()
        .map(|v| {
            Some(Route {
                kind: v.get("kind")?.as_str()?.to_string(),
                step: v.get("step")?.as_str()?.to_string(),
                metadata: v.get("metadata")?.as_object()?.clone(),
            })
        })
        .collect()
}

pub(crate) fn is_open(step: &serde_json::Value) -> bool {
    step.get("status")
        .and_then(|v| v.as_str())
        .is_some_and(|st| OPEN_STATUSES.contains(&st))
}

/// The one open step among `allowed`, if any.
fn open_step<'a>(job: &'a serde_json::Value, allowed: &[&str]) -> Option<&'a serde_json::Value> {
    allowed
        .iter()
        .filter_map(|slug| step_by_slug(job, slug))
        .find(|s| is_open(s))
}

/// Does this step already carry `closing_id` under `evidence_key`, as
/// `evidence_id`?
fn stamped_by(
    step: &serde_json::Value,
    evidence_key: &str,
    evidence_id: &str,
    closing_id: &str,
) -> bool {
    step.get("metadata")
        .and_then(|m| m.get(evidence_key))
        .and_then(|e| e.get(evidence_id))
        .and_then(|v| v.as_str())
        == Some(closing_id)
}

/// Is this key unset on the step? Absent, or the `""` placeholder.
///
/// `user-feedback` and `backlog-item` default their design-review's
/// `verdict` to `""` — the key boss-expr needs PRESENT before the step
/// completes, and (the Workflow's own words) "an empty string can never
/// be an enum member, so the lint reads it as the unset placeholder".
/// `fill` read presence alone, so on a design-review this obligation
/// would have kept the placeholder and PUT `verdict: ""` — a 400 at
/// the write, and the loop breaking exactly where it was fixed
/// (backlog 5f0b2661, found by the design-close witness test). A
/// person's real verdict is never the empty string, so this cannot
/// overwrite one.
pub(crate) fn is_unset(v: Option<&serde_json::Value>) -> bool {
    match v {
        None => true,
        Some(serde_json::Value::String(s)) => s.is_empty(),
        Some(_) => false,
    }
}

/// The template's keys the step as read (`existing`) holds unset —
/// metadata a person already wrote is their record, not this
/// obligation's to overwrite — with string values substituting the
/// car's facts. Only those keys: they ride the step merge door, which
/// keeps the rest (backlog e39a9d2a).
fn fill(
    existing: &serde_json::Map<String, serde_json::Value>,
    template: &serde_json::Map<String, serde_json::Value>,
    shipped: &Shipped,
) -> serde_json::Map<String, serde_json::Value> {
    let mut fields = serde_json::Map::new();
    for (k, v) in template {
        if !is_unset(existing.get(k)) {
            continue;
        }
        let v = match v {
            serde_json::Value::String(s) => {
                let base = s
                    .replace("{branch}", &shipped.branch)
                    .replace("{car}", &shipped.car)
                    .replace("{title}", &shipped.title);
                // The answer's groups (v5): a numeric group renders as
                // its digits, a string as itself.
                serde_json::Value::String(shipped.answer.iter().fold(base, |acc, (name, val)| {
                    let text = match val {
                        serde_json::Value::String(t) => t.clone(),
                        other => other.to_string(),
                    };
                    acc.replace(&format!("{{{name}}}"), &text)
                }))
            }
            other => other.clone(),
        };
        fields.insert(k.clone(), v);
    }
    fields
}

/// What a verb that ran and failed left behind (v6): its exit, and the
/// line that says why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VerbFailure {
    pub exit: String,
    pub line: String,
}

/// The dedup key a failure alert carries: the request whose verb
/// failed. One alert per failed request while it is open.
pub(crate) const FOR_REQUEST: &str = "for_request";

/// How a verb says it stopped, in the order the line is looked for:
/// the forge verbs' `fail()` prints `FAILED — …` and their `refuse()`
/// prints `REFUSED — …`. `REFUSED` earns a pass of its own rather than
/// riding the last-line fallback because `refuse()` prints a SECOND
/// line after the reason — `  Nothing was written.` — which the
/// fallback would hand the alert: true, and not a verdict (CLAUDE.md
/// §Diagnosis, a verdict must name what failed).
const FAILURE_MARKERS: [&str; 2] = ["FAILED", "REFUSED"];

/// PURE over the closing packet: `Some` when its `execute` step records
/// a non-zero `exit_code` other than the estate's not-yet
/// ([`boss_jobs::ops_execution::NOT_YET_EXIT`]), an answer with no
/// trustworthy exit (INDETERMINATE, design b7bb1625), or an exit 0 the
/// runner recorded `effect_unproven` beside (the verb's declared effect
/// was not shown, backlog fdbb447e) — the ops-runner's
/// record of a verb that RAN and failed (a RUNNER refusal ran nothing,
/// carries no exit, and closes `refused`, which no answered-rule fires
/// on). The line is the last one carrying the first marker above that
/// appears at all, else the last non-empty line: the runner records
/// both streams merged and a verb says why it stopped last. c98a782f's
/// line was the 4th of 4.
///
/// ONE definition of "the verb failed" for the whole answered-ops-
/// request family (CLAUDE.md §9a): `jobs.complete_linked_step` troubles
/// the step it would have completed, `ops.judge` refuses to chain the
/// next verb off it, and `maintenance.sweep.judge` refuses to read a
/// verdict out of it. A second notion of failure in any of the three
/// is the fact that lives twice.
pub(crate) fn verb_failure(closing: &serde_json::Value) -> Option<VerbFailure> {
    use boss_jobs::ops_execution::{Effect, Execution, of_packet};
    // The family judges ops-requests; another kind's `execute` step is
    // not a runner's execution record, and is not read as one.
    if closing
        .get("kind")
        .and_then(|k| k.as_str())
        .is_some_and(|k| k != "ops-request")
    {
        return None;
    }
    // HOW THE VERB ENDED IS READ BY THE ONE CLASSIFIER (design b7bb1625,
    // backlog 50a1578f), which every other reader of the record shares.
    // Until it, an answered execute with no exit, or a null one, read
    // here as NO failure — the linked step completed on a verb whose
    // result nobody recorded.
    //
    // AND ONLY ONCE THE VERB HAS RUN (backlog 26da8a5c): `of_packet` is
    // `None` while `execute` is absent or not completed, because the
    // runner lands its keys before the status (2aa2b19e). This read
    // `classify` on the step whatever its status, so a tenant-reviewer's
    // `review` completing ahead of approval read the empty execute as
    // INDETERMINATE: the delivery rule troubled run e3a608c3 instead of
    // delivering it and filed "merge-tenant-main FAILED" 17 minutes
    // before the verb ran clean (ops-request 9d9034b4). `ops.judge` and
    // `maintenance.sweep.judge` read answered requests, whose execute
    // has completed, and see no change.
    let execution = of_packet(closing)?;
    let meta = step_by_slug(closing, super::ops_judge::REPORT_STEP)?.get("metadata")?;
    let exit = match execution {
        // AN EXIT 0 IS NOT AN EFFECT (backlog fdbb447e part 1): the
        // runner judged the verb's declared effect on this run and
        // recorded that it was NOT shown. That is a verb that did not do
        // its job, whatever its exit — the shape the daily prune's proof
        // missed.
        Execution::Answered {
            effect: Effect::Unproven(why),
        } => {
            return Some(VerbFailure {
                exit: "0".to_string(),
                line: format!("EFFECT NOT SHOWN — {}", why.trim()),
            });
        }
        Execution::Answered { .. } | Execution::Refused { .. } => return None,
        // An unknown result is a failure in every judge here: never a
        // success, never "nothing ran". The exit it recorded, if any, is
        // kept as recorded; none is spelled `unrecorded`, never a number.
        Execution::Indeterminate { raw, cause } => {
            return Some(VerbFailure {
                exit: raw.unwrap_or_else(|| "unrecorded".to_string()),
                line: format!("INDETERMINATE — {cause}"),
            });
        }
        // The one nonzero exit that is NOT a failure HERE (53f54b3f):
        // EX_TEMPFAIL, the estate's `not yet`. A verb that cannot answer
        // YET says so and exits 75 without measuring or writing anything
        // — `publish-drift` on a checkout behind the newest converged
        // train (infra/gcp/publish-drift.sh), `publish-github-pr`'s
        // `not_yet`, `install.sh` with no image in the registry,
        // `checkout-lock` that never came — and the recorded-probe
        // contract spells the same code the same way. A not-yet claims
        // nothing, so there is nothing to trouble a step over and nothing
        // to alert about. Treating it as a failure would have filed an
        // urgent packet on every converge that moved ahead of boss-gcp's
        // checkout, which is most of them. The classifier reads it
        // `failed` with `not_yet()`; the exemption is this family's.
        e @ Execution::Failed { .. } if e.not_yet() => return None,
        Execution::Failed { exit, .. } => exit,
    };
    let output = meta.get("output").and_then(|v| v.as_str()).unwrap_or("");
    let mut lines = output.lines().map(str::trim).filter(|l| !l.is_empty());
    let line = FAILURE_MARKERS
        .iter()
        .find_map(|marker| lines.clone().rfind(|l| l.contains(marker)))
        .or_else(|| lines.next_back())
        .unwrap_or("(no output recorded)")
        .to_string();
    Some(VerbFailure { exit, line })
}

#[cfg(test)]
mod verb_failure_tests {
    use super::*;
    use boss_jobs::ops_execution::NOT_YET_EXIT;

    /// The answered request as the ops-runner completes it: the exit on
    /// the EXECUTE step, under `exit_code`, and nowhere else. That is
    /// the spelling every reader here takes — `boss ops --wait` reads
    /// it, the step surface is fed from it — and since 50fede8b it is
    /// the only one: the request-level `metadata.exit` the runner used
    /// to write beside it was a second spelling nothing read.
    fn answered(exit: &str, output: &str) -> serde_json::Value {
        json!({
            "id": "r", "kind": "ops-request", "status": "closed",
            "metadata": { "verb": "publish-drift" },
            "steps": [{
                "id": "r-execute", "spec_slug": "execute", "status": "completed",
                "metadata": { "disposition": "answered", "exit_code": exit, "output": output },
            }],
        })
    }

    #[test]
    fn a_clean_exit_is_no_failure() {
        assert_eq!(verb_failure(&answered("0", "all good\n")), None);
    }

    /// EX_TEMPFAIL (53f54b3f). `publish-drift` on a checkout behind the
    /// newest converged train prints `not yet: …` and exits 75 having
    /// measured nothing and written nothing — the hand `until --check
    /// ok` wait, as a verdict. It is not a failure: nothing to trouble
    /// a step over, nothing to alert about, and it happens on most
    /// converges.
    #[test]
    fn a_not_yet_is_no_failure() {
        let out = "publish-drift: not yet: checkout at cb053ed6, main at 4cb3d3a7 — nothing compared, nothing published\n";
        assert_eq!(verb_failure(&answered(NOT_YET_EXIT, out)), None);
    }

    #[test]
    fn a_verb_that_ran_and_failed_carries_its_exit_and_its_last_failed_line() {
        let out = "publish-github-pr: pushing\npublish-github-pr: FAILED — remote rejected\n";
        let f = verb_failure(&answered("1", out)).expect("exit 1 is a failure");
        assert_eq!(f.exit, "1");
        assert_eq!(f.line, "publish-github-pr: FAILED — remote rejected");
    }

    /// AN EXIT 0 IS NOT AN EFFECT (backlog fdbb447e part 1). The runner
    /// records `effect_unproven` beside an exit 0 whose declared effect
    /// the run did not show; every judge in this family reads that as a
    /// failure, with the runner's reason as the line — so a chain does
    /// not spend a `--for-real` on it, a linked step is troubled rather
    /// than completed, and a watch files its alarm.
    #[test]
    fn an_exit_0_whose_effect_was_not_shown_is_a_failure() {
        let mut closing = answered("0", "acts: REFUSED — the keep set could not be derived\n");
        closing["steps"][0]["metadata"]["effect_unproven"] = json!(
            "exit 0, and no line of the output matches the effect this verb declares (^acts: OK)"
        );
        let f = verb_failure(&closing).expect("an unshown effect is a failure");
        assert_eq!(f.exit, "0");
        assert_eq!(
            f.line,
            "EFFECT NOT SHOWN — exit 0, and no line of the output matches the effect this verb declares (^acts: OK)"
        );

        // A shown effect, or a verb that declares no read-back, is not.
        let mut shown = answered("0", "acts: OK — deleted 3\n");
        shown["steps"][0]["metadata"]["effect"] = json!("acts: OK — deleted 3");
        assert_eq!(verb_failure(&shown), None);
        let mut unread = answered("0", "acts: done\n");
        unread["steps"][0]["metadata"]["effect_unread"] = json!("prints no re-list");
        assert_eq!(verb_failure(&unread), None);
    }

    /// AN ANSWER WITH NO TRUSTWORTHY EXIT IS NOT A SUCCESS (design
    /// b7bb1625, backlog 50a1578f). The runner writes an exit on every
    /// invocation, so an answered execute with none — or with one that is
    /// not an exit status — says the verb was invoked and not how it
    /// ended. Read as no failure, it completed the linked step and filed
    /// no alert; it is INDETERMINATE, and every judge here refuses it.
    #[test]
    fn an_answer_with_no_trustworthy_exit_is_a_failure() {
        let mut missing = answered("0", "moving\n");
        missing["steps"][0]["metadata"]["exit_code"] = json!(null);
        let f = verb_failure(&missing).expect("an unrecorded exit is no success");
        assert_eq!(f.exit, "unrecorded");
        assert!(
            f.line.starts_with("INDETERMINATE — ") && f.line.contains("no exit was recorded"),
            "{}",
            f.line
        );
        let f = verb_failure(&answered("", "moving\n")).expect("an empty exit is no success");
        assert_eq!(f.exit, "unrecorded");
        let f = verb_failure(&answered("-1", "moving\n")).expect("a malformed exit is no success");
        assert_eq!(f.exit, "-1");
        assert!(f.line.starts_with("INDETERMINATE — "), "{}", f.line);
    }

    /// A VERB THAT HAS NOT RUN HAS NOT FAILED (backlog 26da8a5c). The
    /// rule `agent-run-delivers-when-its-step-is-done` hands this judge
    /// whatever packet hosts the completed step, and for a
    /// tenant-reviewer that is an ops-request whose `review` completed
    /// while `execute` still waited on approval. An execute that is not
    /// completed holds no answer — the runner lands its keys before the
    /// status (2aa2b19e) — so it is no failure, whatever its keys say:
    /// read as INDETERMINATE it filed an urgent "merge-tenant-main
    /// FAILED" 17 minutes before the verb ran, and left run e3a608c3
    /// undelivered. `of_packet` has refused it since it was written.
    #[test]
    fn an_execute_not_yet_completed_is_no_failure() {
        for status in ["pending", "ready", "active"] {
            let mut waiting = answered("0", "");
            waiting["status"] = json!("open");
            waiting["steps"][0]["status"] = json!(status);
            waiting["steps"][0]["metadata"] = json!({});
            assert_eq!(verb_failure(&waiting), None, "an empty {status} execute");
            // The runner's keys land before its status: a half-written
            // record is still no answer.
            waiting["steps"][0]["metadata"] = json!({ "disposition": "answered" });
            assert_eq!(
                verb_failure(&waiting),
                None,
                "a half-written {status} execute"
            );
        }
        let mut none = answered("0", "");
        none["steps"] = json!([{ "id": "r-review", "spec_slug": "review", "status": "completed" }]);
        assert_eq!(verb_failure(&none), None, "a packet with no execute step");
    }

    /// The runner records 124 when it kills a verb at its timeout — the
    /// truncated-report case the judges must never read a verdict out
    /// of, and the one with no FAILED line of its own.
    #[test]
    fn a_killed_verb_is_a_failure_and_its_last_line_says_so() {
        let out = "disk-report: reading df\n\n[ops-runner: command killed at 300s timeout]\n";
        let f = verb_failure(&answered("124", out)).expect("exit 124 is a failure");
        assert_eq!(f.exit, "124");
        assert_eq!(f.line, "[ops-runner: command killed at 300s timeout]");
    }
}

/// PURE: the urgent packet one failed verb becomes — named after the
/// verb, the request and the step it leaves open, the FAILED line
/// verbatim under `failed`, the request under `for_request` (the dedup
/// key). Subject: the troubled packet's own, so "what went wrong with
/// this publish" answers from Subject history.
#[allow(clippy::too_many_arguments)]
pub(crate) fn failure_alert_body(
    closing_id: &str,
    verb: &str,
    target_id: &str,
    target: &serde_json::Value,
    step_slug: &str,
    failure: &VerbFailure,
    owner: &str,
    ctx: &InvocationContext,
) -> serde_json::Value {
    let target_kind = target
        .get("kind")
        .and_then(|v| v.as_str())
        .unwrap_or("packet");
    let target_title = target.get("title").and_then(|v| v.as_str()).unwrap_or("");
    let req8 = closing_id.get(..8).unwrap_or(closing_id);
    let tgt8 = target_id.get(..8).unwrap_or(target_id);
    let subject = target
        .get("subject")
        .filter(|s| {
            s.get("id")
                .and_then(|v| v.as_str())
                .is_some_and(|id| !id.is_empty())
        })
        .cloned()
        .unwrap_or_else(|| json!({ "subject_kind": "custom", "id": "bosspipeline" }));
    json!({
        "kind": "backlog-item",
        "title": format!(
            "{verb} FAILED (exit {}) on ops-request {req8}: {target_kind} {tgt8} stays at {step_slug}",
            failure.exit
        ),
        "subject": subject,
        // The platform owner as the registry answers it, or nobody for
        // the jobs API to resolve from the kind's owner_role (3c23662d).
        "owner_id": owner,
        "priority": "critical",
        "status": "open",
        "tags": [],
        "metadata": {
            "input_channel": super::common::lane_label(InputChannel::PipelineFailure),
            "area": "platform",
            FOR_REQUEST: closing_id,
            "for_packet": target_id,
            "verb": verb,
            "exit": failure.exit,
            "failed": failure.line,
            "step": step_slug,
            "reporter": ctx.rule_name,
            "triggered_by_event_id": ctx.triggering_event_id,
            "detail": format!(
                "Filed by {} (backlog f47861a5): ops-request {req8} ran `{verb}` on the host and \
                 the verb FAILED (exit {}); the request closed `answered`, because the verb ran. \
                 The {target_kind} it was filed for ({tgt8}, \"{target_title}\") is left at its \
                 `{step_slug}` step, which stays open with the same line under `failed` — the \
                 verb did not do what the step records. The verb's last line: {}",
                ctx.rule_name, failure.exit, failure.line
            ),
        },
    })
}

impl JobsCompleteLinkedStep {
    /// THE FAILURE MODE (v6, f47861a5): `on_failure = "annotate-and-
    /// alert"`. The verb the closing request ran FAILED, so the open
    /// step on the far end is not completed — it is not done — and it
    /// is not left untouched either, which is what happened to publish
    /// 254177e2's open-pr for five hours. The alert is filed FIRST and
    /// the step annotated second, naming the alert: a redelivery after
    /// the alert landed but before the note did finds the open alert
    /// by `for_request` and reuses it, and one after both landed finds
    /// `failed_source` on the step and writes nothing. Nothing open to
    /// annotate (a person completed it, or the fork never opened it)
    /// is silent, like a redelivery against a completed branch.
    #[allow(clippy::too_many_arguments)]
    async fn annotate_and_alert(
        &self,
        closing_id: &str,
        closing_meta: &serde_json::Value,
        target_id: &str,
        target: &serde_json::Value,
        allowed: &[&str],
        failure: &VerbFailure,
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let rule = ctx.rule_name.as_str();
        let Some(step) = open_step(target, allowed) else {
            return Ok(());
        };
        let Some(step_id) = step.get("id").and_then(|v| v.as_str()) else {
            return Ok(());
        };
        if step
            .get("metadata")
            .and_then(|m| m.get("failed_source"))
            .and_then(|v| v.as_str())
            == Some(closing_id)
        {
            return Ok(());
        }
        let slug = step
            .get("spec_slug")
            .and_then(|v| v.as_str())
            .unwrap_or(allowed.first().copied().unwrap_or("step"));
        let verb = closing_meta
            .get("verb")
            .and_then(|v| v.as_str())
            .unwrap_or("the verb");
        let base = self.jobs_base.trim_end_matches('/');

        let open =
            super::common::open_jobs_of_kind(&self.client, base, "backlog-item", rule).await?;
        let meta_is = |j: &serde_json::Value, key: &str, want: &str| {
            j.get("metadata")
                .and_then(|m| m.get(key))
                .and_then(|v| v.as_str())
                == Some(want)
        };
        // ONE ALERT PER TROUBLED STEP (backlog fd808d90). This request's
        // own alert first — a redelivery — and then any open alert the
        // same verb filed for the same step of the same packet. A verb
        // re-filed on a clock (reread-publish-pr-every-15-minutes) that
        // keeps failing on one packet is one fact while it stands: the
        // alert per REQUEST this used to file would have been ninety-six
        // urgent items a day for publish 8d7a3507, the silence traded
        // for noise. Once that alert is closed, the next failure files
        // afresh.
        let alert_id = match open
            .iter()
            .find(|j| meta_is(j, FOR_REQUEST, closing_id))
            .or_else(|| {
                open.iter().find(|j| {
                    meta_is(j, "for_packet", target_id)
                        && meta_is(j, "step", slug)
                        && meta_is(j, "verb", verb)
                })
            })
            .and_then(|j| j.get("id").and_then(|v| v.as_str()))
        {
            Some(existing) => {
                // The step already says this, under this alert: the
                // failure repeated, and the request that repeated it is
                // its own record. Nothing new to write.
                let said = |key: &str, want: &str| {
                    step.get("metadata")
                        .and_then(|m| m.get(key))
                        .and_then(|v| v.as_str())
                        == Some(want)
                };
                if said("failed", &failure.line) && said("alert", existing) {
                    return Ok(());
                }
                existing.to_string()
            }
            None => {
                let owner = super::common::owner_for_filing(self.owner.as_ref(), rule).await;
                let body = failure_alert_body(
                    closing_id, verb, target_id, target, slug, failure, &owner, ctx,
                );
                super::common::post_json_minted_id(
                    &self.client,
                    &format!("{base}/api/jobs"),
                    &body,
                    rule,
                )
                .await?
            }
        };

        // The step-side merge door (PATCH .../steps/{id}/metadata):
        // top-level keys merged server-side, status untouched — the
        // step stays open, because it is.
        super::common::write_json(
            &self.client,
            reqwest::Method::PATCH,
            &format!("{base}/api/jobs/{target_id}/steps/{step_id}/metadata"),
            &json!({
                "failed": failure.line,
                "failed_exit": failure.exit,
                "failed_source": closing_id,
                "alert": alert_id,
            }),
            rule,
        )
        .await?;
        tracing::warn!(
            rule = %rule,
            request = %closing_id,
            packet = %target_id,
            alert = %alert_id,
            "{verb} FAILED (exit {}) — `{slug}` annotated and left open; {}",
            failure.exit,
            failure.line
        );
        Ok(())
    }

    /// The evidence. "The work you asked for shipped" is only worth
    /// saying if it names WHAT shipped — an id and a title a reader
    /// can go look at, plus the train that carried it and the
    /// generation it landed in when those are reachable. Absent facts
    /// are null, never invented.
    async fn shipped(
        &self,
        close: &Close<'_>,
        answer: &serde_json::Map<String, serde_json::Value>,
        ctx: &InvocationContext,
    ) -> Shipped {
        let (closing_id, closing, closing_meta) = (close.id, &close.job, &close.meta);
        let branch = closing_meta.get("branch").and_then(|v| v.as_str());
        let title = closing.get("title").and_then(|v| v.as_str()).unwrap_or("");
        let train_id = closing_meta
            .get("train")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        // Best-effort: a train we cannot read costs us the generation,
        // not the obligation. The packet still gets completed.
        let generation = match train_id {
            Some(t) => self
                .get_job(t, &ctx.rule_name)
                .await
                .ok()
                .as_ref()
                .and_then(|train| step_by_slug(train, "deployed"))
                .and_then(|s| s.get("metadata"))
                .and_then(|m| m.get("deployed"))
                .and_then(|v| v.as_str())
                .and_then(deployed_generation)
                .map(str::to_string),
            None => None,
        };
        // The closing packet, named as the rule names it: `car` unless
        // it says otherwise (`evidence_id`, backlog 65d7de09).
        let id_key = close.evidence_id;
        let mut evidence = json!({
                id_key: closing_id,
                "title": title,
                // The car's BRANCH, from its metadata — not its
                // subject. Until 2026-08-17 this read `subject.id`, so
                // the evidence on every closed packet named the wrong
                // thing plausibly enough to read past: `9150dc6b` and
                // `865992c1` both closed saying `branch: "bosspipeline"`
                // (the subject) instead of `fix/publish-car-real-head`
                // and `fix/gate-headroom-guard`, and `bcaf4a54` said
                // `infra/forge/reap-dead-ci-jobs.sh` because that
                // packet's subject was a file path. A wrong-but-
                // believable evidence field is worse than a missing
                // one: closing on evidence is supposed to save the
                // next reader from re-deriving it.
                "branch": branch,
                "outcome": ctx.event_payload.get("outcome").and_then(|v| v.as_str()),
                "closed_on": ctx.event_payload.get("closed_on").cloned(),
                "train": train_id,
                "generation": generation,
                "by_rule": ctx.rule_name,
        });
        // WHICH STEP (v7, dd6d44b7). Present on a `step.done.<kind>`
        // marker and absent on a Job close, and written only when the
        // event carried it — a key that would be null on every Job
        // close says nothing, while on a step-sourced edge it is the
        // whole point: one packet hosts a run per step, so "the work
        // you asked for was delivered" is only true of ONE of them.
        if let Some(step_id) = ctx.event_payload.get("step_id").and_then(|v| v.as_str()) {
            evidence["step"] = json!(step_id);
        }
        // WHERE IT WAS BUILT (backlog a3355e14). `boss gate` stamps the
        // worktree it was launched from beside a run's `agent_run` edge,
        // because the gate is the only party that knows it: the run
        // packet used to record the DISPATCHER's cwd, a property of a
        // different session. Written only when the closing packet
        // carries one, like `step` above — an absent stamp is absent
        // here too, never a guessed path.
        if let Some(wt) = closing_meta
            .get("worktree")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            evidence["worktree"] = json!(wt);
        }
        Shipped {
            car: closing_id.to_string(),
            branch: branch.unwrap_or("(no branch recorded)").to_string(),
            title: title.to_string(),
            evidence,
            answer: answer.clone(),
        }
    }

    /// Complete `step` on `target_id`: the template's vocabulary
    /// (keys the step as read holds unset, only) plus the evidence
    /// under `evidence_key` — through the step merge door, then the
    /// status alone (`common::complete_step`, backlog e39a9d2a). This
    /// was one PUT of the step's metadata AS READ plus those keys; the
    /// PUT replaces metadata wholesale, so a key written to the step
    /// between the read and the PUT was refused 409 under stage 1 and
    /// is refused under the decided end state however the body is
    /// built. The merge door keeps what it is not sent.
    async fn complete_step(
        &self,
        target_id: &str,
        step: &serde_json::Value,
        template: Option<&serde_json::Map<String, serde_json::Value>>,
        shipped: &Shipped,
        evidence_key: &str,
        rule: &str,
    ) -> Result<(), HandlerError> {
        let Some(step_id) = step.get("id").and_then(|v| v.as_str()) else {
            return Ok(());
        };
        let existing = match step.get("metadata") {
            Some(serde_json::Value::Object(m)) => m.clone(),
            _ => serde_json::Map::new(),
        };
        let mut fields = template
            .map(|t| fill(&existing, t, shipped))
            .unwrap_or_default();
        fields.insert(evidence_key.to_string(), shipped.evidence.clone());
        // The step as read, so a run's claimed `building` is exited by
        // naming its claim: the green and the delivery free the slot at
        // the verdict, not at the lease (backlog 7b5195ea).
        super::common::complete_read_step(
            &self.client,
            self.jobs_base.trim_end_matches('/'),
            target_id,
            step_id,
            step,
            fields,
            rule,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::response::IntoResponse;
    use axum::{Json, Router, extract::Path, routing::get};
    use std::sync::Mutex;

    #[test]
    fn a_full_uuid_is_followed() {
        assert_eq!(unusable_link("bb86d687-4e08-4a55-8b0e-1e0e63d6bb5f"), None);
    }

    #[test]
    fn an_eight_char_prefix_is_skipped_not_retried() {
        // The real one: car bc6c061a's backlog_item, which NAKed eight
        // times and dead-lettered the event when train 20260815-0621
        // merged.
        let why = unusable_link("bb86d687").expect("a prefix cannot name a Job");
        assert!(why.contains("skipping"), "the message says what it did");
        assert!(why.contains("normalis"), "and what would fix it");
    }

    #[test]
    fn near_misses_are_skipped_too() {
        // Right length, wrong shape; and right shape, wrong alphabet.
        assert!(unusable_link("bb86d687-4e08-4a55-8b0e-1e0e63d6bb5").is_some());
        assert!(unusable_link("zz86d687-4e08-4a55-8b0e-1e0e63d6bb5f").is_some());
        assert!(unusable_link("").is_some());
    }

    fn ctx(payload: serde_json::Value) -> InvocationContext {
        InvocationContext {
            event_timestamp: None,
            rule_name: "complete-feedback-branch-on-car-merged".into(),
            triggering_event_id: "evt-close-1".into(),
            triggering_topic: "jobs.job.closed".into(),
            event_payload: payload,
        }
    }

    /// The owner port every case here constructs the handler with. No
    /// case in this module files an alert (the failure mode's tests
    /// live in tests/publish_pr_answer.rs, where a fixture may spell
    /// the forge's address), so the fixed owner is never read.
    pub(super) fn test_owner() -> Arc<dyn boss_core::platform_owner::PlatformOwner> {
        Arc::new(boss_core::platform_owner::Fixed("emp-owner".into()))
    }

    fn args() -> Vec<(String, Value)> {
        vec![
            ("link".to_string(), Value::String("backlog_item".into())),
            (
                "steps".to_string(),
                Value::String("investigate,design-review,build".into()),
            ),
        ]
    }

    /// v2 rule args (migration 150): the completion vocabulary rides
    /// as data.
    fn args_with_done_metadata() -> Vec<(String, Value)> {
        let mut a = args();
        a.push((
            "done_metadata".to_string(),
            Value::String(
                r#"{"verdict": "approved", "answer": "shipped: {branch} — {title}"}"#.into(),
            ),
        ));
        a
    }

    const CAR: &str = "11111111-1111-1111-1111-111111111111";
    const PACKET: &str = "22222222-2222-2222-2222-222222222222";
    const TRAIN: &str = "33333333-3333-3333-3333-333333333333";
    const BRANCH_STEP: &str = "44444444-4444-4444-4444-444444444444";

    fn car(metadata: serde_json::Value) -> serde_json::Value {
        json!({
            "id": CAR,
            "kind": "ship-a-change",
            "title": "Close the feedback loop",
            "status": "closed",
            // The subject is NOT the branch, and this fixture used to
            // pretend it was — its subject id read "feat/feedback-
            // obligation", which made the evidence binding look right
            // while it read `subject.id`. A fixture whose two fields
            // are indistinguishable cannot catch them being confused.
            "subject": { "subject_kind": "custom", "id": "bosspipeline" },
            "metadata": metadata,
            "steps": [],
        })
    }

    /// A live feedback packet whose triage routed to `build`, so the
    /// `build` branch is ready and the others stayed pending.
    fn packet(build_status: &str) -> serde_json::Value {
        json!({
            "id": PACKET,
            "kind": "user-feedback",
            "title": "Feedback on /system/flow",
            "status": if build_status == "completed" { "closed" } else { "open" },
            "metadata": { "submitted_by": "emp-bootstrap-admin" },
            "steps": [
                { "id": "s-triage", "spec_slug": "triage", "status": "completed",
                  "metadata": { "disposition": "build" } },
                { "id": "s-investigate", "spec_slug": "investigate", "status": "pending",
                  "metadata": {} },
                { "id": BRANCH_STEP, "spec_slug": "build", "status": build_status,
                  "metadata": { "authority_role": "platform-admin" } },
            ],
        })
    }

    fn train() -> serde_json::Value {
        json!({
            "id": TRAIN,
            "kind": "pr-train",
            "title": "train/2026-08-13-pm",
            "status": "closed",
            "steps": [
                { "id": "t-deployed", "spec_slug": "deployed", "status": "completed",
                  "metadata": { "deployed": "main@abc1234; playground" } },
            ],
        })
    }

    pub(super) type Puts = Arc<Mutex<Vec<(String, serde_json::Value)>>>;

    /// Stand-in for jobs-api: serves the Jobs by id, records every
    /// step PUT, and records every job-metadata PATCH — the noop-note
    /// write the first mock had no route for, which is how a write
    /// that 422'd in production passed every test (c65110d6).
    ///
    /// STATEFUL since the route (v3): a step PUT lands on the stored
    /// Job, and the mock plays the one `ready_when` the route depends
    /// on — a `pending` `build` step becomes `ready` once `triage`
    /// completes with `disposition = "build"` — standing in for
    /// jobs-api's own re-evaluation on the write. The handler routes,
    /// re-reads, and must find the branch it opened.
    ///
    /// THE STEP DOORS AS THE DECIDED END STATE HAS THEM (e39a9d2a): a
    /// step PUT carrying metadata is refused 409; the fields go through
    /// the step merge door first. `puts` records each COMPLETION as
    /// `(step_id, {status, metadata})`, where `metadata` is exactly what
    /// the merge door received for that step since its last flip — what
    /// the completion wrote, never the step's stored keys. A flip with no
    /// merge before it records empty metadata, so the order is pinned.
    pub(super) async fn mock_jobs(jobs: Vec<serde_json::Value>) -> (String, Puts, Puts) {
        let patches: Puts = Arc::new(Mutex::new(Vec::new()));
        let puts: Puts = Arc::new(Mutex::new(Vec::new()));
        let merged: Arc<
            Mutex<std::collections::HashMap<String, serde_json::Map<String, serde_json::Value>>>,
        > = Arc::default();
        let (put_merged, merge_merged) = (merged.clone(), merged.clone());
        let by_id: Arc<Mutex<std::collections::HashMap<String, serde_json::Value>>> =
            Arc::new(Mutex::new(
                jobs.into_iter()
                    .map(|j| (j["id"].as_str().unwrap_or_default().to_string(), j))
                    .collect(),
            ));

        let get_puts = puts.clone();
        let get_jobs = by_id.clone();
        let put_jobs = by_id.clone();
        let merge_jobs = by_id.clone();
        let app = Router::new()
            .route(
                "/api/jobs/{id}",
                get(move |Path(id): Path<String>| {
                    let by_id = get_jobs.clone();
                    async move {
                        by_id
                            .lock()
                            .unwrap()
                            .get(&id)
                            .cloned()
                            .map(Json)
                            .ok_or(axum::http::StatusCode::NOT_FOUND)
                    }
                }),
            )
            .route(
                "/api/jobs/{id}/steps/{step_id}",
                axum::routing::put(
                    move |Path((id, step_id)): Path<(String, String)>,
                          Json(body): Json<serde_json::Value>| {
                        let puts = get_puts.clone();
                        let by_id = put_jobs.clone();
                        let merged = put_merged.clone();
                        async move {
                            // The decided end state (e39a9d2a).
                            if let Some(refused) =
                                super::super::listing_stub::end_state_step_put(&id, &step_id, &body)
                            {
                                return refused;
                            }
                            let wrote = merged.lock().unwrap().remove(&step_id).unwrap_or_default();
                            let mut completion = body.clone();
                            completion["metadata"] = serde_json::Value::Object(wrote);
                            puts.lock().unwrap().push((step_id.clone(), completion));
                            if let Some(job) = by_id.lock().unwrap().get_mut(&id) {
                                apply_step_put(job, &step_id, &body);
                            }
                            Json(json!({ "ok": true })).into_response()
                        }
                    },
                ),
            )
            // The step merge door: merged into the stored step, and held
            // as what this step's next completion wrote.
            .route(
                "/api/jobs/{id}/steps/{step_id}/metadata",
                axum::routing::patch(
                    move |Path((id, step_id)): Path<(String, String)>,
                          Json(body): Json<serde_json::Value>| {
                        let merged = merge_merged.clone();
                        let by_id = merge_jobs.clone();
                        async move {
                            if let Some(sent) = body.as_object() {
                                merged
                                    .lock()
                                    .unwrap()
                                    .entry(step_id.clone())
                                    .or_default()
                                    .extend(sent.clone());
                            }
                            if let Some(job) = by_id.lock().unwrap().get_mut(&id) {
                                merge_step_metadata(job, &step_id, &body);
                            }
                            Json(json!({ "ok": true }))
                        }
                    },
                ),
            )
            .route("/api/jobs/{id}/metadata", {
                let patches = patches.clone();
                axum::routing::patch(
                    move |Path(id): Path<String>, Json(body): Json<serde_json::Value>| {
                        let patches = patches.clone();
                        async move {
                            patches.lock().unwrap().push((id, body));
                            axum::http::StatusCode::NO_CONTENT
                        }
                    },
                )
            });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}"), puts, patches)
    }

    /// The mock's merge door: the sent keys merged into the stored
    /// step's metadata, every other key kept.
    fn merge_step_metadata(job: &mut serde_json::Value, step_id: &str, sent: &serde_json::Value) {
        let Some(steps) = job.get_mut("steps").and_then(|s| s.as_array_mut()) else {
            return;
        };
        for step in steps.iter_mut() {
            if step.get("id").and_then(|v| v.as_str()) == Some(step_id)
                && let (Some(stored), Some(sent)) = (
                    step.get_mut("metadata").and_then(|m| m.as_object_mut()),
                    sent.as_object(),
                )
            {
                for (k, v) in sent {
                    stored.insert(k.clone(), v.clone());
                }
            }
        }
    }

    /// The mock's PUT: overlay the status on the stored step (a body
    /// carrying metadata never reaches here — it is refused), then
    /// re-evaluate the single predicate the route tests rely on.
    fn apply_step_put(job: &mut serde_json::Value, step_id: &str, body: &serde_json::Value) {
        let Some(steps) = job.get_mut("steps").and_then(|s| s.as_array_mut()) else {
            return;
        };
        for step in steps.iter_mut() {
            if step.get("id").and_then(|v| v.as_str()) == Some(step_id)
                && let Some(status) = body.get("status")
            {
                step["status"] = status.clone();
            }
        }
        let routed_to_build = steps.iter().any(|s| {
            s.get("spec_slug").and_then(|v| v.as_str()) == Some("triage")
                && s.get("status").and_then(|v| v.as_str()) == Some("completed")
                && s.get("metadata")
                    .and_then(|m| m.get("disposition"))
                    .and_then(|v| v.as_str())
                    == Some("build")
        });
        if routed_to_build {
            for step in steps.iter_mut() {
                if step.get("spec_slug").and_then(|v| v.as_str()) == Some("build")
                    && step.get("status").and_then(|v| v.as_str()) == Some("pending")
                {
                    step["status"] = json!("ready");
                }
            }
        }
    }

    /// v3 rule args (a-landed-car-advances-its-backlog-item): the
    /// routing a proven car may make on an untriaged backlog item
    /// rides as data too.
    fn args_with_route() -> Vec<(String, Value)> {
        let mut a = args_with_done_metadata();
        a.push((
            "route".to_string(),
            Value::String(
                r#"{"kind": "backlog-item", "step": "triage", "metadata": {"disposition": "build", "evidence": "shipped and proven: {branch} — {title} (car {car})"}}"#.into(),
            ),
        ));
        a
    }

    fn close_marker() -> serde_json::Value {
        json!({
            "id": CAR,
            "kind": "ship-a-change",
            "outcome": "merged",
            "closed_on": "2026-08-13",
            "parent_step_id": null,
        })
    }

    /// A live packet nobody has triaged: the routing step is open and
    /// every branch this obligation may complete is still `pending`.
    fn untriaged_packet() -> serde_json::Value {
        json!({
            "id": PACKET,
            "kind": "backlog-item",
            "title": "A defect a car claims to fix",
            "status": "open",
            "metadata": {},
            "steps": [
                { "id": "s-triage", "spec_slug": "triage", "status": "ready", "metadata": {} },
                { "id": "s-investigate", "spec_slug": "investigate", "status": "pending",
                  "metadata": {} },
                { "id": BRANCH_STEP, "spec_slug": "build", "status": "pending", "metadata": {} },
            ],
        })
    }

    /// v4 rule args (1c704bb8): `route` is a LIST — one entry per kind
    /// whose triage a shipped, proven car may make. The single-object
    /// form above is still accepted; this is the shape the rule file
    /// carries now.
    fn args_with_routes() -> Vec<(String, Value)> {
        let mut a = args_with_done_metadata();
        a.push((
            "route".to_string(),
            Value::String(
                r#"[{"kind": "backlog-item", "step": "triage", "metadata": {"disposition": "build", "evidence": "shipped and proven: {branch} — {title} (car {car})"}}, {"kind": "user-feedback", "step": "triage", "metadata": {"disposition": "build", "evidence": "shipped and proven: {branch} — {title} (car {car})"}}]"#.into(),
            ),
        ));
        a
    }

    /// A live `user-feedback` packet nobody has triaged, in the shape
    /// the live Workflow gives it: `submitted` fired, `triage` open,
    /// every branch (and `needs-info`) still `pending`. The packet a
    /// car parked with `--park-backlog-item` names when what it was
    /// parked against is feedback rather than a backlog item.
    fn untriaged_feedback() -> serde_json::Value {
        json!({
            "id": PACKET,
            "kind": "user-feedback",
            "title": "A page for the codebase stats",
            "status": "open",
            "metadata": { "submitted_by": "emp-david" },
            "steps": [
                { "id": "s-submitted", "spec_slug": "submitted", "status": "completed",
                  "metadata": {} },
                { "id": "s-triage", "spec_slug": "triage", "status": "ready", "metadata": {} },
                { "id": "s-investigate", "spec_slug": "investigate", "status": "pending",
                  "metadata": {} },
                { "id": "s-design-review", "spec_slug": "design-review", "status": "pending",
                  "metadata": {} },
                { "id": BRANCH_STEP, "spec_slug": "build", "status": "pending", "metadata": {} },
                { "id": "s-needs-info", "spec_slug": "needs-info", "status": "pending",
                  "metadata": {} },
            ],
        })
    }

    /// c65110d6: the note saying "this obligation completed nothing"
    /// must actually LAND on the car. It never did — the first
    /// `note_on_car` PUT `/api/jobs/{id}` with a metadata-only body,
    /// which the real extractor 422s for ten missing Job fields, and
    /// the first mock had no job-PUT route, so no test watched the
    /// write fail. The note rides the metadata PATCH door now, and
    /// this test is the route's first witness.
    ///
    /// ca76d8f9: and it lands on BOTH ends. The item is the side that
    /// looks like unfinished work, and it used to be told nothing.
    #[tokio::test]
    async fn an_untriaged_packet_notes_the_noop_on_both_ends() {
        let (base, puts, patches) = mock_jobs(vec![
            car(json!({ "backlog_item": PACKET, "train": TRAIN, "branch": "fix/x" })),
            untriaged_packet(),
            train(),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&args(), &ctx(close_marker())).await.expect("runs");

        assert!(
            puts.lock().unwrap().is_empty(),
            "no step completed — triage is a routing decision an obligation must not make"
        );
        let patches = patches.lock().unwrap().clone();
        assert_eq!(
            patches.len(),
            2,
            "the noop note lands once on each end: {patches:?}"
        );
        let (id, body) = &patches[0];
        assert_eq!(
            id, CAR,
            "the note lands on the CAR — the side that made the claim"
        );
        assert_eq!(body["obligation_noop"]["packet"], PACKET);
        assert!(
            body["obligation_noop"]["why"]
                .as_str()
                .unwrap_or_default()
                .contains("triage"),
            "the why names the open step a reader should look at"
        );

        let (id, body) = &patches[1];
        assert_eq!(
            id, PACKET,
            "and on the ITEM — the side that still looks like unfinished work"
        );
        assert_eq!(
            body["obligation_noop"]["car"], CAR,
            "read from the item, the note names the car that could not advance it"
        );
        assert!(
            body["obligation_noop"]["why"]
                .as_str()
                .unwrap_or_default()
                .contains("triage")
        );
    }

    /// dda0713c — the route. A car parked with `--park-backlog-item`
    /// lands, is proven, and closes `merged`; the backlog item it
    /// names is still at triage because nobody measured a claim a
    /// landed car has already settled. With a `route` on the rule row
    /// the handler completes triage with `disposition = build` +
    /// evidence naming the car, re-reads the packet, finds the `build`
    /// branch the fork opened, and completes it with the same proof —
    /// the two writes an operator made by hand on five items in one
    /// night, in the same order, through the same door.
    #[tokio::test]
    async fn a_proven_car_routes_the_backlog_item_it_names_and_completes_the_build() {
        let (base, puts, patches) = mock_jobs(vec![
            car(json!({ "backlog_item": PACKET, "train": TRAIN, "branch": "fix/x" })),
            untriaged_packet(),
            train(),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&args_with_route(), &ctx(close_marker()))
            .await
            .expect("runs");

        let calls = puts.lock().unwrap().clone();
        assert_eq!(calls.len(), 2, "triage, then build: {calls:?}");

        let (step_id, body) = &calls[0];
        assert_eq!(step_id, "s-triage", "the routing step is completed FIRST");
        assert_eq!(body["status"], "completed");
        assert_eq!(body["metadata"]["disposition"], "build");
        let evidence = body["metadata"]["evidence"].as_str().unwrap_or_default();
        assert!(
            evidence.contains("fix/x") && evidence.contains(CAR),
            "the triage evidence names the branch and the car: {evidence}"
        );
        assert_eq!(
            body["metadata"]["arrived_from"]["car"], CAR,
            "the same proof object lands on triage — which car routed it"
        );

        let (step_id, body) = &calls[1];
        assert_eq!(step_id, BRANCH_STEP, "the build branch the route opened");
        assert_eq!(body["status"], "completed");
        assert_eq!(body["metadata"]["arrived_from"]["car"], CAR);
        assert_eq!(body["metadata"]["arrived_from"]["branch"], "fix/x");
        assert_eq!(body["metadata"]["arrived_from"]["generation"], "abc1234");

        assert!(
            patches.lock().unwrap().is_empty(),
            "nothing to apologise for on the car — the obligation acted"
        );
    }

    /// A route is scoped to the kind it names. The v3 SINGLE-OBJECT
    /// form is still accepted (1c704bb8 made `route` a list without
    /// retiring the object), and under it a user-feedback packet at
    /// triage keeps the v2 answer: no step completed, the noop note
    /// lands on both ends. The list form below is what routes it.
    #[tokio::test]
    async fn the_route_applies_only_to_the_kind_it_names() {
        let mut feedback = untriaged_packet();
        feedback["kind"] = json!("user-feedback");
        let (base, puts, patches) = mock_jobs(vec![
            car(json!({ "backlog_item": PACKET, "train": TRAIN, "branch": "fix/x" })),
            feedback,
            train(),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&args_with_route(), &ctx(close_marker()))
            .await
            .expect("runs");

        assert!(puts.lock().unwrap().is_empty(), "no step completed");
        assert_eq!(
            patches.lock().unwrap().len(),
            2,
            "the noop note lands on the car and on the packet"
        );
    }

    /// An item already routed elsewhere is not re-routed. Triage chose
    /// `verify`, so `measure` is the open step — not one this
    /// obligation completes, and not one it may route around.
    #[tokio::test]
    async fn an_item_routed_elsewhere_is_left_where_its_triage_put_it() {
        let (base, puts, patches) = mock_jobs(vec![
            car(json!({ "backlog_item": PACKET, "train": TRAIN, "branch": "fix/x" })),
            json!({
                "id": PACKET,
                "kind": "backlog-item",
                "title": "A claim someone chose to re-measure",
                "status": "open",
                "metadata": {},
                "steps": [
                    { "id": "s-triage", "spec_slug": "triage", "status": "completed",
                      "metadata": { "disposition": "verify", "evidence": "measured by hand" } },
                    { "id": "s-measure", "spec_slug": "measure", "status": "ready", "metadata": {} },
                    { "id": BRANCH_STEP, "spec_slug": "build", "status": "pending", "metadata": {} },
                ],
            }),
            train(),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&args_with_route(), &ctx(close_marker()))
            .await
            .expect("runs");

        assert!(puts.lock().unwrap().is_empty(), "a person's route stands");
        let patches = patches.lock().unwrap().clone();
        assert_eq!(patches.len(), 2, "car and item: {patches:?}");
        for (on, body) in &patches {
            assert!(
                body["obligation_noop"]["why"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("measure"),
                "the note on {on} names the step a reader should look at"
            );
        }
        assert_eq!(
            patches[1].0, PACKET,
            "the item is told its car landed and could not advance it — it is the side \
             someone will read when they come back to triage it"
        );
    }

    /// Idempotent: the second delivery finds triage routed and build
    /// completed — by the first delivery, or by a person — and writes
    /// nothing, says nothing.
    #[tokio::test]
    async fn a_redelivery_after_the_route_writes_nothing() {
        let (base, puts, patches) = mock_jobs(vec![
            car(json!({ "backlog_item": PACKET, "train": TRAIN, "branch": "fix/x" })),
            json!({
                "id": PACKET,
                "kind": "backlog-item",
                "title": "Already advanced",
                // Still `open`: the `closed` outcome fires on the
                // dispatcher's next tick, and a redelivery can land
                // in that window.
                "status": "open",
                "metadata": {},
                "steps": [
                    { "id": "s-triage", "spec_slug": "triage", "status": "completed",
                      "metadata": { "disposition": "build", "evidence": "shipped",
                                    "arrived_from": { "car": CAR } } },
                    { "id": BRANCH_STEP, "spec_slug": "build", "status": "completed",
                      "metadata": { "arrived_from": { "car": CAR } } },
                ],
            }),
            train(),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&args_with_route(), &ctx(close_marker()))
            .await
            .expect("runs");

        assert!(puts.lock().unwrap().is_empty());
        assert!(patches.lock().unwrap().is_empty());
    }

    /// Bad rule authoring is permanent, so a malformed `route` must
    /// not dead-letter the event — the obligation runs as v2 did.
    #[tokio::test]
    async fn a_malformed_route_is_a_warning_not_a_dead_letter() {
        let (base, puts, patches) = mock_jobs(vec![
            car(json!({ "backlog_item": PACKET, "train": TRAIN, "branch": "fix/x" })),
            untriaged_packet(),
            train(),
        ])
        .await;
        let mut a = args_with_done_metadata();
        a.push(("route".to_string(), Value::String("not json".into())));
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&a, &ctx(close_marker())).await.expect("runs");

        assert!(puts.lock().unwrap().is_empty());
        assert_eq!(
            patches.lock().unwrap().len(),
            2,
            "the v2 noop note lands on both ends"
        );
    }

    /// 1c704bb8 — the route list. David's feedback 9827c699 had its
    /// car built, landed and PROVEN inside seventy minutes, and the
    /// packet stayed open at triage: v3's route named `backlog-item`
    /// only, so the obligation wrote `obligation_noop` on the car and
    /// the operator closed the packet by hand ten minutes after the
    /// proof — the manual act this rule exists to remove. The v3
    /// reasoning ("a filer's decision is still theirs") does not hold
    /// when a car was PARKED AGAINST the packet: whoever built and
    /// linked the car made the routing decision, and the proven car is
    /// the evidence. So the same two writes the backlog-item route
    /// makes — triage `build` with the car as evidence, then the
    /// `build` branch the fork opened — land on a user-feedback packet
    /// when the rule row lists its kind.
    #[tokio::test]
    async fn a_proven_car_routes_the_user_feedback_it_was_parked_against() {
        let (base, puts, patches) = mock_jobs(vec![
            car(json!({ "backlog_item": PACKET, "train": TRAIN, "branch": "feat/codebase-stats" })),
            untriaged_feedback(),
            train(),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&args_with_routes(), &ctx(close_marker()))
            .await
            .expect("runs");

        let calls = puts.lock().unwrap().clone();
        assert_eq!(calls.len(), 2, "triage, then build: {calls:?}");

        let (step_id, body) = &calls[0];
        assert_eq!(step_id, "s-triage", "the routing step is completed FIRST");
        assert_eq!(body["status"], "completed");
        assert_eq!(
            body["metadata"]["disposition"], "build",
            "a disposition the live user-feedback triage admits"
        );
        let evidence = body["metadata"]["evidence"].as_str().unwrap_or_default();
        assert!(
            evidence.contains("feat/codebase-stats") && evidence.contains(CAR),
            "the triage evidence names the branch and the car: {evidence}"
        );
        assert_eq!(body["metadata"]["arrived_from"]["car"], CAR);

        let (step_id, body) = &calls[1];
        assert_eq!(step_id, BRANCH_STEP, "the build branch the route opened");
        assert_eq!(body["status"], "completed");
        assert_eq!(body["metadata"]["arrived_from"]["car"], CAR);

        assert!(
            patches.lock().unwrap().is_empty(),
            "nothing to apologise for — the obligation acted"
        );
    }

    /// The list did not narrow what v3 routed: a backlog item at
    /// triage takes the same two writes under the list form.
    #[tokio::test]
    async fn the_route_list_still_routes_the_backlog_item() {
        let (base, puts, patches) = mock_jobs(vec![
            car(json!({ "backlog_item": PACKET, "train": TRAIN, "branch": "fix/x" })),
            untriaged_packet(),
            train(),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&args_with_routes(), &ctx(close_marker()))
            .await
            .expect("runs");

        let calls = puts.lock().unwrap().clone();
        assert_eq!(calls.len(), 2, "triage, then build: {calls:?}");
        assert_eq!(calls[0].0, "s-triage");
        assert_eq!(calls[0].1["metadata"]["disposition"], "build");
        assert_eq!(calls[1].0, BRANCH_STEP);
        assert!(patches.lock().unwrap().is_empty());
    }

    /// The list is still a scope, not a licence: a kind no entry names
    /// keeps the v2 answer — nothing completed, the note on both ends.
    #[tokio::test]
    async fn the_route_list_leaves_a_kind_it_does_not_name_alone() {
        let mut other = untriaged_packet();
        other["kind"] = json!("ops-request");
        let (base, puts, patches) = mock_jobs(vec![
            car(json!({ "backlog_item": PACKET, "train": TRAIN, "branch": "fix/x" })),
            other,
            train(),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&args_with_routes(), &ctx(close_marker()))
            .await
            .expect("runs");

        assert!(puts.lock().unwrap().is_empty(), "no step completed");
        assert_eq!(
            patches.lock().unwrap().len(),
            2,
            "the noop note lands on the car and on the packet"
        );
    }

    const SECOND_PACKET: &str = "55555555-5555-5555-5555-555555555555";

    /// A second untriaged backlog item, its step ids distinct from the
    /// first's so a recorded PUT says which item it landed on.
    fn second_untriaged_packet() -> serde_json::Value {
        json!({
            "id": SECOND_PACKET,
            "kind": "backlog-item",
            "title": "The same defect, filed a second time from another angle",
            "status": "open",
            "metadata": {},
            "steps": [
                { "id": "s2-triage", "spec_slug": "triage", "status": "ready", "metadata": {} },
                { "id": "s2-investigate", "spec_slug": "investigate", "status": "pending",
                  "metadata": {} },
                { "id": "s2-build", "spec_slug": "build", "status": "pending", "metadata": {} },
            ],
        })
    }

    /// The live rule's args (v5, a994f533): v4's, plus the list key.
    fn args_with_also() -> Vec<(String, Value)> {
        let mut a = args_with_routes();
        a.push((
            "also_link".to_string(),
            Value::String("also_answers".into()),
        ));
        a
    }

    /// A CAR THAT ANSWERS TWO ITEMS CLOSES BOTH (a994f533).
    ///
    /// Measured twice on 2026-09-23: 5994de6d's fix landed in #572/#574
    /// on cars filed under other items, and cab50f4c's in #527 on car
    /// c842f18b, which named only 3ec04168. `backlog_item` holds ONE id,
    /// so the second item stayed open as landed-but-unclosed residue and
    /// `boss dispatch` handed it to a builder, who spent a run
    /// rediscovering the landing. The list edge lets the car name every
    /// item it answers, and each gets the same route and the same build
    /// completion the primary gets.
    #[tokio::test]
    async fn a_car_closes_every_item_it_also_answers() {
        let (base, puts, patches) = mock_jobs(vec![
            car(json!({
                "backlog_item": PACKET,
                "also_answers": [SECOND_PACKET],
                "train": TRAIN,
                "branch": "fix/x",
            })),
            untriaged_packet(),
            second_untriaged_packet(),
            train(),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&args_with_also(), &ctx(close_marker()))
            .await
            .expect("runs");

        let steps: Vec<String> = puts
            .lock()
            .unwrap()
            .iter()
            .map(|(s, _)| s.clone())
            .collect();
        assert_eq!(
            steps,
            vec!["s-triage", BRANCH_STEP, "s2-triage", "s2-build"],
            "the primary item first, then every listed one, each routed then built"
        );
        let calls = puts.lock().unwrap().clone();
        assert_eq!(calls[3].1["metadata"]["arrived_from"]["car"], CAR);
        assert!(patches.lock().unwrap().is_empty(), "{:?}", patches.lock());
    }

    /// Redelivery is as idempotent across the list as for one item: the
    /// second delivery finds every branch completed and writes nothing.
    #[tokio::test]
    async fn a_redelivered_close_writes_nothing_more_across_the_list() {
        let (base, puts, _) = mock_jobs(vec![
            car(json!({ "backlog_item": PACKET, "also_answers": [SECOND_PACKET] })),
            untriaged_packet(),
            second_untriaged_packet(),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        for _ in 0..2 {
            h.invoke(&args_with_also(), &ctx(close_marker()))
                .await
                .expect("runs");
        }
        assert_eq!(puts.lock().unwrap().len(), 4, "{:?}", puts.lock());
    }

    /// An element that cannot name a Job is skipped the way an unusable
    /// `backlog_item` is — said, not retried — and costs the rest of the
    /// list nothing. The list stands alone, too: a car may name its
    /// items only there.
    #[tokio::test]
    async fn an_unusable_listed_item_is_skipped_and_the_rest_still_close() {
        let (base, puts, _) = mock_jobs(vec![
            car(json!({ "also_answers": ["bb86d687", SECOND_PACKET] })),
            second_untriaged_packet(),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&args_with_also(), &ctx(close_marker()))
            .await
            .expect("runs");
        let steps: Vec<String> = puts
            .lock()
            .unwrap()
            .iter()
            .map(|(s, _)| s.clone())
            .collect();
        assert_eq!(steps, vec!["s2-triage", "s2-build"]);
    }

    /// The list is read only when the rule names it — the key is the
    /// rule row's to choose, like `link` — so a rule without
    /// `also_link` closes exactly what it closed before.
    #[tokio::test]
    async fn a_rule_that_names_no_list_reads_none() {
        let (base, puts, _) = mock_jobs(vec![
            car(json!({ "backlog_item": PACKET, "also_answers": [SECOND_PACKET] })),
            untriaged_packet(),
            second_untriaged_packet(),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&args_with_routes(), &ctx(close_marker()))
            .await
            .expect("runs");
        let steps: Vec<String> = puts
            .lock()
            .unwrap()
            .iter()
            .map(|(s, _)| s.clone())
            .collect();
        assert_eq!(steps, vec!["s-triage", BRANCH_STEP]);
    }

    /// The obligation itself: a merged car completes the branch its
    /// packet's triage opened, carrying evidence that names the car.
    #[tokio::test]
    async fn a_merged_car_completes_the_open_branch_with_its_evidence() {
        let (base, puts, _) = mock_jobs(vec![
            car(json!({ "backlog_item": PACKET, "train": TRAIN, "branch": "feat/feedback-obligation" })),
            packet("ready"),
            train(),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&args(), &ctx(close_marker())).await.expect("runs");

        let calls = puts.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "exactly one step completed: {calls:?}");
        let (step_id, body) = &calls[0];
        assert_eq!(step_id, BRANCH_STEP, "the `build` branch is the open one");
        assert_eq!(body["status"], "completed");

        let evidence = &body["metadata"]["arrived_from"];
        assert_eq!(evidence["car"], CAR, "evidence must name the car");
        assert_eq!(
            evidence["title"], "Close the feedback loop",
            "evidence must carry a title a reader can act on"
        );
        assert_eq!(evidence["train"], TRAIN);
        assert_eq!(
            evidence["branch"], "feat/feedback-obligation",
            "evidence must name the car's BRANCH from its metadata, not its subject — \
             three packets closed in one day naming the subject instead"
        );
        assert_eq!(
            evidence["generation"], "abc1234",
            "the generation the train carried is reachable: {evidence:#}"
        );
        // The step's own metadata survives the write because the write
        // does not carry it: the fields ride the step merge door, which
        // keeps `authority_role` — what keeps the step gated — on the row.
        assert!(
            body["metadata"].get("authority_role").is_none(),
            "the step's own keys are not re-sent: the merge door keeps them (e39a9d2a)"
        );
    }

    /// v2's `done_metadata` (0ab5fa3a): the completion carries the
    /// step kind's required vocabulary, with the car's facts
    /// substituted — a v11 `answer-question` design-review would 400
    /// an evidence-only completion.
    #[tokio::test]
    async fn done_metadata_fills_the_kinds_vocabulary_with_the_cars_facts() {
        let (base, puts, _) = mock_jobs(vec![
            car(json!({ "backlog_item": PACKET, "train": TRAIN, "branch": "feat/feedback-obligation" })),
            packet("ready"),
            train(),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&args_with_done_metadata(), &ctx(close_marker()))
            .await
            .expect("runs");

        let calls = puts.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        let (_, body) = &calls[0];
        assert_eq!(body["metadata"]["verdict"], "approved");
        assert_eq!(
            body["metadata"]["answer"],
            "shipped: feat/feedback-obligation — Close the feedback loop",
            "the answer names WHAT shipped, substituted from the car"
        );
        // The evidence write is unchanged beside it.
        assert_eq!(body["metadata"]["arrived_from"]["car"], CAR);
    }

    /// Absent keys only: a verdict a person already recorded is their
    /// decision, and the obligation must not restate it.
    #[tokio::test]
    async fn done_metadata_never_overwrites_what_a_person_wrote() {
        let mut p = packet("ready");
        // The open branch already carries an operator's own verdict.
        let steps = p["steps"].as_array_mut().unwrap();
        for s in steps.iter_mut() {
            if s["id"] == BRANCH_STEP {
                s["metadata"]["verdict"] = json!("declined");
            }
        }
        let (base, puts, _) = mock_jobs(vec![
            car(json!({ "backlog_item": PACKET, "train": TRAIN, "branch": "feat/x" })),
            p,
            train(),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&args_with_done_metadata(), &ctx(close_marker()))
            .await
            .expect("runs");

        let calls = puts.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        let (_, body) = &calls[0];
        assert!(
            body["metadata"].get("verdict").is_none(),
            "the person's verdict survives the obligation: it is neither overwritten nor re-sent"
        );
        assert_eq!(
            body["metadata"]["answer"], "shipped: feat/x — Close the feedback loop",
            "keys the person did NOT write still fill"
        );
    }

    /// A car with no linked feedback is a no-op — the legacy /
    /// free-text case (`backlog_text` prose, or nothing at all) ships
    /// exactly as it did before.
    #[tokio::test]
    async fn a_merged_car_with_no_linked_packet_is_a_no_op() {
        let (base, puts, _) = mock_jobs(vec![
            car(json!({ "backlog_text": "David asked for this in chat" })),
            packet("ready"),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&args(), &ctx(close_marker())).await.expect("runs");
        assert!(
            puts.lock().unwrap().is_empty(),
            "nothing to complete without a declared edge"
        );
    }

    /// A PARTIAL EDGE IS PROVENANCE, NOT AN OBLIGATION (e1325456).
    ///
    /// `boss gate --park-partial-item <id>` records `metadata.partial_item`
    /// on the car so a reader can see which item the change belongs to,
    /// for an item that is several separable pieces and must NOT close
    /// when one of them lands (cf0f5e2d was three pieces; piece (3) was
    /// waiting on an operator's explicit yes). The inertness is
    /// structural: this handler reads the ONE key its rule names, so a
    /// car carrying only the partial key completes nothing — and this
    /// test is what keeps that true if the lookup ever widens.
    #[tokio::test]
    async fn a_partial_item_is_provenance_and_closes_nothing() {
        let (base, puts, _) = mock_jobs(vec![
            car(json!({ "partial_item": PACKET, "train": TRAIN, "branch": "fix/x" })),
            packet("ready"),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&args_with_route(), &ctx(close_marker()))
            .await
            .expect("runs");
        assert!(
            puts.lock().unwrap().is_empty(),
            "a partial edge authorises no write on the item: {:?}",
            puts.lock().unwrap()
        );
    }

    /// An item-less car's recorded reason is likewise inert — it is prose
    /// for a reader, not a reference, and nothing follows it.
    #[tokio::test]
    async fn a_recorded_no_item_reason_closes_nothing() {
        let (base, puts, _) = mock_jobs(vec![
            car(json!({ "no_item_reason": "David asked for this in conversation" })),
            packet("ready"),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&args(), &ctx(close_marker())).await.expect("runs");
        assert!(puts.lock().unwrap().is_empty(), "nothing to complete");
    }

    /// A packet that already reached a terminal is untouched. Its
    /// filer got their answer from whatever closed it.
    #[tokio::test]
    async fn an_already_terminal_packet_is_untouched() {
        let mut closed = packet("ready");
        closed["status"] = json!("closed");
        let (base, puts, _) = mock_jobs(vec![car(json!({ "backlog_item": PACKET })), closed]).await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&args(), &ctx(close_marker())).await.expect("runs");
        assert!(puts.lock().unwrap().is_empty(), "a closed packet is done");
    }

    /// Redelivery is at-least-once and the close marker has three emit
    /// sites, so this WILL run twice. The second run finds the branch
    /// already completed and writes nothing — no second `step.done`
    /// marker, no second re-evaluation.
    #[tokio::test]
    async fn a_rerun_against_a_completed_branch_writes_nothing() {
        let (base, puts, _) = mock_jobs(vec![
            car(json!({ "backlog_item": PACKET })),
            packet("completed"),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&args(), &ctx(close_marker())).await.expect("runs");
        assert!(
            puts.lock().unwrap().is_empty(),
            "a completed branch is never re-completed"
        );
    }

    /// The evidence stamp is the second guard: a branch still showing
    /// open but already carrying THIS car's stamp (a redelivery that
    /// raced the projection) writes nothing either.
    #[tokio::test]
    async fn a_branch_already_stamped_by_this_car_writes_nothing() {
        let mut stamped = packet("ready");
        stamped["steps"][2]["metadata"]["arrived_from"] = json!({ "car": CAR });
        let (base, puts, _) =
            mock_jobs(vec![car(json!({ "backlog_item": PACKET })), stamped]).await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&args(), &ctx(close_marker())).await.expect("runs");
        assert!(puts.lock().unwrap().is_empty(), "already stamped by us");
    }

    /// Only the branch triage OPENED gets completed. A `pending`
    /// branch is one the disposition did not route to, and completing
    /// it would fabricate work that was never assigned.
    #[tokio::test]
    async fn a_pending_branch_is_never_completed() {
        let mut nothing_open = packet("pending");
        nothing_open["status"] = json!("open");
        let (base, puts, _) =
            mock_jobs(vec![car(json!({ "backlog_item": PACKET })), nothing_open]).await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&args(), &ctx(close_marker())).await.expect("runs");
        assert!(
            puts.lock().unwrap().is_empty(),
            "no branch is open; nothing was routed here"
        );
    }

    /// An unreachable train costs the generation, never the
    /// obligation. The packet still gets its answer.
    #[tokio::test]
    async fn an_unreachable_train_still_completes_the_branch() {
        // The train Job is simply absent from the mock's roster.
        let (base, puts, _) = mock_jobs(vec![
            car(json!({ "backlog_item": PACKET, "train": TRAIN })),
            packet("ready"),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&args(), &ctx(close_marker())).await.expect("runs");

        let calls = puts.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "the branch still completes");
        assert!(
            calls[0].1["metadata"]["arrived_from"]["generation"].is_null(),
            "an unreadable generation is null, never guessed"
        );
    }

    #[tokio::test]
    async fn a_rule_missing_its_link_arg_is_a_permanent_error() {
        let h = JobsCompleteLinkedStep::new("http://127.0.0.1:1", test_owner());
        let res = h
            .invoke(
                &[("steps".to_string(), Value::String("build".into()))],
                &ctx(close_marker()),
            )
            .await;
        assert!(matches!(res, Err(HandlerError::MissingArg(_))));
    }

    #[tokio::test]
    async fn a_rule_with_an_empty_steps_arg_is_a_permanent_error() {
        let h = JobsCompleteLinkedStep::new("http://127.0.0.1:1", test_owner());
        let res = h
            .invoke(
                &[
                    ("link".to_string(), Value::String("backlog_item".into())),
                    ("steps".to_string(), Value::String(" , ".into())),
                ],
                &ctx(close_marker()),
            )
            .await;
        assert!(matches!(res, Err(HandlerError::MissingArg(_))));
    }

    #[tokio::test]
    async fn a_close_marker_with_no_id_is_a_no_op() {
        let h = JobsCompleteLinkedStep::new("http://127.0.0.1:1", test_owner());
        // Unreachable base URL: a no-op is the only outcome that
        // cannot error here, which is what proves nothing was fetched.
        let res = h
            .invoke(&args(), &ctx(json!({ "closed_on": "2026-08-13" })))
            .await;
        assert!(
            res.is_ok(),
            "a malformed marker retries into nothing: {res:?}"
        );
    }

    const DESIGN: &str = "c6bd173e-3dc9-426f-8fff-866a3b2a6117";
    const REVIEW_STEP: &str = "55555555-5555-5555-5555-555555555555";

    /// A published design-doc that names the feedback it answers — the
    /// `answers` edge `boss design --answers` writes (backlog 5f0b2661).
    fn design(metadata: serde_json::Value) -> serde_json::Value {
        json!({
            "id": DESIGN,
            "kind": "design-doc",
            "title": "A car lands where its change goes live",
            "status": "closed",
            "subject": { "subject_kind": "custom", "id": "boss-platform" },
            "metadata": metadata,
            "steps": [],
        })
    }

    /// A user-feedback packet triage routed to `design`: its
    /// design-review is open, carrying the question the verb wrote and
    /// the empty verdict the Workflow defaults — the live shape of
    /// 61366e5a on 2026-09-15.
    fn feedback_routed_to_design(review_status: &str) -> serde_json::Value {
        json!({
            "id": PACKET,
            "kind": "user-feedback",
            "title": "Feedback on /it",
            "status": "open",
            "metadata": { "submitted_by": "emp-david" },
            "steps": [
                { "id": "s-triage", "spec_slug": "triage", "status": "completed",
                  "metadata": { "disposition": "design" } },
                { "id": REVIEW_STEP, "spec_slug": "design-review", "status": review_status,
                  "metadata": { "authority_role": "platform-admin", "verdict": "",
                                "question": "Decide design 'A car lands where its change goes live' (c6bd173e)" } },
                { "id": BRANCH_STEP, "spec_slug": "build", "status": "pending", "metadata": {} },
            ],
        })
    }

    /// The args `complete-feedback-design-review-on-design-doc-published`
    /// carries: the `answers` edge, the one branch a design decides, the
    /// verdict + answer the answer-question kind requires at done, and
    /// an evidence key that says what happened (a design was decided,
    /// nothing arrived).
    fn design_rule_args() -> Vec<(String, Value)> {
        vec![
            ("link".to_string(), Value::String("answers".into())),
            ("steps".to_string(), Value::String("design-review".into())),
            (
                "done_metadata".to_string(),
                Value::String(
                    r#"{"verdict": "approved", "answer": "design decided: {title} ({car}) — every question resolved and the doc published"}"#.into(),
                ),
            ),
            ("evidence_key".to_string(), Value::String("decided_by".into())),
        ]
    }

    fn design_close_marker() -> serde_json::Value {
        json!({
            "id": DESIGN,
            "kind": "design-doc",
            "outcome": "published",
            "closed_on": "2026-09-15",
            "title": "A car lands where its change goes live",
            "parent_step_id": null,
        })
    }

    /// Backlog 5f0b2661 — deciding the design decides the feedback. A
    /// feedback routed to design gave one person two decisions, the
    /// second an `answer-question` with no question (David's bug
    /// 4f6019d7). With the design carrying an `answers` edge, its
    /// `published` close completes the feedback's open design-review
    /// through THIS handler — the same shape the merge obligation
    /// uses, with a different link, one step, and the design's facts
    /// in the answer. No new handler code: the rule row is the whole
    /// change, and this test is its witness.
    #[tokio::test]
    async fn a_published_design_completes_the_design_review_of_the_feedback_it_answers() {
        let (base, puts, patches) = mock_jobs(vec![
            design(json!({ "answers": PACKET, "title": "A car lands where its change goes live" })),
            feedback_routed_to_design("ready"),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        let mut ctx = ctx(design_close_marker());
        ctx.rule_name = "complete-feedback-design-review-on-design-doc-published".into();
        h.invoke(&design_rule_args(), &ctx).await.expect("runs");

        let calls = puts.lock().unwrap().clone();
        assert_eq!(
            calls.len(),
            1,
            "exactly the design-review completes: {calls:?}"
        );
        let (step_id, body) = &calls[0];
        assert_eq!(step_id, REVIEW_STEP);
        assert_eq!(body["status"], "completed");
        assert_eq!(
            body["metadata"]["verdict"], "approved",
            "a published design has every question resolved — the Workflow's `covers` \
             contract — so the feedback's verdict is approved and its build opens"
        );
        let answer = body["metadata"]["answer"].as_str().unwrap_or_default();
        assert!(
            answer.contains("A car lands where its change goes live") && answer.contains(DESIGN),
            "the answer names the design by title and id: {answer}"
        );
        assert_eq!(
            body["metadata"]["decided_by"]["car"], DESIGN,
            "the evidence names the design under the rule's own key"
        );
        assert_eq!(body["metadata"]["decided_by"]["outcome"], "published");
        assert!(
            body["metadata"]["decided_by"]["branch"].is_null(),
            "a design has no branch; the evidence says null rather than inventing one"
        );
        // The step's own keys survive because the write does not carry
        // them: the merge door keeps what it is not sent (e39a9d2a).
        assert!(
            body["metadata"].get("authority_role").is_none()
                && body["metadata"].get("question").is_none(),
            "the question the verb wrote stays on the step, not re-sent: {body}"
        );
        assert!(
            patches.lock().unwrap().is_empty(),
            "nothing to apologise for"
        );
    }

    /// A user-feedback packet in the shape f90ca046 gives the design
    /// route (2026-09-18): triage routed to `design`, the executor's
    /// `draft-design` task done carrying the id of the design it
    /// filed, and `design-review` — `ready_when =
    /// steps.draft-design.done` — open with the verb's question.
    fn feedback_drafted_for_design(draft_status: &str, review_status: &str) -> serde_json::Value {
        let draft_metadata = if draft_status == "completed" {
            json!({ "authority_role": "platform-admin", "design_id": DESIGN })
        } else {
            json!({ "authority_role": "platform-admin" })
        };
        json!({
            "id": PACKET,
            "kind": "user-feedback",
            "title": "Feedback on /it/estate",
            "status": "open",
            "metadata": { "submitted_by": "emp-david" },
            "steps": [
                { "id": "s-triage", "spec_slug": "triage", "status": "completed",
                  "metadata": { "disposition": "design" } },
                { "id": "s-draft", "spec_slug": "draft-design", "status": draft_status,
                  "metadata": draft_metadata },
                { "id": REVIEW_STEP, "spec_slug": "design-review", "status": review_status,
                  "metadata": { "authority_role": "platform-admin", "verdict": "",
                                "question": "Decide design 'A car lands where its change goes live' (c6bd173e)" } },
                { "id": BRANCH_STEP, "spec_slug": "build", "status": "pending", "metadata": {} },
            ],
        })
    }

    /// Backlog f90ca046: the design route now opens the executor's
    /// draft first and the founder's review waits on it. The rule is
    /// unchanged — it names `design-review` and follows `answers` —
    /// so a published design must still close the review it was
    /// filed for, now that the review opens one step later. Measured
    /// 2026-09-18 on 54f0ab33: the design (5fc71f03) was filed by hand
    /// against a review that had been ready, empty, for the founder
    /// since triage.
    #[tokio::test]
    async fn a_published_design_still_closes_the_review_that_waited_on_its_draft() {
        let (base, puts, patches) = mock_jobs(vec![
            design(json!({ "answers": PACKET, "title": "A car lands where its change goes live" })),
            feedback_drafted_for_design("completed", "ready"),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        let mut ctx = ctx(design_close_marker());
        ctx.rule_name = "complete-feedback-design-review-on-design-doc-published".into();
        h.invoke(&design_rule_args(), &ctx).await.expect("runs");

        let calls = puts.lock().unwrap().clone();
        assert_eq!(
            calls.len(),
            1,
            "exactly the design-review completes — never the draft: {calls:?}"
        );
        let (step_id, body) = &calls[0];
        assert_eq!(step_id, REVIEW_STEP);
        assert_eq!(body["status"], "completed");
        assert_eq!(body["metadata"]["verdict"], "approved");
        assert_eq!(body["metadata"]["decided_by"]["car"], DESIGN);
        assert!(patches.lock().unwrap().is_empty(), "nothing to note");
    }

    /// The other half of the same shape: a design that publishes while
    /// the draft is still open — the executor filed it without
    /// `--answers`, say, and completed nothing — finds the review
    /// PENDING and writes nothing. A pending review is one the route
    /// has not opened, and completing it would fabricate the draft's
    /// record; the handler notes the noop on both ends instead, and
    /// the draft stays with the executor.
    #[tokio::test]
    async fn a_design_published_before_its_draft_is_done_completes_nothing() {
        let (base, puts, patches) = mock_jobs(vec![
            design(json!({ "answers": PACKET })),
            feedback_drafted_for_design("ready", "pending"),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        let mut ctx = ctx(design_close_marker());
        ctx.rule_name = "complete-feedback-design-review-on-design-doc-published".into();
        h.invoke(&design_rule_args(), &ctx).await.expect("runs");
        assert!(
            puts.lock().unwrap().is_empty(),
            "a pending review is never completed, and the draft is not the rule's to touch"
        );
        assert!(
            !patches.lock().unwrap().is_empty(),
            "the noop is noted rather than silent — the draft is still open"
        );
    }

    /// The person decided the feedback step first (the order the bug
    /// report describes). The design's close then finds it completed
    /// and writes nothing — their verdict stands, and no noop note is
    /// filed, because the work was done.
    #[tokio::test]
    async fn a_design_review_a_person_already_decided_is_left_alone() {
        let (base, puts, patches) = mock_jobs(vec![
            design(json!({ "answers": PACKET })),
            feedback_routed_to_design("completed"),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&design_rule_args(), &ctx(design_close_marker()))
            .await
            .expect("runs");
        assert!(
            puts.lock().unwrap().is_empty(),
            "a person's decision stands"
        );
        assert!(
            patches.lock().unwrap().is_empty(),
            "the work was done — nothing to say on either end"
        );
    }

    /// A `step.done.review-design` marker in the shape `http/steps.rs`
    /// emits: the design is still OPEN (its fold is the agent's next
    /// step), and the packet's own id rides as `job_id`, not `id`.
    fn design_review_done_marker() -> serde_json::Value {
        json!({
            "job_id": DESIGN,
            "step_id": "s-review",
            "kind": "review-design",
            "workflow_kind": "design-doc",
            "spec_slug": "review",
            "subject_kind": "custom",
            "subject_id": "boss-platform",
            "completed_on": "2026-09-18",
            "metadata": { "resolutions": [{ "anchor": "q1", "decision": "yes" }] },
            "notify_on_done": false,
        })
    }

    /// Backlog 8f83cade — the decision is the review's completion, not
    /// the fold's. Measured 2026-09-18 23:10Z: David answered both open
    /// designs (11e60367, 55417146) and saw two 'Decide the design'
    /// steps (b4afd7b9, 92921c2f) still in his queue with nothing to
    /// do, because the completion fired on `published`, and between
    /// the review and `published` sits `fold` — the agent's write-up,
    /// minutes to hours later. Fired from `step.done.review-design`
    /// instead: the design is still open, the marker carries `job_id`
    /// rather than `id`, and the linked Decide step completes with the
    /// verdict all the same. The fold stays the design packet's own
    /// obligation.
    #[tokio::test]
    async fn a_decided_review_completes_the_linked_decide_step_while_the_design_is_still_open() {
        let mut open_design =
            design(json!({ "answers": PACKET, "title": "A car lands where its change goes live" }));
        open_design["status"] = json!("open");
        let (base, puts, patches) =
            mock_jobs(vec![open_design, feedback_routed_to_design("ready")]).await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        let mut ctx = ctx(design_review_done_marker());
        ctx.rule_name = "complete-feedback-design-review-on-design-review-decided".into();
        ctx.triggering_topic = "step.done.review-design".into();
        h.invoke(&design_rule_args(), &ctx).await.expect("runs");

        let calls = puts.lock().unwrap().clone();
        assert_eq!(
            calls.len(),
            1,
            "the design-review completes at the review, not at the fold: {calls:?}"
        );
        let (step_id, body) = &calls[0];
        assert_eq!(step_id, REVIEW_STEP);
        assert_eq!(body["status"], "completed");
        assert_eq!(
            body["metadata"]["verdict"], "approved",
            "a completed review has every question resolved — `resolutions` covers `questions` \
             at done — so the verdict is approved without waiting for the fold"
        );
        assert_eq!(
            body["metadata"]["decided_by"]["car"], DESIGN,
            "the evidence names the design read off the marker's job_id"
        );
        assert!(
            body["metadata"]["decided_by"]["outcome"].is_null(),
            "the design has not closed; the evidence says null rather than inventing an outcome"
        );
        assert!(
            patches.lock().unwrap().is_empty(),
            "nothing to apologise for"
        );
    }

    /// The `main@<sha>` shape is the conductor's; `boss-cli`'s arrival
    /// report reads the same written format. Two readers of one fact
    /// that cannot be collapsed today, so the parse is pinned
    /// (CLAUDE.md §9a).
    #[test]
    fn the_generation_parse_matches_the_conductors_written_shape() {
        assert_eq!(
            deployed_generation("main@abc1234; playground"),
            Some("abc1234")
        );
        assert_eq!(deployed_generation("main@abc1234"), Some("abc1234"));
        assert_eq!(
            deployed_generation("main@abc1234 playground"),
            Some("abc1234")
        );
        assert_eq!(deployed_generation("deployed by hand"), None);
        assert_eq!(deployed_generation("main@"), None);
    }
    // -----------------------------------------------------------------
    // v7 (backlog dd6d44b7) — `link_from = "step"`: the edge on the
    // COMPLETING STEP rather than on the closing packet's job metadata.
    // -----------------------------------------------------------------

    const RUN: &str = "55555555-5555-5555-5555-555555555555";
    const MEASURE_STEP: &str = "66666666-6666-6666-6666-666666666666";

    /// The `step.done.<kind>` marker jobs-api emits, in the shape
    /// `crates/core/boss-jobs/src/http/steps.rs` builds it: the whole
    /// step metadata under `metadata`, the packet under `job_id`.
    fn step_done_marker(metadata: serde_json::Value) -> serde_json::Value {
        json!({
            "job_id": PACKET,
            "step_id": MEASURE_STEP,
            "kind": "task",
            "subject_kind": "custom",
            "subject_id": "bosspipeline",
            "workflow_kind": "page-audit",
            "completed_on": "2026-09-19",
            "metadata": metadata,
            "notify_on_done": false,
            "spec_slug": "measure",
        })
    }

    /// The packet an analyst run executed a step on: open, its
    /// `measure` step completed and carrying the run `boss dispatch`
    /// claimed it for.
    fn executing_packet(step_metadata: serde_json::Value) -> serde_json::Value {
        json!({
            "id": PACKET,
            "kind": "page-audit",
            "title": "Page audit — /ux/support",
            "status": "open",
            "subject": { "subject_kind": "custom", "id": "bosspipeline" },
            "metadata": {},
            "steps": [
                { "id": MEASURE_STEP, "spec_slug": "measure", "status": "completed",
                  "metadata": step_metadata },
                { "id": "s-file", "spec_slug": "file", "status": "ready", "metadata": {} },
            ],
        })
    }

    /// The run packet the edge names, at `building`.
    fn run(building_status: &str) -> serde_json::Value {
        json!({
            "id": RUN,
            "kind": "agent-run",
            "title": "Agent run — measure on page-audit",
            "status": "open",
            "subject": { "subject_kind": "custom", "id": "bosspipeline" },
            "metadata": { "packet": PACKET, "step": "measure" },
            "steps": [
                { "id": "r-claimed", "spec_slug": "claimed", "status": "completed",
                  "metadata": {} },
                { "id": "r-briefed", "spec_slug": "briefed", "status": "completed",
                  "metadata": {} },
                { "id": "r-building", "spec_slug": "building", "status": building_status,
                  "metadata": { "authority_role": "platform-admin" } },
                { "id": "r-reported", "spec_slug": "reported", "status": "pending",
                  "metadata": {} },
            ],
        })
    }

    /// The rule row `agent-run-delivers-when-its-step-is-done` carries.
    fn delivery_args() -> Vec<(String, Value)> {
        let source = std::fs::read_to_string(
            boss_testing::repo_root()
                .join("infra/dispatcher/rules/agent-run-delivers-when-its-step-is-done.toml"),
        )
        .unwrap();
        let row: toml::Value = toml::from_str(&source).unwrap();
        row["rule"][0]["do"][0]["args"]
            .as_table()
            .unwrap()
            .iter()
            .map(|(key, value)| {
                let expression =
                    boss_dispatcher::rules::expr::parse(value.as_str().unwrap()).unwrap();
                let value = boss_dispatcher::rules::expr::eval(
                    &expression,
                    &boss_dispatcher::rules::expr::Context {
                        payload: &serde_json::Value::Null,
                        helpers: &boss_dispatcher::rules::expr::NoHelpers,
                    },
                )
                .unwrap();
                (key.clone(), value)
            })
            .collect()
    }

    #[tokio::test]
    async fn an_external_step_completion_cannot_deliver_a_verdictless_reviewer() {
        let mut reviewer = run("active");
        reviewer["metadata"]["profile"] = json!("reviewer");
        reviewer["metadata"]["step"] = json!("review");
        let (base, puts, patches) =
            mock_jobs(vec![executing_packet(json!({"agent_run":RUN})), reviewer]).await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        let args = delivery_args();
        h.invoke(&args, &step_ctx(step_done_marker(json!({"agent_run":RUN}))))
            .await
            .expect("an unpaid obligation remains open");
        assert!(puts.lock().unwrap().is_empty(), "no invented delivery");
        let notes = patches.lock().unwrap();
        assert_eq!(notes.len(), 1, "an unpaid verdict must leave a diagnostic");
        assert!(
            notes[0].1["obligation_noop"]["why"]
                .as_str()
                .unwrap()
                .contains("target_when")
        );
    }

    #[tokio::test]
    async fn the_delivery_rule_keeps_real_verdicts_and_ordinary_builders() {
        let valid = json!({"verdict":"release","car":PACKET,
            "reviewed_sha":"a".repeat(40),"at":"2026-10-24T17:00:00Z"});
        let mut changes = valid.clone();
        changes["verdict"] = json!("changes");
        let mut mismatches = Vec::new();
        for (profile, step, review, delivered) in [
            ("builder", "build", serde_json::Value::Null, true),
            ("analyst", "measure", serde_json::Value::Null, true),
            ("tenant-reviewer", "review", serde_json::Value::Null, true),
            ("analyst", "review", serde_json::Value::Null, true),
            ("reviewer", "landed-review", serde_json::Value::Null, true),
            ("reviewer", "review", valid.clone(), true),
            ("reviewer", "review", changes, true),
            ("reviewer", "review", json!({"verdict":"looks fine"}), false),
            ("reviewer", "review", json!({"verdict":"release"}), false),
            (
                "reviewer",
                "review",
                json!({"verdict":"release","car":"another","reviewed_sha":"a".repeat(40),"at":"now"}),
                false,
            ),
        ] {
            let mut target = run("active");
            target["metadata"]["profile"] = json!(profile);
            target["metadata"]["step"] = json!(step);
            target["metadata"]["review"] = review;
            let (base, puts, _) =
                mock_jobs(vec![executing_packet(json!({"agent_run":RUN})), target]).await;
            let handler = JobsCompleteLinkedStep::with_client(
                crate::handlers::common::api_client(),
                base,
                test_owner(),
            );
            handler
                .invoke(
                    &delivery_args(),
                    &step_ctx(step_done_marker(json!({"agent_run":RUN}))),
                )
                .await
                .expect("valid rule data");
            let actual = puts.lock().unwrap().len();
            if actual != usize::from(delivered) {
                mismatches.push((profile, step, actual, delivered));
            }
        }
        assert!(mismatches.is_empty(), "delivery mismatches: {mismatches:?}");
    }

    /// The rule as authored, given a step that ended with `result`: what the
    /// run's `building` was completed with.
    async fn building_after(result: serde_json::Value) -> serde_json::Value {
        let ended = json!({"agent_run": RUN, "result": result});
        let (base, puts, _) = mock_jobs(vec![executing_packet(ended.clone()), run("active")]).await;
        let handler = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        handler
            .invoke(&delivery_args(), &step_ctx(step_done_marker(ended)))
            .await
            .expect("valid rule data");
        let puts = puts.lock().unwrap().clone();
        assert_eq!(puts.len(), 1, "{puts:?}");
        assert_eq!(puts[0].0, "r-building");
        puts[0].1["metadata"].clone()
    }

    /// A step the machine completed because its work was overtaken delivered
    /// nothing (backlog 04b65791): the run that held it ends refused, with
    /// what overtook it, and never as delivered.
    #[tokio::test]
    async fn an_overtaken_step_never_delivers_its_run() {
        let building = building_after(json!("overtaken")).await;
        assert_eq!(building["result"], "refused", "{building}");
        assert_eq!(building["overtaken"]["car"], PACKET, "{building}");
        assert!(building.get("delivered").is_none(), "{building}");
        for result in [json!("rerailed"), json!(""), json!(null), json!(7)] {
            let building = building_after(result.clone()).await;
            assert_eq!(building["result"], "delivered", "{result}: {building}");
            assert!(building.get("delivered").is_some(), "{result}: {building}");
            assert!(building.get("overtaken").is_none(), "{result}: {building}");
        }
    }

    /// Read as absent, a by_result that does not parse would record the
    /// delivery it exists to stop.
    #[tokio::test]
    async fn a_by_result_that_does_not_read_completes_nothing() {
        for wrong in [
            Value::Int(1),
            Value::String("".into()),
            Value::String("[]".into()),
            Value::String(r#"{"overtaken": "refused"}"#.into()),
        ] {
            let (base, puts, patches) = mock_jobs(vec![
                executing_packet(json!({"agent_run":RUN})),
                run("active"),
            ])
            .await;
            let handler = JobsCompleteLinkedStep::with_client(
                crate::handlers::common::api_client(),
                base,
                test_owner(),
            );
            let mut args = delivery_args();
            args.retain(|(key, _)| key != "by_result");
            args.push(("by_result".into(), wrong));
            let error = handler
                .invoke(&args, &step_ctx(step_done_marker(json!({"agent_run":RUN}))))
                .await
                .expect_err("refused as authoring");
            assert!(error.is_permanent(), "{error}");
            assert!(puts.lock().unwrap().is_empty());
            assert!(patches.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn malformed_target_predicates_never_complete_the_linked_step() {
        for predicate in [
            Value::Int(1),
            Value::String("".into()),
            Value::String("metadata.".into()),
            Value::String("1".into()),
        ] {
            let (base, puts, patches) = mock_jobs(vec![
                executing_packet(json!({"agent_run":RUN})),
                run("active"),
            ])
            .await;
            let handler = JobsCompleteLinkedStep::with_client(
                crate::handlers::common::api_client(),
                base,
                test_owner(),
            );
            let mut args = delivery_args();
            args.retain(|(key, _)| key != "target_when");
            args.push(("target_when".into(), predicate));
            assert!(
                handler
                    .invoke(&args, &step_ctx(step_done_marker(json!({"agent_run":RUN}))))
                    .await
                    .is_err()
            );
            assert!(puts.lock().unwrap().is_empty());
            assert!(patches.lock().unwrap().is_empty());
        }
    }

    fn step_ctx(payload: serde_json::Value) -> InvocationContext {
        InvocationContext {
            event_timestamp: None,
            rule_name: "agent-run-delivers-when-its-step-is-done".into(),
            triggering_event_id: "evt-step-done-1".into(),
            triggering_topic: "step.done.task".into(),
            event_payload: payload,
        }
    }

    /// THE REACHER. An analyst run's step completes on the packet it
    /// was dispatched to; the edge `boss dispatch` wrote at the claim
    /// is on that STEP (one packet hosts a run per step, so a single
    /// job-level key could not name which), and the run's `building`
    /// lands with `result = delivered`.
    #[tokio::test]
    async fn a_step_sourced_edge_delivers_the_run_that_executed_it() {
        let (base, puts, patches) = mock_jobs(vec![
            executing_packet(json!({ "agent_run": RUN })),
            run("ready"),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(
            &delivery_args(),
            &step_ctx(step_done_marker(json!({ "agent_run": RUN }))),
        )
        .await
        .expect("runs");

        let puts = puts.lock().unwrap().clone();
        assert_eq!(puts.len(), 1, "one step completed: {puts:?}");
        let (step_id, body) = &puts[0];
        assert_eq!(
            step_id, "r-building",
            "the RUN's building step, not the packet's"
        );
        assert_eq!(body["status"], "completed");
        assert_eq!(
            body["metadata"]["result"], "delivered",
            "the analyst ending the vocabulary admits (a9c6ed5b)"
        );
        assert!(
            body["metadata"].get("authority_role").is_none(),
            "the step's own metadata is merged, never replaced — nor re-sent"
        );
        assert_eq!(
            body["metadata"]["delivered"]["step"], MEASURE_STEP,
            "the evidence names WHICH step delivered — one packet hosts a run per step"
        );
        assert_eq!(body["metadata"]["delivered"]["car"], PACKET);
        assert!(
            patches.lock().unwrap().is_empty(),
            "nothing to note: the obligation acted"
        );
    }

    /// THE CASE THAT FILED 26da8a5c. A tenant-reviewer run's `review`
    /// completes on the ops-request it reviews, while that request's
    /// `execute` still waits on approval. The verb has not run, so there
    /// is no failure to read: the run is delivered like any analyst's.
    /// Before the fix the empty execute read INDETERMINATE, the rule took
    /// its failure arm, troubled `building` instead of completing it and
    /// filed an urgent "merge-tenant-main FAILED (exit unrecorded)" — 17
    /// minutes before the verb ran and landed (ops-request 9d9034b4, run
    /// e3a608c3).
    #[tokio::test]
    async fn a_reviewer_on_an_ops_request_is_delivered_before_its_verb_runs() {
        let request = json!({
            "id": PACKET,
            "kind": "ops-request",
            "title": "merge-tenant-main prod",
            "status": "open",
            "subject": { "subject_kind": "custom", "id": "bosspipeline" },
            "metadata": { "verb": "merge-tenant-main" },
            "steps": [
                { "id": MEASURE_STEP, "spec_slug": "review", "status": "completed",
                  "metadata": { "agent_run": RUN } },
                { "id": "s-approve", "spec_slug": "approve", "status": "ready", "metadata": {} },
                { "id": "s-execute", "spec_slug": "execute", "status": "pending", "metadata": {} },
            ],
        });
        let mut reviewer = run("active");
        reviewer["metadata"]["profile"] = json!("tenant-reviewer");
        reviewer["metadata"]["step"] = json!("review");
        let (base, puts, patches) = mock_jobs(vec![request, reviewer]).await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        let mut marker = step_done_marker(json!({ "agent_run": RUN }));
        marker["workflow_kind"] = json!("ops-request");
        marker["spec_slug"] = json!("review");
        h.invoke(&delivery_args(), &step_ctx(marker))
            .await
            .expect("a review completed before its verb ran is a delivery");

        let puts = puts.lock().unwrap().clone();
        assert_eq!(puts.len(), 1, "the run's building completed: {puts:?}");
        let (step_id, body) = &puts[0];
        assert_eq!(step_id, "r-building");
        assert_eq!(body["status"], "completed");
        assert_eq!(body["metadata"]["result"], "delivered");
        assert!(
            body["metadata"].get("failed").is_none(),
            "an unrun verb is not a failed one: {body}"
        );
        assert!(
            patches.lock().unwrap().is_empty(),
            "nothing to note: the obligation acted"
        );
    }

    /// A step nobody dispatched a run for carries no key, and the
    /// obligation costs NOTHING — the rule is on `step.done.*`, which
    /// fires for every completed step in the system, so a packet fetch
    /// per step done would be a cost with no obligation behind it. The
    /// mock serves no Jobs at all: any read would 404 and fail here.
    #[tokio::test]
    async fn a_step_with_no_run_reads_nothing() {
        let (base, puts, patches) = mock_jobs(vec![]).await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        for metadata in [
            json!({}),
            json!({ "agent_run": "" }),
            json!({ "agent_run": "  " }),
        ] {
            h.invoke(&delivery_args(), &step_ctx(step_done_marker(metadata)))
                .await
                .expect("a step with no declared edge is not this rule's business");
        }
        assert!(puts.lock().unwrap().is_empty());
        assert!(patches.lock().unwrap().is_empty());
    }

    /// ORDERING. A run whose `building` some other writer already
    /// completed — the gate-green rule, the car-merged rule, the
    /// silence clock, a hand — is guard 2's first return, silently.
    /// This is what makes a fourth writer safe to add.
    #[tokio::test]
    async fn a_run_already_landed_is_a_silent_noop() {
        let (base, puts, patches) = mock_jobs(vec![
            executing_packet(json!({ "agent_run": RUN })),
            run("completed"),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(
            &delivery_args(),
            &step_ctx(step_done_marker(json!({ "agent_run": RUN }))),
        )
        .await
        .expect("runs");
        assert!(
            puts.lock().unwrap().is_empty(),
            "a completed building is never re-completed"
        );
        assert!(
            patches.lock().unwrap().is_empty(),
            "and a redelivery says nothing — a warning per redelivery is one nobody reads"
        );
    }

    /// An 8-character prefix on the step is skipped the way one on a
    /// car is: a 400 no redelivery fixes, and dropping the event would
    /// take every other handler's effect on it too.
    #[tokio::test]
    async fn an_unusable_step_edge_is_skipped() {
        let (base, puts, _patches) = mock_jobs(vec![]).await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(
            &delivery_args(),
            &step_ctx(step_done_marker(json!({ "agent_run": "55555555" }))),
        )
        .await
        .expect("skipped, not retried");
        assert!(puts.lock().unwrap().is_empty());
    }

    /// Rule authoring, identical on every redelivery: a `link_from`
    /// this handler does not know is a `Permanent` refusal naming the
    /// two it does, never a silent fall back to the job metadata.
    #[test]
    fn an_unknown_link_source_is_refused() {
        let mut a = delivery_args();
        for (k, v) in a.iter_mut() {
            if k == "link_from" {
                *v = Value::String("packet".into());
            }
        }
        let err = LinkFrom::from_args(&a).expect_err("refused");
        assert!(matches!(err, HandlerError::Permanent(_)), "{err:?}");
        let why = format!("{err:?}");
        assert!(why.contains("step") && why.contains("job"), "{why}");
    }

    const GATE: &str = "77777777-7777-7777-7777-777777777777";

    /// A gate-run closed green, carrying what `boss gate` stamps at
    /// launch: the run's edge, the branch, and — when it has one —
    /// the worktree it was launched from.
    fn green_gate(metadata: serde_json::Value) -> serde_json::Value {
        json!({
            "id": GATE,
            "kind": "gate-run",
            "title": "gate: fix/x",
            "status": "closed",
            "subject": { "subject_kind": "custom", "id": "bosspipeline" },
            "metadata": metadata,
            "steps": [],
        })
    }

    fn landing_args() -> Vec<(String, Value)> {
        vec![
            ("link".to_string(), Value::String("agent_run".into())),
            ("steps".to_string(), Value::String("building".into())),
            ("evidence_key".to_string(), Value::String("gate_run".into())),
            (
                "done_metadata".to_string(),
                Value::String(r#"{"result": "gated"}"#.into()),
            ),
        ]
    }

    #[tokio::test]
    async fn post_launch_raw_drift_cannot_land_a_different_agent_run() {
        let source =
            json!({"agent_run":RUN,"branch":"fix/original","worktree":"/scratch/original"});
        let envelope = json!({"contract_version":1,"source":source});
        let wrong = "88888888-8888-4888-8888-888888888888";
        let mut incorrect = run("ready");
        incorrect["id"] = json!(wrong);
        incorrect["steps"][2]["id"] = json!("wrong-building");
        let gate = green_gate(
            json!({"agent_run":wrong,"branch":"fix/changed","worktree":"/scratch/changed",
            "gate_launch_observation":{"uid":"native-before-drift"},"gate_submission":envelope,
            "_immutable_metadata":{"gate_submission":envelope}}),
        );
        let (base, puts, _patches) = mock_jobs(vec![gate, run("ready"), incorrect]).await;
        let handler = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        let mut args = landing_args();
        args.push((
            "metadata_envelope".into(),
            Value::String("gate_submission".into()),
        ));
        args.push(("metadata_pointer".into(), Value::String("/source".into())));
        args.push(("metadata_version".into(), Value::String("1".into())));
        handler.invoke(&args,&ctx(json!({"id":GATE,"kind":"gate-run","outcome":"completed","closed_on":"2026-10-16","parent_step_id":null}))).await.unwrap();
        let writes = puts.lock().unwrap();
        eprintln!(
            "actual post-launch linked-step writes {}",
            serde_json::to_string(&*writes).unwrap()
        );
        assert_eq!(writes.len(), 1);
        assert_eq!(
            writes[0].0, "r-building",
            "only the original source run may land"
        );
        assert_eq!(
            writes[0].1["metadata"]["gate_run"]["branch"],
            source["branch"]
        );
        assert_eq!(
            writes[0].1["metadata"]["gate_run"]["worktree"],
            source["worktree"]
        );
    }

    #[tokio::test]
    async fn a_declared_index_mismatch_refuses_before_landing_any_run() {
        let source =
            json!({"agent_run":RUN,"branch":"fix/original","worktree":"/scratch/original"});
        let envelope = json!({"contract_version":1,"source":source});
        let wrong = "88888888-8888-4888-8888-888888888888";
        let mut incorrect = run("ready");
        incorrect["id"] = json!(wrong);
        incorrect["steps"][2]["id"] = json!("wrong-building");
        let gate = green_gate(
            json!({"agent_run":wrong,"branch":"fix/original","worktree":"/scratch/original",
            "gate_submission":envelope,"_immutable_metadata":{"gate_submission":envelope}}),
        );
        let (base, puts, _) = mock_jobs(vec![gate, run("ready"), incorrect]).await;
        let handler = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        let mut args = landing_args();
        for (key, value) in [
            ("metadata_envelope", "gate_submission"),
            ("metadata_pointer", "/source"),
            ("metadata_version", "1"),
            ("metadata_equal", "branch,sha,agent_run,worktree"),
        ] {
            args.push((key.into(), Value::String(value.into())));
        }
        let result=handler.invoke(&args,&ctx(json!({"id":GATE,"kind":"gate-run","outcome":"completed","closed_on":"2026-10-16","parent_step_id":null}))).await;
        assert!(matches!(result, Err(HandlerError::Permanent(_))));
        assert!(puts.lock().unwrap().is_empty());
    }

    /// A RUN HANDED TO THE GATE STILL RECEIVES ITS VERDICT (backlog
    /// a99dd722). The hand-off releases the run's slot against the cap and
    /// leaves the run open at `building`; the green lands it exactly as
    /// before, through the edge on the GATE-RUN, with the run's own
    /// `handed_to_gate` record beside it and untouched by the landing.
    #[tokio::test]
    async fn a_run_handed_to_the_gate_still_lands_on_its_green() {
        let mut handed = run("active");
        handed["metadata"][boss_jobs::gate_handoff::KEY] = json!({
            "schema": 1, "run": RUN, "gate_run": GATE,
            "command": "99999999-9999-4999-8999-999999999999",
            "accepted_at": "2026-11-06T17:00:00Z", "accepted_by": "agent-claude-b",
            "branch": "fix/x", "sha": "abc123" });
        let (base, puts, patches) = mock_jobs(vec![
            green_gate(json!({ "agent_run": RUN, "branch": "fix/x" })),
            handed,
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        let marker = json!({ "id": GATE, "kind": "gate-run", "outcome": "completed",
                             "closed_on": "2026-11-06", "parent_step_id": null });
        h.invoke(&landing_args(), &ctx(marker)).await.expect("runs");
        let puts = puts.lock().unwrap().clone();
        assert_eq!(puts.len(), 1, "{puts:?}");
        assert_eq!(puts[0].0, "r-building");
        assert_eq!(puts[0].1["metadata"]["result"], "gated");
        assert!(
            patches
                .lock()
                .unwrap()
                .iter()
                .all(|(_, body)| body.get(boss_jobs::gate_handoff::KEY).is_none()),
            "the landing writes nothing over the hand-off"
        );
    }

    /// THE BUILDER'S WORKTREE RIDES THE GREEN (backlog a3355e14). The
    /// run packet used to record the DISPATCHER's cwd as its worktree;
    /// the only party that knows the builder's is the gate it
    /// launched, which stamps it. The landing carries that stamp onto
    /// the run's `building` evidence, so the run finally says where it
    /// was built — and a gate that stamped none says nothing, not an
    /// invented path.
    #[tokio::test]
    async fn the_green_carries_the_gates_worktree_stamp_onto_the_run() {
        let wt = "/work/boss/.claude/worktrees/agent-a9";
        let (base, puts, _patches) = mock_jobs(vec![
            green_gate(json!({ "agent_run": RUN, "branch": "fix/x", "worktree": wt })),
            run("ready"),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        let marker = json!({ "id": GATE, "kind": "gate-run", "outcome": "completed",
                             "closed_on": "2026-09-24", "parent_step_id": null });
        h.invoke(&landing_args(), &ctx(marker.clone()))
            .await
            .expect("runs");
        let puts = puts.lock().unwrap().clone();
        assert_eq!(puts.len(), 1, "{puts:?}");
        let (step_id, body) = &puts[0];
        assert_eq!(step_id, "r-building");
        assert_eq!(body["metadata"]["result"], "gated");
        assert_eq!(body["metadata"]["gate_run"]["branch"], "fix/x");
        assert_eq!(body["metadata"]["gate_run"]["worktree"], wt);

        let (base, puts, _patches) = mock_jobs(vec![
            green_gate(json!({ "agent_run": RUN, "branch": "fix/x" })),
            run("ready"),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&landing_args(), &ctx(marker)).await.expect("runs");
        let puts = puts.lock().unwrap().clone();
        let gate_run = &puts[0].1["metadata"]["gate_run"];
        assert!(
            gate_run.get("worktree").is_none(),
            "no stamp, no key: {gate_run}"
        );
    }

    /// THE VERDICT FREES THE SLOT (backlog 7b5195ea). Since agent-run v11
    /// a run's `building` holds a robots-pool claim, and the PUT refuses
    /// to take a claimed step out of Active unless the body names the
    /// claim. On 2026-11-08 the green's landing and the analyst's
    /// delivery sent a bare status, so finished runs held robots:opus
    /// 4/4 until their leases ran out. Both landings now name the claim
    /// the step held as they read it; a step holding none sends none.
    #[tokio::test]
    async fn a_landing_names_the_claim_the_runs_building_holds() {
        use boss_jobs::flow_resources::{EXIT_CLAIM_KEY, TOKEN_KEY};
        const CLAIM: &str = "5b0f3c1e-8f2a-4f0e-9a51-3d2c1b0a9f8e";
        let claimed = || {
            let mut r = run("active");
            r["steps"][2]["metadata"][TOKEN_KEY] = json!({ "id": CLAIM });
            r
        };
        let green = json!({ "id": GATE, "kind": "gate-run", "outcome": "completed",
                            "closed_on": "2026-11-08", "parent_step_id": null });
        let landed = |gate_or_packet: serde_json::Value, run: serde_json::Value| async move {
            let (base, puts, _) = mock_jobs(vec![gate_or_packet, run]).await;
            let h = JobsCompleteLinkedStep::with_client(
                crate::handlers::common::api_client(),
                base,
                test_owner(),
            );
            (h, puts)
        };

        let (h, puts) = landed(green_gate(json!({ "agent_run": RUN })), claimed()).await;
        h.invoke(&landing_args(), &ctx(green.clone()))
            .await
            .expect("the green lands");
        let puts = puts.lock().unwrap().clone();
        assert_eq!(puts.len(), 1, "{puts:?}");
        assert_eq!(puts[0].1[EXIT_CLAIM_KEY], CLAIM, "{puts:?}");

        let (h, puts) = landed(executing_packet(json!({ "agent_run": RUN })), claimed()).await;
        h.invoke(
            &delivery_args(),
            &step_ctx(step_done_marker(json!({ "agent_run": RUN }))),
        )
        .await
        .expect("the delivery lands");
        let puts = puts.lock().unwrap().clone();
        assert_eq!(puts.len(), 1, "{puts:?}");
        assert_eq!(puts[0].1[EXIT_CLAIM_KEY], CLAIM, "{puts:?}");

        let (h, puts) = landed(green_gate(json!({ "agent_run": RUN })), run("active")).await;
        h.invoke(&landing_args(), &ctx(green)).await.expect("runs");
        let puts = puts.lock().unwrap().clone();
        assert!(puts[0].1.get(EXIT_CLAIM_KEY).is_none(), "{puts:?}");
    }

    /// A RED ENDS THE RUN AND FREES ITS SLOT (backlog e5cec272). A red
    /// gate landed nothing on its run, so the run's robots claim held
    /// its slot until `lease_until`. The rule
    /// `agent-run-is-refused-on-gate-red`, read from its file and
    /// matched as the dispatcher matches it, fires on a FAILED gate-run
    /// close only, and completes `building` with `result = refused`
    /// naming the claim the step held — and a green does not match it.
    #[tokio::test]
    async fn a_red_gate_refuses_its_run_and_names_the_claim() {
        use boss_dispatcher::rules::expr::NoHelpers;
        use boss_dispatcher::rules::registry::{Registry, match_event};
        use boss_jobs::flow_resources::{EXIT_CLAIM_KEY, TOKEN_KEY};
        const CLAIM: &str = "5b0f3c1e-8f2a-4f0e-9a51-3d2c1b0a9f8e";
        let path =
            boss_testing::dispatcher_rules_dir().join("agent-run-is-refused-on-gate-red.toml");
        let toml = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let reg = Registry::from_toml(&toml).expect("the rule file parses");
        let close = |outcome: &str| {
            json!({ "id": GATE, "kind": "gate-run", "outcome": outcome,
                    "closed_on": "2026-11-08", "parent_step_id": null })
        };
        assert!(
            match_event(&reg, "jobs.job.closed", &close("completed"), &NoHelpers)
                .matched
                .is_empty(),
            "a green is the landing rule's, not this one's"
        );
        let red = close("failed");
        let matched = match_event(&reg, "jobs.job.closed", &red, &NoHelpers).matched;
        assert_eq!(matched.len(), 1, "a red gate-run fires the rule once");
        let inv = &matched[0].invocations[0];
        assert_eq!(inv.handler, "jobs.complete_linked_step");

        let mut claimed = run("active");
        claimed["steps"][2]["metadata"][TOKEN_KEY] = json!({ "id": CLAIM });
        let (base, puts, _) = mock_jobs(vec![
            green_gate(json!({ "agent_run": RUN, "branch": "fix/x" })),
            claimed,
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&inv.args, &ctx(red))
            .await
            .expect("the red ends the run");
        let puts = puts.lock().unwrap().clone();
        assert_eq!(puts.len(), 1, "{puts:?}");
        assert_eq!(puts[0].0, "r-building");
        assert_eq!(puts[0].1["status"], "completed", "{puts:?}");
        assert_eq!(puts[0].1["metadata"]["result"], "refused", "{puts:?}");
        assert_eq!(puts[0].1["metadata"]["gate_run"]["branch"], "fix/x");
        assert_eq!(puts[0].1[EXIT_CLAIM_KEY], CLAIM, "{puts:?}");
    }

    /// A WITHDRAWN GATE ENDS ITS HANDED RUN AT ONCE (backlog 19a674cf).
    /// A gate withdrawn before any runner pod existed judged nothing, so
    /// neither the green nor the red rule ever reaches the run `boss
    /// gate` handed it — the run waited on `verdict` until the silence
    /// clock aged it `died` hours later. The rule
    /// `agent-run-is-refused-on-gate-withdrawn`, read from its file and
    /// matched as the dispatcher matches it, fires on a WITHDRAWN close
    /// only, and completes the handed run's `verdict` as `refused` with
    /// `category = gate-withdrawn`.
    #[tokio::test]
    async fn a_withdrawn_gate_refuses_its_handed_run() {
        use boss_dispatcher::rules::expr::NoHelpers;
        use boss_dispatcher::rules::registry::{Registry, match_event};
        let path = boss_testing::dispatcher_rules_dir()
            .join("agent-run-is-refused-on-gate-withdrawn.toml");
        let toml = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let reg = Registry::from_toml(&toml).expect("the rule file parses");
        let close = |outcome: &str| {
            json!({ "id": GATE, "kind": "gate-run", "outcome": outcome,
                    "closed_on": "2026-11-19", "parent_step_id": null })
        };
        for other in ["completed", "failed", "lost", "refused"] {
            assert!(
                match_event(&reg, "jobs.job.closed", &close(other), &NoHelpers)
                    .matched
                    .is_empty(),
                "a `{other}` gate-run is not this rule's"
            );
        }
        let withdrawn = close("withdrawn");
        let matched = match_event(&reg, "jobs.job.closed", &withdrawn, &NoHelpers).matched;
        assert_eq!(matched.len(), 1, "a withdrawn gate-run fires the rule once");
        let inv = &matched[0].invocations[0];
        assert_eq!(inv.handler, "jobs.complete_linked_step");

        // The run as `boss gate` leaves it: `building` completed
        // `handed`, the hand-off record on the packet, `verdict` open.
        let mut handed = run("completed");
        handed["steps"][2]["metadata"]["result"] = json!("handed");
        handed["steps"].as_array_mut().expect("steps").insert(
            3,
            json!({ "id": "r-verdict", "spec_slug": "verdict",
                               "status": "ready", "metadata": {} }),
        );
        handed["metadata"][boss_jobs::gate_handoff::KEY] = json!({
            "schema": 1, "run": RUN, "gate_run": GATE,
            "command": "99999999-9999-4999-8999-999999999999",
            "accepted_at": "2026-11-19T13:00:00Z", "accepted_by": "agent-claude",
            "branch": "fix/x", "sha": "abc123" });
        let (base, puts, _) = mock_jobs(vec![
            green_gate(json!({ "agent_run": RUN, "branch": "fix/x" })),
            handed,
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&inv.args, &ctx(withdrawn))
            .await
            .expect("the withdrawal ends the run");
        let puts = puts.lock().unwrap().clone();
        assert_eq!(puts.len(), 1, "{puts:?}");
        assert_eq!(puts[0].0, "r-verdict", "{puts:?}");
        assert_eq!(puts[0].1["status"], "completed", "{puts:?}");
        assert_eq!(puts[0].1["metadata"]["result"], "refused", "{puts:?}");
        assert_eq!(
            puts[0].1["metadata"]["category"], "gate-withdrawn",
            "{puts:?}"
        );
        assert_eq!(puts[0].1["metadata"]["gate_run"]["branch"], "fix/x");
    }

    /// A MOVED REQUEST'S WITHDRAWAL IS NOT ITS RUN'S ENDING (backlog
    /// 7fe00359, design ba7d80d1). The original of a move closes
    /// `withdrawn` while its successor waits under the same run, so the
    /// withdrawn rule, read from its file, leaves that run open and says
    /// on it where its gate went. A move only written, not bound, and one
    /// naming another original are read as errors and end nothing.
    #[tokio::test]
    async fn a_gate_withdrawn_for_its_successor_leaves_its_run_waiting() {
        use boss_dispatcher::rules::expr::NoHelpers;
        use boss_dispatcher::rules::registry::{Registry, match_event};
        use boss_jobs::gate_move;
        let path = boss_testing::dispatcher_rules_dir()
            .join("agent-run-is-refused-on-gate-withdrawn.toml");
        let toml = std::fs::read_to_string(path).expect("the rule file reads");
        let reg = Registry::from_toml(&toml).expect("the rule file parses");
        let close = json!({ "id": GATE, "kind": "gate-run", "outcome": "withdrawn",
                            "closed_on": "2026-12-26", "parent_step_id": null });
        let matched = match_event(&reg, "jobs.job.closed", &close, &NoHelpers).matched;
        let args = &matched[0].invocations[0].args;
        let edge = |from: uuid::Uuid| {
            json!({"contract_version": 1, "from": from, "from_node": "w-1",
                "to": gate_move::successor_of(from), "to_node": "w-4",
                "accepted_at": "2026-12-14T19:17:00Z"})
        };
        let own: uuid::Uuid = GATE.parse().unwrap();
        for (moved_to, bound, ends) in [
            (Some(edge(own)), true, Some(false)),
            (None, true, Some(true)),
            (Some(edge(own)), false, None),
            (Some(edge(uuid::Uuid::from_u128(7))), true, None),
        ] {
            let mut receipt = json!({"verdict": "withdrawn"});
            if let Some(edge) = moved_to {
                receipt[gate_move::MOVED_TO] = edge;
            }
            let claim = json!({"contract_version": 1, "verdict_receipt": receipt});
            let mut meta = json!({ "agent_run": RUN, "branch": "fix/x",
                "gate_orphan_claim": claim });
            if bound {
                meta["_immutable_metadata"] = json!({ "gate_orphan_claim": claim });
            }
            let (base, puts, patches) = mock_jobs(vec![green_gate(meta), run("ready")]).await;
            let handler = JobsCompleteLinkedStep::with_client(
                crate::handlers::common::api_client(),
                base,
                test_owner(),
            );
            let answer = handler.invoke(args, &ctx(close.clone())).await;
            let puts = puts.lock().unwrap().len();
            match ends {
                Some(true) => assert_eq!((answer.is_ok(), puts), (true, 1)),
                None => {
                    assert!(
                        matches!(answer, Err(HandlerError::Permanent(_))),
                        "{answer:?}"
                    );
                    assert_eq!(puts, 0);
                }
                Some(false) => {
                    answer.expect("a move is not an error");
                    assert_eq!(puts, 0, "the run still waits on its verdict");
                    let patches = format!("{:?}", patches.lock().unwrap());
                    let to = gate_move::successor_of(own).to_string();
                    assert!(patches.contains(&to), "{patches}");
                }
            }
        }
    }

    /// A MOVE THAT SUBMITTED NO SUCCESSOR ENDS ITS OPEN RUN (review
    /// f9ba86f5 A1). No other gate answers it, so it is refused like any
    /// withdrawn gate's. Only the completed verdict of this same move says
    /// so; anything else leaves the run waiting, as a finished move does.
    #[tokio::test]
    async fn a_move_that_submitted_no_successor_ends_its_open_run() {
        use boss_dispatcher::rules::expr::NoHelpers;
        use boss_dispatcher::rules::registry::{Registry, match_event};
        use boss_jobs::gate_move::{MOVED_TO, NOT_SUBMITTED, successor_of};
        let path = boss_testing::dispatcher_rules_dir()
            .join("agent-run-is-refused-on-gate-withdrawn.toml");
        let reg = Registry::from_toml(&std::fs::read_to_string(path).unwrap()).unwrap();
        let close = json!({ "id": GATE, "kind": "gate-run", "outcome": "withdrawn",
                            "closed_on": "2026-12-27", "parent_step_id": null });
        let matched = match_event(&reg, "jobs.job.closed", &close, &NoHelpers).matched;
        let args = &matched[0].invocations[0].args;
        let own: uuid::Uuid = GATE.parse().unwrap();
        let moved = json!({"contract_version": 1, "from": own, "from_node": "w-1",
            "to": successor_of(own), "to_node": "w-4", "accepted_at": "2026-12-14T19:17:00Z"});
        let claim = json!({"contract_version": 1,
            "verdict_receipt": {"verdict": "withdrawn", MOVED_TO: moved}});
        let mut elsewhere = moved.clone();
        elsewhere["to_node"] = json!("w-5");
        let receipt = |why: serde_json::Value, moved: &serde_json::Value| {
            json!({"verdict": "withdrawn", MOVED_TO: moved, NOT_SUBMITTED: why}).to_string()
        };
        let said = json!("original source parent p is closed");
        for (text, status, ends) in [
            (receipt(said.clone(), &moved), "completed", true),
            (receipt(json!(null), &moved), "completed", false),
            (receipt(json!(""), &moved), "completed", false),
            (receipt(said.clone(), &elsewhere), "completed", false),
            (receipt(said, &moved), "ready", false),
            ("not a receipt".into(), "completed", false),
        ] {
            let mut gate = green_gate(json!({ "agent_run": RUN, "branch": "fix/x",
                "gate_orphan_claim": claim,
                "_immutable_metadata": {"gate_orphan_claim": claim} }));
            gate["steps"] = json!([{"id": "g-verdict", "spec_slug": "record-verdict",
                "title": "Record the receipt", "status": status,
                "metadata": {"verdict": "withdrawn", "receipt": text}}]);
            let (base, puts, patches) = mock_jobs(vec![gate, run("ready")]).await;
            let handler = JobsCompleteLinkedStep::with_client(
                crate::handlers::common::api_client(),
                base,
                test_owner(),
            );
            handler.invoke(args, &ctx(close.clone())).await.unwrap();
            assert_eq!(puts.lock().unwrap().len(), usize::from(ends), "{text}");
            let wrote = format!("{:?} {:?}", puts.lock().unwrap(), patches.lock().unwrap());
            let told = wrote.contains("carries this packet's gate");
            assert_eq!(told, !ends, "{text}: {wrote}");
            assert_eq!(wrote.contains("gate-withdrawn"), ends, "{wrote}");
        }
    }

    /// A GATE-RUN IS NAMED AS A GATE-RUN, NOT AS A CAR (backlog 65d7de09).
    /// The evidence stamped every closing packet's id under `car`, so a
    /// run's `building` read `gate_run.car = 387162a9` — a gate-run —
    /// while its real car was 6032a604. Each of the three rules a gate's
    /// close fires, read from its file and matched as the dispatcher
    /// matches it, names the gate-run under the key `boss gate`'s
    /// hand-off writes (`gate_handoff::EVIDENCE_ID`), says nothing under
    /// `car`, and guard 3 reads the same key: a step already carrying
    /// this gate-run's stamp writes nothing.
    #[tokio::test]
    async fn a_gate_runs_close_names_the_gate_run_and_no_car() {
        use boss_dispatcher::rules::expr::NoHelpers;
        use boss_dispatcher::rules::registry::{Registry, match_event};
        use boss_jobs::gate_handoff::EVIDENCE_ID;
        for (rule, outcome) in [
            ("agent-run-lands-on-gate-green", "completed"),
            ("agent-run-is-refused-on-gate-red", "failed"),
            ("agent-run-is-refused-on-gate-withdrawn", "withdrawn"),
        ] {
            let path = boss_testing::dispatcher_rules_dir().join(format!("{rule}.toml"));
            let toml = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
            let reg = Registry::from_toml(&toml).expect("the rule file parses");
            let close = json!({ "id": GATE, "kind": "gate-run", "outcome": outcome,
                                "closed_on": "2026-11-25", "parent_step_id": null });
            let matched = match_event(&reg, "jobs.job.closed", &close, &NoHelpers).matched;
            assert_eq!(matched.len(), 1, "{rule} fires once on {outcome}");
            let inv = &matched[0].invocations[0];

            let (base, puts, _) = mock_jobs(vec![
                green_gate(json!({ "agent_run": RUN, "branch": "fix/x" })),
                run("ready"),
            ])
            .await;
            let h = JobsCompleteLinkedStep::with_client(
                crate::handlers::common::api_client(),
                base,
                test_owner(),
            );
            h.invoke(&inv.args, &ctx(close.clone()))
                .await
                .expect("the close ends the run");
            let puts = puts.lock().unwrap().clone();
            assert_eq!(puts.len(), 1, "{rule}: {puts:?}");
            let evidence = &puts[0].1["metadata"]["gate_run"];
            assert_eq!(evidence[EVIDENCE_ID], GATE, "{rule}: {evidence}");
            assert!(evidence.get("car").is_none(), "{rule}: {evidence}");

            let mut stamped = run("ready");
            stamped["steps"][2]["metadata"]["gate_run"] = json!({ EVIDENCE_ID: GATE });
            let (base, puts, _) = mock_jobs(vec![
                green_gate(json!({ "agent_run": RUN, "branch": "fix/x" })),
                stamped,
            ])
            .await;
            let h = JobsCompleteLinkedStep::with_client(
                crate::handlers::common::api_client(),
                base,
                test_owner(),
            );
            h.invoke(&inv.args, &ctx(close)).await.expect("runs");
            assert!(
                puts.lock().unwrap().is_empty(),
                "{rule}: already stamped by this gate-run"
            );
        }
    }

    /// The default is the JOB metadata — every rule authored before v7
    /// names no `link_from` and must be untouched by it.
    #[test]
    fn no_link_from_is_the_job_metadata() {
        assert!(matches!(LinkFrom::from_args(&args()), Ok(LinkFrom::Job)));
        assert!(matches!(
            LinkFrom::from_args(&delivery_args()),
            Ok(LinkFrom::Step)
        ));
    }
}

#[cfg(test)]
mod noop_reason_tests {
    use super::noop_reason;
    use serde_json::json;

    const ALLOWED: [&str; 3] = ["investigate", "design-review", "build"];
    /// The closing packet — a car, or a design — the obligation follows.
    const CAR: &str = "c4a1c0de-0000-4000-8000-000000000001";

    /// A design that asks no question is RECORDED on the item's draft
    /// (backlog ac141c99): the item's own route skips `design-review`
    /// and opens `build` at filing. When that design later publishes,
    /// the backstop rule finds no review to complete and the build
    /// open — and that is not a dead link: the packet already took this
    /// design in, on the completed draft that names it. Saying "most
    /// often because nobody has triaged it yet" there, on both packets,
    /// would be a confident wrong note.
    #[test]
    fn a_counterpart_the_packet_already_recorded_says_nothing() {
        let item = json!({ "steps": [
            { "spec_slug": "draft-design", "status": "completed",
              "metadata": { "design_id": CAR, "disposition": "recorded" } },
            { "spec_slug": "design-review", "status": "skipped", "metadata": {} },
            { "spec_slug": "build", "status": "ready", "metadata": {} },
        ]});
        assert_eq!(noop_reason(&item, &["design-review"], CAR), None);
        // The control: a DIFFERENT design reaching the same packet is
        // one it never took in, and that is still said out loud.
        let other = "d1ffe4e7-0000-4000-8000-000000000002";
        let why = noop_reason(&item, &["design-review"], other).expect("reported");
        assert!(why.contains("build"), "{why}");
    }

    fn packet(steps: &[(&str, &str)]) -> serde_json::Value {
        json!({
            "steps": steps
                .iter()
                .map(|(slug, st)| json!({"spec_slug": slug, "status": st}))
                .collect::<Vec<_>>()
        })
    }

    // The case that produced nothing at all. Car 80345764 named
    // 3adc2c49, merged, and the packet stayed at `triage` — the
    // obligation cannot complete triage because choosing a disposition
    // is the routing decision the protocol exists to record.
    #[test]
    fn an_untriaged_packet_is_worth_saying_out_loud() {
        let why = noop_reason(
            &packet(&[("triage", "ready"), ("build", "pending")]),
            &ALLOWED,
            CAR,
        )
        .expect("reported");
        assert!(why.contains("triage"), "{why}");
        assert!(why.contains("no actionable step"), "{why}");
    }

    // The half that matters just as much. JetStream is at-least-once
    // and jobs.job.closed has three emit sites, so this is the COMMON
    // path — a warning here would be a warning per redelivery, which
    // is a warning nobody reads.
    #[test]
    fn a_redelivery_says_nothing() {
        assert_eq!(
            noop_reason(
                &packet(&[("triage", "completed"), ("build", "completed")]),
                &ALLOWED,
                CAR
            ),
            None
        );
    }

    // A packet mid-transition has nothing open; a later event carries
    // it. Silence is right rather than a note that ages badly.
    #[test]
    fn a_packet_with_nothing_open_says_nothing() {
        assert_eq!(
            noop_reason(
                &packet(&[("triage", "pending"), ("build", "pending")]),
                &ALLOWED,
                CAR
            ),
            None
        );
    }

    // Guard against the report firing on the path that WORKS: if a
    // named step is open the handler completes it and never reaches
    // this function, but the predicate must not claim otherwise.
    #[test]
    fn an_actionable_packet_is_not_reported_as_a_noop() {
        // `build` is open and named — the caller completes it, so this
        // must not claim there was nothing to do.
        assert_eq!(
            noop_reason(&packet(&[("build", "ready")]), &ALLOWED, CAR),
            None
        );
        // Even alongside another open step, which is the shape that
        // first tripped this: `triage` open is not evidence of a dead
        // link when `build` is open too.
        assert_eq!(
            noop_reason(
                &packet(&[("triage", "ready"), ("build", "ready")]),
                &ALLOWED,
                CAR
            ),
            None
        );
    }

    #[test]
    fn the_message_names_what_the_obligation_can_complete() {
        let why =
            noop_reason(&packet(&[("needs-info", "active")]), &ALLOWED, CAR).expect("reported");
        for slug in ALLOWED {
            assert!(why.contains(slug), "{why} is missing {slug}");
        }
        assert!(why.contains("needs-info"), "{why}");
    }
}

/// THE ANSWER (backlog 05d301be): a rule may ask the obligation to read
/// the closing packet's recorded output and write what it says.
#[cfg(test)]
mod answer_tests {
    use super::tests::test_owner;
    use super::*;
    use boss_dispatcher::rules::expr::NoHelpers;
    use boss_dispatcher::rules::registry::{Registry, match_event};

    const REQUEST: &str = "55555555-5555-4555-8555-555555555555";
    const RELEASE: &str = "66666666-6666-4666-8666-666666666666";
    const TAG_STEP: &str = "77777777-7777-4777-8777-777777777777";
    const MERGE_SHA: &str = "e4d5d9816d34a1b2c3d4e5f60718293a4b5c6d7e";

    fn ctx(payload: serde_json::Value) -> InvocationContext {
        InvocationContext {
            event_timestamp: None,
            rule_name: "complete-release-tag-on-tag-release-answered".into(),
            triggering_event_id: "evt-close-9".into(),
            triggering_topic: "jobs.job.closed".into(),
            event_payload: payload,
        }
    }

    /// The rule complete-release-tag-on-tag-release-answered, read from
    /// its file and matched against an answered ops-request's close, so
    /// the args below are exactly what the dispatcher hands this handler
    /// — not a copy of the file typed here.
    fn tag_release_rule_args() -> Vec<(String, Value)> {
        let path = boss_testing::dispatcher_rules_dir()
            .join("complete-release-tag-on-tag-release-answered.toml");
        let toml = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let reg = Registry::from_toml(&toml).expect("the rule file parses");
        let matched =
            match_event(&reg, "jobs.job.closed", &request_close_marker(), &NoHelpers).matched;
        assert_eq!(
            matched.len(),
            1,
            "an answered ops-request fires the rule once"
        );
        let inv = &matched[0].invocations[0];
        assert_eq!(inv.handler, "jobs.complete_linked_step");
        inv.args.clone()
    }

    fn request_close_marker() -> serde_json::Value {
        json!({
            "id": REQUEST,
            "kind": "ops-request",
            "outcome": "answered",
            "closed_on": "2026-09-18",
            "title": "Run tag-release on forge",
            "subject_id": "forge",
            "parent_step_id": null,
        })
    }

    /// An answered tag-release ops-request: the verb's output rides its
    /// `execute` step, the release packet its `release` edge.
    fn tag_release_request(verb: &str, output: &str) -> serde_json::Value {
        json!({
            "id": REQUEST,
            "kind": "ops-request",
            "title": "Run tag-release on forge",
            "status": "closed",
            "subject": { "subject_kind": "custom", "id": "forge" },
            "metadata": { "host": "forge", "verb": verb,
                          "args": ["v1.2.3", MERGE_SHA, RELEASE],
                          "release": RELEASE, "outcome": "answered" },
            "steps": [
                { "id": "r-filed", "spec_slug": "filed", "status": "completed", "metadata": {} },
                { "id": "r-execute", "spec_slug": "execute", "status": "completed",
                  "metadata": { "disposition": "answered", "exit_code": "0",
                                "output": output, "runner_host": "forge" } },
            ],
        })
    }

    /// The release packet at its `tag` step (cut-a-release: tag and sha
    /// required at done; `authority_role` on the step keeps it gated).
    fn release_packet(tag_status: &str) -> serde_json::Value {
        json!({
            "id": RELEASE,
            "kind": "cut-a-release",
            "title": "Release v1.2.3 decided — boss",
            "status": "open",
            "metadata": { "version": "1.2.3" },
            "steps": [
                { "id": "s-approve", "spec_slug": "approve", "status": "completed",
                  "metadata": { "decision": "approved" } },
                { "id": TAG_STEP, "spec_slug": "tag", "status": tag_status,
                  "metadata": { "authority_role": "platform-admin" } },
                { "id": "s-mirror", "spec_slug": "mirror", "status": "pending", "metadata": {} },
            ],
        })
    }

    fn answered_output() -> String {
        let short = &MERGE_SHA[..12];
        format!(
            "tag-release: forge: no tag v1.2.3 on remote forgejo\n\
             tag-release: record: pr-train 0000abcd merged as {short} (57 closed trains read)\n\
             tag-release: converged main: {short} carries {short}\n\
             tag-release: read back: refs/tags/v1.2.3 on remote forgejo peels to {MERGE_SHA}\n\
             tag-release: v1.2.3 at {MERGE_SHA} (packet {RELEASE})\n"
        )
    }

    #[tokio::test]
    async fn an_answered_tag_release_completes_the_release_tag_step_from_its_read_back() {
        let (base, puts, patches) = super::tests::mock_jobs(vec![
            tag_release_request("tag-release", &answered_output()),
            release_packet("ready"),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&tag_release_rule_args(), &ctx(request_close_marker()))
            .await
            .expect("runs");

        let calls = puts.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "exactly the tag step completed: {calls:?}");
        let (step_id, body) = &calls[0];
        assert_eq!(step_id, TAG_STEP);
        assert_eq!(body["status"], "completed");
        // The step's two required fields, COPIED from the read-back line.
        assert_eq!(body["metadata"]["tag"], "v1.2.3");
        assert_eq!(body["metadata"]["sha"], MERGE_SHA);
        // The evidence names the request, under the rule's own key.
        assert_eq!(body["metadata"]["tagged_by"]["car"], REQUEST);
        assert_eq!(body["metadata"]["tagged_by"]["outcome"], "answered");
        assert!(
            body["metadata"].get("authority_role").is_none(),
            "the step's own keys are not re-sent: the merge door keeps them (e39a9d2a)"
        );
        assert!(patches.lock().unwrap().is_empty(), "nothing to note");
    }

    /// A verb that SUCCEEDED and printed no line the pattern matches —
    /// its output shape moved on, and nothing was read back. The step
    /// stays the founder's and both packets say why (v5's answer,
    /// which a clean exit keeps: the failure mode reads the exit, and
    /// this one is 0).
    ///
    /// This case used to be spelled with a `REFUSED` output and exit 0,
    /// which the verb cannot produce — `refuse()` exits 1 like `fail()`
    /// does, so that request's step records exit 1 and v7 troubles the
    /// release. The refusal is pinned there, in
    /// tests/publish_pr_answer.rs, where a mock can take the alert.
    #[tokio::test]
    async fn an_answer_with_no_read_back_line_completes_nothing_and_says_so_on_both_ends() {
        let no_line = "tag-release: forge: no tag v1.2.3 on remote forgejo\n\
                       tag-release: converged checkout: e4d5d98 resolves to e4d5d9816d34a1b2c3d4e5f60718293a4b5c6d7e\n\
                       tag-release: done\n";
        let (base, puts, patches) = super::tests::mock_jobs(vec![
            tag_release_request("tag-release", no_line),
            release_packet("ready"),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&tag_release_rule_args(), &ctx(request_close_marker()))
            .await
            .expect("runs");

        assert!(puts.lock().unwrap().is_empty(), "no step completed");
        let notes = patches.lock().unwrap().clone();
        let mut on: Vec<&str> = notes.iter().map(|(id, _)| id.as_str()).collect();
        on.sort_unstable();
        assert_eq!(on, [REQUEST, RELEASE], "the note lands on both ends");
        for (_, body) in &notes {
            let why = body["obligation_noop"]["why"].as_str().unwrap_or("");
            assert!(
                why.contains("no line"),
                "the note says what was missing: {why}"
            );
            assert!(why.contains("tag-release"), "and names the pattern: {why}");
        }
    }

    /// Another verb's answered request carrying the same `release` edge
    /// (the GitHub-release verb, one day) is not this rule's.
    #[tokio::test]
    async fn another_verbs_answer_is_not_this_rules() {
        let (base, puts, patches) = super::tests::mock_jobs(vec![
            tag_release_request("github-release", &answered_output()),
            release_packet("ready"),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&tag_release_rule_args(), &ctx(request_close_marker()))
            .await
            .expect("runs");
        assert!(puts.lock().unwrap().is_empty(), "no step completed");
        assert!(patches.lock().unwrap().is_empty(), "nothing noted either");
    }

    /// Redelivery: the tag step already completed by the first delivery
    /// is left alone, silently.
    #[tokio::test]
    async fn a_redelivered_answer_writes_nothing() {
        let (base, puts, patches) = super::tests::mock_jobs(vec![
            tag_release_request("tag-release", &answered_output()),
            release_packet("completed"),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        h.invoke(&tag_release_rule_args(), &ctx(request_close_marker()))
            .await
            .expect("runs");
        assert!(puts.lock().unwrap().is_empty());
        assert!(patches.lock().unwrap().is_empty());
    }

    /// A pattern that is not a regex is rule authoring, the same on
    /// every redelivery: Permanent, never a retry.
    #[tokio::test]
    async fn a_malformed_verdict_pattern_is_a_permanent_error() {
        let (base, _, _) = super::tests::mock_jobs(vec![
            tag_release_request("tag-release", &answered_output()),
            release_packet("ready"),
        ])
        .await;
        let h = JobsCompleteLinkedStep::with_client(
            crate::handlers::common::api_client(),
            base,
            test_owner(),
        );
        let mut a = tag_release_rule_args();
        for (k, v) in a.iter_mut() {
            if k == "verdict_pattern" {
                *v = Value::String("(?P<tag>[".into());
            }
        }
        let err = h
            .invoke(&a, &ctx(request_close_marker()))
            .await
            .expect_err("a bad regex cannot be retried into a good one");
        assert!(matches!(err, HandlerError::Permanent(_)), "{err:?}");
    }

    #[test]
    fn answer_substitutions_render_every_named_group_as_text() {
        let groups = json!({ "tag": "v1.2.3", "n": 7 });
        let shipped = Shipped {
            car: REQUEST.into(),
            branch: "(no branch recorded)".into(),
            title: "t".into(),
            evidence: json!({}),
            answer: groups.as_object().cloned().unwrap_or_default(),
        };
        let template: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(r#"{"tag": "{tag}", "count": "{n} cars", "who": "{car}"}"#)
                .unwrap();
        let merged = fill(&serde_json::Map::new(), &template, &shipped);
        assert_eq!(merged["tag"], "v1.2.3");
        assert_eq!(
            merged["count"], "7 cars",
            "a numeric group renders as its digits"
        );
        assert_eq!(merged["who"], REQUEST, "the car facts still substitute");
    }
}
