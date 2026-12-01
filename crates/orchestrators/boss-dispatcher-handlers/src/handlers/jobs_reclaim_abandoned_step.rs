//! `jobs.reclaim_abandoned_step` — a clock rule RELEASES a step whose
//! named executor run is dead, a bound after the death was recorded.
//!
//! The gap this closes (backlog a3397b01, 2026-09-19): when a session
//! died at ~15:39Z it orphaned fifteen `agent-run` packets, and TWELVE
//! of them held a step that was claimed, built, gate green and never
//! handed back. The durable inbox (923b6571) gave QUEUED work a door
//! out — `boss dispatch --next` reads a station and takes the first
//! WAITING step — and an active step is not waiting, it is somebody's.
//! So the twelve were invisible to every queue read, and recovery was
//! by hand.
//!
//! ## Two facts, two bounds — and why that is the safety argument
//!
//! `agent-run-dies-when-building-is-silent` completes the run's
//! `building` step with `result = died` after four hours of packet
//! silence, and says in its own header that it leaves the executing
//! step "exactly as the builder left it — claimed, active — because
//! releasing it is a routing decision this rule must not make." This
//! handler makes that decision, and deliberately does NOT make it on
//! the same tick:
//!
//! - **The run is dead** is written onto the run's packet at the death
//!   rule's bound, with the silence measured, the bound and the tick.
//! - **Its work is free** is written onto the claimed step here, an
//!   `after_hours` bound LATER, naming the run it was taken from and
//!   the instant that run was declared dead.
//!
//! A reclaim is the one move in this loop that can put two executors on
//! one step, so the packet's constraint was that it be observable in
//! the record BEFORE it acts. Two separated facts are how: for the
//! whole of `after_hours` the record says a run is dead and its step is
//! still held, which is a state an operator can read and act on before
//! anything moves. Collapsing them into one reaction would act on a
//! fact nobody could have read first.
//!
//! ## How a slow-but-alive executor is protected
//!
//! 1. **The step names its run.** `boss dispatch` writes
//!    `agent_run = <run id>` onto the step it claims (backlog dd6d44b7),
//!    so the handler asks whether THAT run died rather than inferring
//!    abandonment from the step's own stillness. A re-dispatched step
//!    carries the NEW run's id and is never freed on the old one's
//!    death.
//! 2. **A step with no edge is reported and left alone.** Nothing names
//!    its executor, so nothing here can tell abandoned from busy — and
//!    guessing is the one move a reclaim may not make. Steps claimed
//!    before the edge existed fall here, permanently; they are a hand's
//!    work, and the warn names each one. The population warned about is
//!    the one `boss dispatch --next` selects from — a step carrying the
//!    agent block's model key — so a PERSON's claimed task is never in
//!    this rule's sight, and the warn stays a thing somebody reads.
//! 3. **The run's own silence.** Death is measured on the run packet
//!    off movement the executor produces; an executor that is slow but
//!    alive keeps its run moving and it never dies.
//! 4. **A run that moved after it died is not free.** Anything that
//!    touched the run packet after the death stamp — a late handback, a
//!    hand — holds the step. The death is the last word only while it
//!    stays the last word.
//! 5. **A newer open run holds the step** (backlog dd49f300). A
//!    re-dispatch files its run before it writes the step's edge, so an
//!    open run on the board naming the packet and step outranks an edge
//!    still naming the ended one.
//! 6. **The write is judged on a fresh read.** The board is minutes
//!    old by the time a release is judged; the step is read again and
//!    must still be the same claim — `active`, the same edge, the same
//!    holder. The merge door has no compare-and-set, so this narrows the
//!    window to the two writes; it does not close it.
//!
//! A run that ENDS `refused` is reclaimed the same way, with no bound
//! (`a-refused-run-returns-its-step-to-its-station`): the refusal is the
//! executor's own word that it stopped, and `carry_run` copies its
//! `report` — why it stopped — onto the step it gives back.
//!
//! It is a BOUND, not a mutex, and the rule file says so out loud. The
//! lock shape is a lease the executor renews; nothing in the tree
//! renews anything today, so this is the cheaper half that reuses a
//! live mechanism.
//!
//! ## Which way it scans, and why
//!
//! From the OPEN BOARD, not from the run registry. The question is
//! "which claimed steps are held by a dead run", and every such step is
//! on an open packet — a packet with an active step cannot be closed.
//! The open board is bounded by operational reality (176 packets on
//! 2026-09-19); closed `agent-run` packets grow forever, so a scan of
//! them would be a cost that rises with the deployment's age for an
//! answer that does not.
//!
//! ## Idempotence
//!
//! A released step is `ready`, not `active`, so the next tick does not
//! see it; and the release CLEARS the `agent_run` edge, so even a step
//! re-claimed and re-abandoned is judged against its own run. Nothing
//! is ever written twice.

use super::common::{api_client, get_json, open_jobs, row_or_refuse, write_json};
use super::jobs_age_out_step::last_moved;
use super::jobs_complete_linked_step::{step_by_slug, unusable_link};
use async_trait::async_trait;
use boss_dispatcher::rules::expr::Value;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext, arg, arg_string};
use chrono::{DateTime, Utc};
use serde_json::json;
use std::sync::Arc;

/// Default metadata key the release's own evidence lands under on the
/// freed step. Overridable per rule via the `evidence_key` arg.
const DEFAULT_EVIDENCE_KEY: &str = "reclaimed";

/// The key the schedule runner writes the firing instant under, on
/// every sub-day tick (`schedule_runner::tick`) — the same clock the
/// death rule reads, and for the same reason: a handler that held one
/// of its own could judge hours a daily cadence never gave it.
const TICK_AT: &str = "_at";

/// PURE: the release's evidence, carrying the run's own account of how
/// it ended when the rule names one.
///
/// `carry` is a metadata key on the run's `run_step` (backlog 2b927025,
/// design d32b58b7 step 3). A run ended by a RED gate carries the
/// gate-run's id and branch under `gate_run`, which
/// `agent-run-is-refused-on-gate-red` writes; copied onto the freed
/// step, they are the findings the next builder's brief prints with the
/// step's metadata, verbatim, so the repair starts from the red rather
/// than from a fetch. Absent on the run, the key is `null` here: the
/// evidence says it looked.
pub(crate) fn release_evidence(
    run: &serde_json::Value,
    run_step: &str,
    carry: Option<&str>,
    fields: serde_json::Value,
) -> serde_json::Value {
    let mut evidence = fields;
    if let Some(key) = carry
        && let Some(obj) = evidence.as_object_mut()
    {
        let carried = step_by_slug(run, run_step)
            .and_then(|step| step.pointer(&format!("/metadata/{key}")))
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        obj.insert(key.to_string(), carried);
    }
    evidence
}

/// The longest text a release copies through a bounded carry onto the
/// freed step — the same bound a block's why takes (`boss_jobs::block`), and
/// for the same reason: a report is prose of any length, and the step
/// is a record every later reader loads (builder rule 21.1).
pub(crate) const CARRY_RUN_MAX_CHARS: usize = 2000;

/// PURE: the run packet's own `metadata.<key>`, bounded, for the
/// `carry_run` arg (backlog dd49f300). `carry` reads a key off the
/// run's ending STEP, where a red stamps its gate-run; a refusal's
/// reason is not there — `boss dispatch --report` writes it on the
/// packet as `report` — so the refused return names a packet key.
///
/// Within the bound the value is copied as it stands. Past it, the
/// step keeps the first [`CARRY_RUN_MAX_CHARS`] characters and says how
/// long the whole was and which run holds it, so the cut is on the
/// record rather than silent; the run packet keeps the only full copy,
/// and it is closed, so it does not move. Absent, `null`: it looked.
pub(crate) fn carried_from_run(run: &serde_json::Value, key: &str) -> serde_json::Value {
    bounded_run_evidence(run, run.pointer(&format!("/metadata/{key}")))
}

/// The opt-in bound for ending-step evidence. The source step and key
/// remain the rule's to name, just as for `carry`.
fn carried_from_step_bounded(
    run: &serde_json::Value,
    run_step: &str,
    key: &str,
) -> serde_json::Value {
    let value =
        step_by_slug(run, run_step).and_then(|step| step.pointer(&format!("/metadata/{key}")));
    bounded_run_evidence(run, value)
}

fn bounded_run_evidence(
    run: &serde_json::Value,
    value: Option<&serde_json::Value>,
) -> serde_json::Value {
    let Some(value) = value else {
        return serde_json::Value::Null;
    };
    let text = match value.as_str() {
        Some(s) => s.to_string(),
        None => value.to_string(),
    };
    let chars = text.chars().count();
    if chars <= CARRY_RUN_MAX_CHARS {
        return value.clone();
    }
    json!({
        "text": text.chars().take(CARRY_RUN_MAX_CHARS).collect::<String>(),
        "chars": chars,
        "truncated": true,
        "whole_on": run.get("id"),
    })
}

/// PURE: why the step as a FRESH read shows it is no longer the claim
/// the board showed — `None` when it still is: `active`, its edge
/// naming `run_id`, held by `holder`.
///
/// The board is read once per tick and can be minutes old by the time
/// a release is judged; a re-dispatch or a hand in that window moves
/// the claim, and the release would then free a step somebody just took
/// (the window ac42dad9 found in the executor-refused arm). The merge
/// door has no compare-and-set, so this narrows the window to the two
/// writes rather than closing it, and the evidence says which run the
/// step was taken from either way.
pub(crate) fn moved_since_judged(
    fresh: &serde_json::Value,
    step_id: &str,
    run_id: &str,
    holder: Option<&str>,
) -> Option<String> {
    let Some(step) = fresh
        .get("steps")
        .and_then(|s| s.as_array())
        .into_iter()
        .flatten()
        .find(|s| s.get("id").and_then(|v| v.as_str()) == Some(step_id))
    else {
        return Some(format!("the fresh read carries no step {step_id}"));
    };
    let status = step.get("status").and_then(|v| v.as_str());
    if status != Some(CLAIMED) {
        return Some(format!("the step is now {status:?}, not `{CLAIMED}`"));
    }
    let edge = step
        .pointer(&format!("/metadata/{}", boss_jobs::agent_runs::EDGE_KEY))
        .and_then(|v| v.as_str());
    if edge != Some(run_id) {
        return Some(format!("the step's edge now names {edge:?}, not {run_id}"));
    }
    let now_held = step.get("assignee_id").and_then(|v| v.as_str());
    if now_held != holder {
        return Some(format!(
            "the step is now held by {now_held:?}, not {holder:?}"
        ));
    }
    None
}

/// The OPEN run of `run_kind`, other than `run_id`, that names `packet`
/// and the step `slug` — the board's account of a newer run already
/// working this step. A re-dispatch files its run BEFORE it writes the
/// step's edge, so for that window the edge still names the ended run;
/// the run's own `packet` and `step` keys are written at filing, so the
/// board sees it first. A step with no slug matches any run on its
/// packet: holding is the safe side of not knowing.
fn newer_open_run<'a>(
    board: &'a [serde_json::Value],
    run_kind: &str,
    run_id: &str,
    packet: &str,
    slug: Option<&str>,
) -> Option<&'a str> {
    board
        .iter()
        .filter(|j| j.get("kind").and_then(|v| v.as_str()) == Some(run_kind))
        .filter(|j| j.get("status").and_then(|v| v.as_str()) == Some("open"))
        .filter(|j| j.pointer("/metadata/packet").and_then(|v| v.as_str()) == Some(packet))
        .filter(|j| {
            slug.is_none_or(|s| j.pointer("/metadata/step").and_then(|v| v.as_str()) == Some(s))
        })
        .filter_map(|j| j.get("id").and_then(|v| v.as_str()))
        .find(|id| *id != run_id)
}

/// The status a claim moves a step FROM (`Ready` → `Active`, the CAS in
/// `claim_step`), which is therefore the status a release moves it back
/// to. The pair is what makes the reclaim a restoration rather than a
/// new routing opinion.
const CLAIMED: &str = "active";
const WAITING: &str = "ready";

pub struct JobsReclaimAbandonedStep {
    client: boss_core::machine_token::Client,
    jobs_base: String,
}

impl JobsReclaimAbandonedStep {
    pub fn new(jobs_base: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            client: api_client(),
            jobs_base: jobs_base.into(),
        })
    }

    /// Construct with a custom reqwest client (tests point it at a
    /// local stand-in for jobs-api).
    pub fn with_client(
        client: boss_core::machine_token::Client,
        jobs_base: impl Into<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            client,
            jobs_base: jobs_base.into(),
        })
    }

    fn base(&self) -> &str {
        self.jobs_base.trim_end_matches('/')
    }
}

/// What the run packet says about its own ending, as this handler needs
/// to read it.
#[derive(Debug, PartialEq)]
pub(crate) enum RunVerdict {
    /// The run's `run_step` is completed carrying `dead_result`, and
    /// nothing has touched the packet since — `at` is when that was
    /// recorded, server-stamped.
    Dead { at: DateTime<Utc> },
    /// The run is not (or not yet, or no longer) evidence that the step
    /// is free, with the reason for the journal.
    Holds { why: String },
}

/// Read the run packet's verdict on itself.
///
/// The death instant is the step's own `completed_at` — the server
/// stamps it at the flip and never takes it from a body — with the
/// death rule's `aged_out.at` (the tick that judged the silence) as the
/// fallback for a row that predates the column. A death with NEITHER
/// stamp is `Holds`: "I cannot tell when this died" is a finding, not a
/// licence to start the clock now, which would free the step an hour
/// later on an age nobody measured.
pub(crate) fn run_verdict(
    run: &serde_json::Value,
    run_step: &str,
    dead_result: &str,
    evidence_key: &str,
) -> RunVerdict {
    let holds = |why: String| RunVerdict::Holds { why };
    let Some(step) = step_by_slug(run, run_step) else {
        return holds(format!("the run carries no `{run_step}` step"));
    };
    if step.get("status").and_then(|v| v.as_str()) != Some("completed") {
        return holds(format!("`{run_step}` is still open — the run is running"));
    }
    let result = step
        .pointer("/metadata/result")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if result != dead_result {
        return holds(format!(
            "`{run_step}` ended `{result}`, not `{dead_result}`"
        ));
    }
    let parse = |v: Option<&serde_json::Value>| {
        v.and_then(|v| v.as_str())
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.with_timezone(&Utc))
    };
    let Some(at) = parse(step.get("completed_at"))
        .or_else(|| parse(step.pointer(&format!("/metadata/{evidence_key}/at"))))
        .or_else(|| parse(step.pointer("/metadata/aged_out/at")))
    else {
        return holds(format!(
            "`{run_step}` says `{dead_result}` but carries no instant — when it died \
             cannot be read, so when its work comes free cannot be either"
        ));
    };
    // GUARD 4. The death is the last word only while it stays the last
    // word: a packet that moved after it — a late handback, a hand
    // correcting the record — is not a packet nobody is attending.
    // Movement is read off the run WITHOUT its outcome terminals: the
    // death itself readies the `died` outcome, which completes a
    // fraction of a second after the stamp (run db18726d: 0.285 s), and
    // read as movement it held every died run's step forever (backlog
    // 41229ba2). A late handback is a task step, and still counts.
    if let Some(moved) = last_moved(&without_outcomes(run), None)
        && moved > at
    {
        return holds(format!(
            "the run moved at {} , after it died at {} — somebody is attending it",
            moved.to_rfc3339(),
            at.to_rfc3339()
        ));
    }
    RunVerdict::Dead { at }
}

/// The run as GUARD 4 reads it for movement: every step but its
/// `outcome`-kind terminals. Kept local rather than taught to
/// `last_moved`, whose other callers (the age-out rule's silence and
/// linked-success reads, the agent-step overdue alarm) measure how long
/// an OPEN packet has been quiet, where a terminal closing is movement
/// like any other.
fn without_outcomes(run: &serde_json::Value) -> serde_json::Value {
    let steps: Vec<serde_json::Value> = run
        .get("steps")
        .and_then(|s| s.as_array())
        .into_iter()
        .flatten()
        .filter(|s| s.get("kind").and_then(|k| k.as_str()) != Some(OUTCOME))
        .cloned()
        .collect();
    json!({ "metadata": run.get("metadata"), "steps": steps })
}

/// The step kind of a protocol's terminals — the one a death completes
/// as its own consequence.
const OUTCOME: &str = "outcome";

/// The `after_hours` arg as a non-negative bound. Unlike the death
/// rule's `hours`, zero is legal and means "release as soon as the
/// death is on the record" — an authoring choice this handler will
/// honour rather than refuse, because the separation of the two facts
/// is the RULE's argument to make, not this shape's. Negative or
/// unparseable is permanent: no redelivery fixes a typo.
fn after_hours(args: &[(String, Value)]) -> Result<f64, HandlerError> {
    let raw = arg_string(args, "after_hours")?;
    match raw.trim().parse::<f64>() {
        Ok(h) if h.is_finite() && h >= 0.0 => Ok(h),
        _ => Err(HandlerError::Permanent(format!(
            "after_hours must be a non-negative number of hours, got {raw:?}"
        ))),
    }
}

/// The metadata merge that takes the dead run's edge OFF a claimed
/// step and records why, in one server-side write.
///
/// The edge is removed rather than left standing because a stale one is
/// actively wrong downstream: `agent-run-delivers-when-its-step-is-done`
/// follows it, and a step completed later would try to deliver onto a
/// run that is closed and dead. `boss dispatch` writes the new run's id
/// at the next claim, so nothing needs it in the meantime.
///
/// IT IS AN EXPLICIT `null` THROUGH THE MERGE DOOR, and that is the
/// whole of backlog ce3a4b16. Until 2026-09-22 this was one PUT whose
/// `metadata` simply left the key out — which reads as a clear and is
/// not one: from b91a2103 the step PUT CARRIED `agent_run` forward
/// whenever a body omitted it, and since e39a9d2a it refuses any
/// metadata body outright (`crates/core/boss-jobs/src/http/steps.rs`,
/// pinned by `a_step_put_carrying_metadata_is_refused.rs`). Under the
/// carry, the release believed it cleared the edge and did not, and the
/// reclaimed step went back to `ready` still naming the run that
/// abandoned it. `PATCH .../steps/{id}/metadata` is the only door that
/// DELETES a key, and only for a key given as `null`.
///
/// The evidence rides the same merge, so the clear is never recorded
/// without its reason — and, because the merge happens inside one
/// adapter transaction, a concurrent writer's other keys survive it,
/// which the old read-spread-PUT could not promise.
pub(crate) fn release_patch(
    link: &str,
    evidence_key: &str,
    evidence: serde_json::Value,
) -> serde_json::Value {
    json!({
        link: serde_json::Value::Null,
        evidence_key: evidence,
    })
}

/// The body that puts the claim back where it came from: `ready`,
/// nobody's.
///
/// It carries NO `metadata` at all. The PUT is an overlay — a field
/// absent from the body is left as stored — so the merge above is the
/// step's metadata by the time this lands, and a `metadata` key here
/// would replace it wholesale with a client-side copy.
pub(crate) fn release_put() -> serde_json::Value {
    json!({
        "status": WAITING,
        "assignee_id": serde_json::Value::Null,
    })
}

#[async_trait]
impl Handler for JobsReclaimAbandonedStep {
    fn name(&self) -> &'static str {
        "jobs.reclaim_abandoned_step"
    }

    async fn invoke(
        &self,
        args: &[(String, Value)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let run_kind = arg_string(args, "run_kind")?;
        let run_step = arg_string(args, "run_step")?;
        let dead_result = arg_string(args, "dead_result")?;
        let link = arg_string(args, "link")?;
        let bound = after_hours(args)?;
        let evidence_key = match arg(args, "evidence_key") {
            Some(Value::String(s)) if !s.is_empty() => s.as_str(),
            _ => DEFAULT_EVIDENCE_KEY,
        };
        let carry = match arg(args, "carry") {
            Some(Value::String(s)) if !s.is_empty() => Some(s.as_str()),
            _ => None,
        };
        let carry_run = match arg(args, "carry_run") {
            Some(Value::String(s)) if !s.is_empty() => Some(s.as_str()),
            _ => None,
        };
        let carry_step_bounded = match arg(args, "carry_step_bounded") {
            Some(Value::String(s)) if !s.is_empty() => Some(s.as_str()),
            _ => None,
        };

        let now = ctx
            .event_payload
            .get(TICK_AT)
            .and_then(|v| v.as_str())
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.with_timezone(&Utc))
            .ok_or_else(|| {
                HandlerError::Permanent(format!(
                    "the firing carries no `{TICK_AT}` — jobs.reclaim_abandoned_step judges \
                     hours and needs a sub-day cadence (hourly, every-<n>-minutes)"
                ))
            })?;

        // The open board, every kind: a claimed step lives on an open
        // packet whatever the packet is for, and the run kind is what
        // narrows the FOLLOW, not the scan.
        let board = open_jobs(&self.client, self.base(), None, &ctx.rule_name).await?;
        for job in &board {
            let job_id = job.get("id").and_then(|v| v.as_str()).unwrap_or("");
            // The population is the one `waiting_step` selects from
            // one door over (`boss dispatch --next`), with the status
            // flipped: a step carrying the agent block's model key,
            // CLAIMED rather than waiting. Selecting on the same fact
            // the inbox does keeps a person's claimed task out of this
            // rule's sight entirely — a human claim is not abandoned
            // work, and warning about one every hour would be a check
            // nobody reads.
            let claimed: Vec<&serde_json::Value> = job
                .get("steps")
                .and_then(|s| s.as_array())
                .into_iter()
                .flatten()
                .filter(|s| s.get("status").and_then(|v| v.as_str()) == Some(CLAIMED))
                .filter(|s| {
                    s.pointer(&format!("/metadata/{}", boss_jobs::agent_spec::MODEL_KEY))
                        .is_some()
                })
                .collect();
            for step in claimed {
                let Some(step_id) = step.get("id").and_then(|v| v.as_str()) else {
                    continue;
                };
                // GUARD 1 AND 2. The edge, or nothing: a claimed step
                // that does not name its run is one this rule cannot
                // judge, and it says so rather than falling back on the
                // step's own stillness — which is exactly the inference
                // that would race a live executor.
                let Some(run_id) = step
                    .pointer(&format!("/metadata/{link}"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    tracing::warn!(
                        rule = %ctx.rule_name,
                        packet = %job_id,
                        step = %step_id,
                        "agent-workable and claimed, with no `{link}` edge — nothing \
                         names its executor, so nothing here can tell abandoned from \
                         busy; left alone (claimed before dd6d44b7? a hand's work)"
                    );
                    continue;
                };
                if let Some(why) = unusable_link(run_id) {
                    tracing::warn!(
                        rule = %ctx.rule_name,
                        packet = %job_id,
                        step = %step_id,
                        "`{link}` on this claimed step: {why}"
                    );
                    continue;
                }
                let run = get_json(
                    &self.client,
                    &format!("{}/api/jobs/{run_id}", self.base()),
                    &ctx.rule_name,
                )
                .await?;
                // A body with no row is a bad answer, not "a run of
                // another kind" to pass over (backlog f2eac973).
                let run = row_or_refuse(run, &format!("GET /api/jobs/{run_id}"))
                    .map_err(HandlerError::Downstream)?;
                let run = &run;
                // A run of another kind under this key is not this
                // rule's business (the gate stamps `agent_run` on a
                // gate-run too, under the same spelling).
                if run.get("kind").and_then(|v| v.as_str()) != Some(run_kind) {
                    continue;
                }
                let died_at = match run_verdict(run, run_step, dead_result, evidence_key) {
                    RunVerdict::Dead { at } => at,
                    RunVerdict::Holds { why } => {
                        tracing::debug!(
                            rule = %ctx.rule_name,
                            packet = %job_id,
                            step = %step_id,
                            run = %run_id,
                            "held: {why}"
                        );
                        continue;
                    }
                };
                // GUARD 3. The second bound, measured from the death —
                // the window in which the record says DEAD and the step
                // is still held, so the release is readable before it
                // happens.
                let since_death = (now - died_at).num_seconds() as f64 / 3600.0;
                if since_death < bound {
                    continue;
                }
                // GUARD 5. A NEWER OPEN RUN HOLDS THE STEP (backlog
                // dd49f300; the window ac42dad9 found). The edge is the
                // step's word on who runs it, and a re-dispatch writes it
                // only after filing its run — so a live run the board
                // shows naming this packet and step outranks an edge
                // that still names the ended one.
                let slug = step.get("spec_slug").and_then(|v| v.as_str());
                if let Some(newer) = newer_open_run(&board, run_kind, run_id, job_id, slug) {
                    tracing::warn!(
                        rule = %ctx.rule_name,
                        packet = %job_id,
                        step = %step_id,
                        run = %run_id,
                        "its edge names a run that ended, and open run {newer} names this \
                         step — a newer run is working it; left alone"
                    );
                    continue;
                }
                // GUARD 6. THE VERDICT IS THE FRESH READ'S. The board
                // filtered; the step is read again whole and must still
                // be the claim it showed before anything is written.
                let fresh = get_json(
                    &self.client,
                    &format!("{}/api/jobs/{job_id}", self.base()),
                    &ctx.rule_name,
                )
                .await?;
                let fresh = row_or_refuse(fresh, &format!("GET /api/jobs/{job_id}"))
                    .map_err(HandlerError::Downstream)?;
                let holder = step.get("assignee_id").and_then(|v| v.as_str());
                if let Some(why) = moved_since_judged(&fresh, step_id, run_id, holder) {
                    tracing::warn!(
                        rule = %ctx.rule_name,
                        packet = %job_id,
                        step = %step_id,
                        run = %run_id,
                        "the claim moved since the board was read ({why}); left alone"
                    );
                    continue;
                }
                let mut fields = json!({
                    "from_run": run_id,
                    "from_actor": run.pointer("/metadata/agent"),
                    "ended": dead_result,
                    "died_at": died_at.to_rfc3339(),
                    "since_death_hours": (since_death * 100.0).round() / 100.0,
                    "after_hours": bound,
                    "at": now.to_rfc3339(),
                    "rule": ctx.rule_name,
                });
                if let Some(key) = carry_run {
                    fields[key] = carried_from_run(run, key);
                }
                if let Some(key) = carry_step_bounded {
                    fields[key] = carried_from_step_bounded(run, run_step, key);
                }
                let step_url = format!("{}/api/jobs/{job_id}/steps/{step_id}", self.base());
                // THE EDGE COMES OFF FIRST, while the step is still
                // `active` (ce3a4b16). For the window between these two
                // writes nothing can claim the step, so nothing can
                // observe it free and still named. The other order
                // would publish a `ready` step naming a dead run, and a
                // claim landing in that window would have ITS fresh
                // edge nulled by the write that followed.
                write_json(
                    &self.client,
                    reqwest::Method::PATCH,
                    &format!("{step_url}/metadata"),
                    &release_patch(
                        link,
                        evidence_key,
                        release_evidence(run, run_step, carry, fields),
                    ),
                    &ctx.rule_name,
                )
                .await?;
                write_json(
                    &self.client,
                    reqwest::Method::PUT,
                    &step_url,
                    &release_put(),
                    &ctx.rule_name,
                )
                .await?;
                tracing::info!(
                    rule = %ctx.rule_name,
                    packet = %job_id,
                    step = %step_id,
                    run = %run_id,
                    "run died {since_death:.1}h ago, past the {bound}h bound — step released \
                     to `{WAITING}`, unassigned"
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, extract::Path, extract::Query, routing::get};
    use std::collections::HashMap;
    use std::sync::Mutex;

    const PACKET: &str = "11111111-1111-1111-1111-111111111111";
    const OTHER: &str = "22222222-2222-2222-2222-222222222222";
    const DEAD_RUN: &str = "aaaaaaaa-1111-4111-8111-111111111111";
    const LIVE_RUN: &str = "bbbbbbbb-2222-4222-8222-222222222222";

    fn ctx(payload: serde_json::Value) -> InvocationContext {
        InvocationContext {
            event_timestamp: None,
            rule_name: "an-abandoned-step-is-reclaimed-when-its-run-died".into(),
            triggering_event_id: "tick-1".into(),
            triggering_topic: "schedule".into(),
            event_payload: payload,
        }
    }

    fn args() -> Vec<(String, Value)> {
        vec![
            ("run_kind".to_string(), Value::String("agent-run".into())),
            ("run_step".to_string(), Value::String("building".into())),
            ("dead_result".to_string(), Value::String("died".into())),
            ("link".to_string(), Value::String("agent_run".into())),
            ("after_hours".to_string(), Value::String("2".into())),
        ]
    }

    /// The tick the schedule runner emits for a sub-day cadence.
    fn tick(at: &str) -> serde_json::Value {
        json!({ "_day": &at[..10], "_at": at })
    }

    /// A packet whose `build` step is CLAIMED, carrying the run edge
    /// `boss dispatch` writes at the claim (dd6d44b7).
    fn packet(id: &str, edge: Option<&str>) -> serde_json::Value {
        let mut metadata = json!({ "authority_role": "platform-admin", "agent_model": "opus" });
        if let Some(run) = edge {
            metadata["agent_run"] = json!(run);
        }
        json!({
            "id": id,
            "kind": "backlog-item",
            "status": "open",
            "metadata": { "area": "agent-runs" },
            "steps": [
                { "id": format!("{id}-triage"), "spec_slug": "triage", "status": "completed",
                  "completed_at": "2026-09-19T10:00:00Z", "metadata": {} },
                { "id": format!("{id}-build"), "spec_slug": "build", "status": "active",
                  "assignee_id": "claude@algedonic.dev", "metadata": metadata },
            ],
        })
    }

    /// An `agent-run` whose `building` ended `result` at `at`.
    fn run(id: &str, result: &str, at: Option<&str>) -> serde_json::Value {
        json!({
            "id": id,
            "kind": "agent-run",
            "status": "closed",
            "metadata": { "packet": PACKET, "step": "build", "agent": "claude@algedonic.dev" },
            "steps": [
                { "id": format!("{id}-briefed"), "spec_slug": "briefed", "status": "completed",
                  "completed_at": "2026-09-19T10:00:00Z", "metadata": {} },
                { "id": format!("{id}-building"), "spec_slug": "building", "status": "completed",
                  "completed_at": at,
                  "metadata": { "result": result, "aged_out": { "at": at, "bound_hours": 4.0 } } },
            ],
        })
    }

    /// An `agent-run` still building — a slow executor.
    fn running(id: &str) -> serde_json::Value {
        json!({
            "id": id,
            "kind": "agent-run",
            "status": "open",
            "metadata": { "packet": OTHER, "step": "build", "agent": "claude@algedonic.dev" },
            "steps": [
                { "id": format!("{id}-briefed"), "spec_slug": "briefed", "status": "completed",
                  "completed_at": "2026-09-19T14:00:00Z", "metadata": {} },
                { "id": format!("{id}-building"), "spec_slug": "building", "status": "ready",
                  "metadata": {} },
            ],
        })
    }

    /// Every write the handler makes, as (method, job id, step id, body).
    /// The METHOD is recorded because which door a release uses is the
    /// whole subject of ce3a4b16: the same body through a PUT and
    /// through the merge door do not have the same effect.
    type Writes = Arc<Mutex<Vec<(String, String, String, serde_json::Value)>>>;

    /// A jobs API that answers the way the real one does on the two
    /// doors this handler writes through — because the bug this test
    /// module missed for a release was in the SERVER'S reading of the
    /// body, not in the body (backlog ce3a4b16). Modelled here:
    ///
    /// - **PUT `/steps/{id}` is an OVERLAY**, not a replacement of the
    ///   row: a key absent from the body leaves the stored field alone
    ///   (`crates/core/boss-jobs/src/http/steps.rs`).
    /// - **AND IT REFUSES ANY `metadata` BODY** (e39a9d2a, pinned by
    ///   `crates/core/boss-jobs/tests/a_step_put_carrying_metadata_is_refused.rs`;
    ///   until then it carried `agent_run` forward on omission,
    ///   b91a2103), so a PUT can never DELETE the edge.
    /// - **PATCH `/steps/{id}/metadata` merges top-level keys, and a
    ///   `null` REMOVES one** — the only door that clears the edge.
    async fn mock_jobs(jobs: Vec<serde_json::Value>) -> (String, Writes) {
        let writes: Writes = Arc::new(Mutex::new(Vec::new()));
        let by_id: Arc<Mutex<HashMap<String, serde_json::Value>>> = Arc::new(Mutex::new(
            jobs.into_iter()
                .map(|j| (j["id"].as_str().unwrap_or_default().to_string(), j))
                .collect(),
        ));
        let list_jobs = by_id.clone();
        let one_job = by_id.clone();
        let put_jobs = by_id.clone();
        let patch_jobs = by_id.clone();
        let put_log = writes.clone();
        let patch_log = writes.clone();
        let app = Router::new()
            .route(
                "/api/jobs",
                get(move |Query(q): Query<HashMap<String, String>>| {
                    let by_id = list_jobs.clone();
                    async move {
                        let rows: Vec<serde_json::Value> = by_id
                            .lock()
                            .unwrap()
                            .values()
                            .filter(|j| {
                                q.get("kind").is_none_or(|k| j["kind"] == json!(k))
                                    && q.get("status").is_none_or(|s| j["status"] == json!(s))
                            })
                            .cloned()
                            .collect();
                        Json(json!({ "data": rows, "total": rows.len() }))
                    }
                }),
            )
            .route(
                "/api/jobs/{id}",
                get(move |Path(id): Path<String>| {
                    let by_id = one_job.clone();
                    async move {
                        let row = by_id.lock().unwrap().get(&id).cloned();
                        match row {
                            Some(j) => Json(j).into_response(),
                            None => {
                                (axum::http::StatusCode::NOT_FOUND, "no such job").into_response()
                            }
                        }
                    }
                }),
            )
            .route(
                "/api/jobs/{id}/steps/{step_id}",
                axum::routing::put(
                    move |Path((id, step_id)): Path<(String, String)>,
                          Json(body): Json<serde_json::Value>| {
                        let writes = put_log.clone();
                        let by_id = put_jobs.clone();
                        async move {
                            writes.lock().unwrap().push((
                                "PUT".to_string(),
                                id.clone(),
                                step_id.clone(),
                                body.clone(),
                            ));
                            if let Some(job) = by_id.lock().unwrap().get_mut(&id)
                                && let Some(steps) =
                                    job.get_mut("steps").and_then(|s| s.as_array_mut())
                            {
                                for step in steps.iter_mut() {
                                    if step["id"] != json!(step_id) {
                                        continue;
                                    }
                                    // The server's own rule, called rather
                                    // than retyped (CLAUDE.md §9a).
                                    if boss_jobs::step_metadata_write::put_carries_metadata(&body) {
                                        return (
                                            axum::http::StatusCode::CONFLICT,
                                            boss_jobs::step_metadata_write::METADATA_BODY_HINT,
                                        )
                                            .into_response();
                                    }
                                    for field in ["status", "assignee_id"] {
                                        if let Some(v) = body.get(field) {
                                            step[field] = v.clone();
                                        }
                                    }
                                    if let Some(sent) = body.get("metadata") {
                                        step["metadata"] = sent.clone();
                                    }
                                }
                            }
                            Json(json!({ "ok": true })).into_response()
                        }
                    },
                ),
            )
            .route(
                "/api/jobs/{id}/steps/{step_id}/metadata",
                axum::routing::patch(
                    move |Path((id, step_id)): Path<(String, String)>,
                          Json(body): Json<serde_json::Value>| {
                        let writes = patch_log.clone();
                        let by_id = patch_jobs.clone();
                        async move {
                            writes.lock().unwrap().push((
                                "PATCH".to_string(),
                                id.clone(),
                                step_id.clone(),
                                body.clone(),
                            ));
                            if let Some(job) = by_id.lock().unwrap().get_mut(&id)
                                && let Some(steps) =
                                    job.get_mut("steps").and_then(|s| s.as_array_mut())
                            {
                                for step in steps.iter_mut() {
                                    if step["id"] != json!(step_id) {
                                        continue;
                                    }
                                    if !step["metadata"].is_object() {
                                        step["metadata"] = json!({});
                                    }
                                    let Some(obj) = step["metadata"].as_object_mut() else {
                                        continue;
                                    };
                                    for (k, v) in body.as_object().into_iter().flatten() {
                                        if v.is_null() {
                                            obj.remove(k);
                                        } else {
                                            obj.insert(k.clone(), v.clone());
                                        }
                                    }
                                }
                            }
                            Json(json!({ "ok": true }))
                        }
                    },
                ),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}"), writes)
    }

    use axum::response::IntoResponse;

    /// THE OBLIGATION. A step whose named run died three hours ago is
    /// released — `ready`, nobody's, the dead edge gone, the evidence
    /// naming the run it was taken from — and the same tick leaves
    /// alone a step whose run is still building. A second tick writes
    /// nothing more.
    #[tokio::test]
    async fn a_step_held_by_a_dead_run_is_released_and_a_live_ones_is_not() {
        let (base, puts) = mock_jobs(vec![
            packet(PACKET, Some(DEAD_RUN)),
            packet(OTHER, Some(LIVE_RUN)),
            run(DEAD_RUN, "died", Some("2026-09-19T12:00:00Z")),
            running(LIVE_RUN),
        ])
        .await;
        let h = JobsReclaimAbandonedStep::with_client(crate::handlers::common::api_client(), &base);
        h.invoke(&args(), &ctx(tick("2026-09-19T15:00:00Z")))
            .await
            .expect("the tick runs");

        let written = puts.lock().unwrap().clone();
        assert_eq!(
            written.len(),
            2,
            "one step released, through the two doors a release needs: {written:?}"
        );
        for (_, job, step, _) in &written {
            assert_eq!(job, PACKET);
            assert_eq!(step, &format!("{PACKET}-build"));
        }

        // THE STEP AS THE SERVER NOW HOLDS IT, not the bodies that were
        // sent (ce3a4b16). Every body this handler sent read correctly
        // while the edge stayed standing, because a PUT that OMITS
        // `agent_run` carries it forward — so the request is not the
        // fact, and this test asks the row.
        let step = stored_step(&base, PACKET, &format!("{PACKET}-build")).await;
        assert_eq!(step["status"], "ready");
        assert_eq!(step["assignee_id"], serde_json::Value::Null);
        assert!(
            step["metadata"].get("agent_run").is_none(),
            "the dead run's edge is gone from the STORED step, or the \
             delivery rule would later deliver onto a closed run: {step}"
        );
        assert_eq!(
            step["metadata"]["agent_model"], "opus",
            "what made the step claimable is its record and is kept"
        );
        assert_eq!(step["metadata"]["reclaimed"]["from_run"], DEAD_RUN);
        assert_eq!(
            step["metadata"]["reclaimed"]["from_actor"],
            "claude@algedonic.dev"
        );
        assert_eq!(
            step["metadata"]["reclaimed"]["died_at"],
            "2026-09-19T12:00:00+00:00"
        );
        assert_eq!(step["metadata"]["reclaimed"]["since_death_hours"], 3.0);
        assert_eq!(step["metadata"]["reclaimed"]["after_hours"], 2.0);
        assert_eq!(
            step["metadata"]["reclaimed"]["rule"],
            "an-abandoned-step-is-reclaimed-when-its-run-died"
        );

        h.invoke(&args(), &ctx(tick("2026-09-19T16:00:00Z")))
            .await
            .expect("the next tick runs");
        assert_eq!(
            puts.lock().unwrap().len(),
            2,
            "a released step is `ready`, not `active` — nothing is written twice"
        );
    }

    /// THE DOOR IS THE FIX (backlog ce3a4b16). The release used to
    /// build one PUT whose `metadata` simply left `agent_run` out, and
    /// every assertion about that body passed — but omission is how a
    /// caller says LEAVE IT ALONE, and from b91a2103 the server read it
    /// that way and carried the edge forward (since e39a9d2a it refuses
    /// the body outright). So the reclaimed step
    /// went back to `ready` still naming the run that abandoned it, and
    /// `agent-run-delivers-when-its-step-is-done` would follow that
    /// edge onto a closed, dead run.
    ///
    /// The clear is therefore an explicit `null` through the merge
    /// door, which is the only write that DELETES a key — and it goes
    /// FIRST, while the step is still `active`: for the window between
    /// the two writes nothing can claim the step, whereas releasing it
    /// to `ready` first would publish a step naming a dead run and let
    /// a fresh claim's edge be nulled by the write that followed.
    #[tokio::test]
    async fn the_edge_is_cleared_through_the_merge_door_and_never_by_omission() {
        let (base, puts) = mock_jobs(vec![
            packet(PACKET, Some(DEAD_RUN)),
            run(DEAD_RUN, "died", Some("2026-09-19T12:00:00Z")),
        ])
        .await;
        let h = JobsReclaimAbandonedStep::with_client(crate::handlers::common::api_client(), &base);
        h.invoke(&args(), &ctx(tick("2026-09-19T15:00:00Z")))
            .await
            .expect("the tick runs");

        let written = puts.lock().unwrap().clone();
        let methods: Vec<&str> = written.iter().map(|(m, ..)| m.as_str()).collect();
        assert_eq!(
            methods,
            vec!["PATCH", "PUT"],
            "the edge is cleared through the merge door BEFORE the step \
             is freed, so no claim can land between them: {written:?}"
        );
        assert_eq!(
            written[0].3["agent_run"],
            serde_json::Value::Null,
            "an explicit null is what deletes a key; omitting it does not"
        );
        assert_eq!(
            written[0].3["reclaimed"]["from_run"], DEAD_RUN,
            "the evidence rides the same merge, so the clear is never \
             recorded without its reason"
        );
        assert!(
            written[1].3.get("metadata").is_none(),
            "the PUT moves status and assignee only — a `metadata` key \
             on it would replace the merge it just made: {:?}",
            written[1].3
        );
    }

    /// One step as the mock server now holds it — the release is judged
    /// on the row, never on the request (ce3a4b16).
    async fn stored_step(base: &str, job: &str, step_id: &str) -> serde_json::Value {
        let job: serde_json::Value = reqwest::get(format!("{base}/api/jobs/{job}"))
            .await
            .expect("the packet reads back")
            .json()
            .await
            .expect("the packet is JSON");
        job["steps"]
            .as_array()
            .expect("the packet has steps")
            .iter()
            .find(|s| s["id"] == json!(step_id))
            .cloned()
            .expect("the released step is on the packet")
    }

    /// THE SECOND BOUND IS THE READABLE WINDOW. A run dead for one hour
    /// under a two-hour bound holds its step: for that window the
    /// record says DEAD and the step is still claimed, which is the
    /// state an operator can read before anything moves.
    #[tokio::test]
    async fn a_freshly_dead_run_still_holds_its_step() {
        let (base, puts) = mock_jobs(vec![
            packet(PACKET, Some(DEAD_RUN)),
            run(DEAD_RUN, "died", Some("2026-09-19T14:00:00Z")),
        ])
        .await;
        let h = JobsReclaimAbandonedStep::with_client(crate::handlers::common::api_client(), &base);
        h.invoke(&args(), &ctx(tick("2026-09-19T15:00:00Z")))
            .await
            .expect("the tick runs");
        assert!(
            puts.lock().unwrap().is_empty(),
            "one hour dead under a two-hour bound is not free"
        );
    }

    /// A step a PERSON claimed is not this rule's business at all: no
    /// agent block, so it is not in the population the inbox hands out
    /// and not a candidate here. Without this the handler would warn
    /// about every human claim on the board, once an hour, forever.
    #[tokio::test]
    async fn a_step_with_no_agent_block_is_not_a_candidate() {
        let mut human = packet(PACKET, None);
        human["steps"][1]["metadata"]
            .as_object_mut()
            .unwrap()
            .remove("agent_model");
        let (base, puts) = mock_jobs(vec![human]).await;
        let h = JobsReclaimAbandonedStep::with_client(crate::handlers::common::api_client(), &base);
        h.invoke(&args(), &ctx(tick("2026-09-19T15:00:00Z")))
            .await
            .expect("the tick runs");
        assert!(puts.lock().unwrap().is_empty());
    }

    /// GUARD 2: a claimed step that does not NAME its run is left
    /// alone. This is the whole difference between a reclaim and a
    /// guess — the step's own stillness says nothing about whether
    /// anyone is building.
    #[tokio::test]
    async fn a_claimed_step_with_no_run_edge_is_left_alone() {
        let (base, puts) = mock_jobs(vec![
            packet(PACKET, None),
            run(DEAD_RUN, "died", Some("2026-09-19T10:00:00Z")),
        ])
        .await;
        let h = JobsReclaimAbandonedStep::with_client(crate::handlers::common::api_client(), &base);
        h.invoke(&args(), &ctx(tick("2026-09-19T15:00:00Z")))
            .await
            .expect("the tick runs");
        assert!(puts.lock().unwrap().is_empty());
    }

    /// A RED GATE RETURNS ITS BUILD TO ITS STATION WITH THE RED ATTACHED
    /// (backlog 2b927025, design d32b58b7 step 3). The red rule completes
    /// a handed run's `verdict` as `refused` and stamps the gate-run under
    /// `gate_run`; the rule reading that ending with `carry = gate_run`
    /// frees the item's build at once (`after_hours = 0`), and the freed
    /// step carries the gate-run, which the next builder's brief prints.
    /// Measured 2026-11-17: six such repairs were dispatched by hand, the
    /// step held by the coordinator in the meantime. A run whose verdict
    /// ended any other way, and one with no `carry`, are untouched by it.
    #[tokio::test]
    async fn a_red_gates_build_returns_to_its_station_carrying_the_gate_run() {
        let mut red = run(DEAD_RUN, "handed", Some("2026-11-17T10:00:00Z"));
        red["steps"]
            .as_array_mut()
            .expect("the run has steps")
            .push(json!({
                "id": format!("{DEAD_RUN}-verdict"), "spec_slug": "verdict",
                "status": "completed", "completed_at": "2026-11-17T10:20:00Z",
                "metadata": { "result": "refused",
                    "gate_run": { "id": "9a7e0000-0000-4000-8000-000000000000",
                                  "branch": "fix/x", "outcome": "failed" } } }));
        let (base, writes) = mock_jobs(vec![packet(PACKET, Some(DEAD_RUN)), red]).await;
        let h = JobsReclaimAbandonedStep::with_client(crate::handlers::common::api_client(), &base);
        let args = vec![
            ("run_kind".to_string(), Value::String("agent-run".into())),
            ("run_step".to_string(), Value::String("verdict".into())),
            ("dead_result".to_string(), Value::String("refused".into())),
            ("link".to_string(), Value::String("agent_run".into())),
            ("after_hours".to_string(), Value::String("0".into())),
            (
                "evidence_key".to_string(),
                Value::String("returned_for_red".into()),
            ),
            ("carry".to_string(), Value::String("gate_run".into())),
        ];
        h.invoke(&args, &ctx(tick("2026-11-17T10:30:00Z")))
            .await
            .expect("the tick runs");

        let step = stored_step(&base, PACKET, &format!("{PACKET}-build")).await;
        assert_eq!(step["status"], "ready", "{step}");
        assert_eq!(step["assignee_id"], serde_json::Value::Null);
        assert!(step["metadata"].get("agent_run").is_none(), "{step}");
        let note = &step["metadata"]["returned_for_red"];
        assert_eq!(note["from_run"], DEAD_RUN, "{note}");
        assert_eq!(
            note["gate_run"]["id"], "9a7e0000-0000-4000-8000-000000000000",
            "the red gate-run rides on the freed step, named as the dock red's \
             return names it (backlog 65d7de09): {note}"
        );
        assert_eq!(note["gate_run"]["branch"], "fix/x", "{note}");

        // A second tick finds the step ready, not claimed: nothing more.
        let before = writes.lock().unwrap().len();
        h.invoke(&args, &ctx(tick("2026-11-17T10:45:00Z")))
            .await
            .expect("the tick runs");
        assert_eq!(writes.lock().unwrap().len(), before, "written once");
    }

    /// The refused return as SHIPPED: its args read out of its own rule
    /// file, so the test runs the rule, not a copy typed beside it.
    const REFUSED_RULE: &str = "a-refused-run-returns-its-step-to-its-station";

    fn shipped_args(rule: &str) -> Vec<(String, Value)> {
        let dir = boss_testing::dispatcher_rules_dir();
        let raw = boss_dispatcher::rules::registry::parse_raw_path(&dir)
            .unwrap_or_else(|e| panic!("parse {}: {e}", dir.display()));
        let found = raw
            .rules
            .iter()
            .find(|r| r.name == rule)
            .unwrap_or_else(|| panic!("{rule} is in the shipped registry"));
        found
            .do_steps
            .first()
            .unwrap_or_else(|| panic!("{rule} declares a do step"))
            .args
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.trim_matches('"').to_string())))
            .collect()
    }

    /// What run 2a3f2c61 said when it stopped (c4ab4e11), in its shape.
    const REFUSAL: &str = "Drafting station implementation stopped at the current \
        registry contract. Slug-only matching would drop the stated kind boundary. \
        No edit, gate, car, registry change or dispatch automation.";

    /// An `agent-run` in the live shape of 2a3f2c61 (2026-11-26): its
    /// `building` completed `refused` by `boss dispatch --report`, the
    /// report on the packet, and the `refused` OUTCOME completed by rule
    /// a second later — which is the run's own terminal, not movement.
    fn refused_run(id: &str) -> serde_json::Value {
        let mut r = run(id, "refused", Some("2026-11-26T23:47:11Z"));
        r["metadata"]["agent"] = json!("agent-codex");
        r["metadata"]["report"] = json!(REFUSAL);
        r["metadata"]["outcome"] = json!("refused");
        r["steps"][1]["metadata"] = json!({ "result": "refused" });
        r["steps"]
            .as_array_mut()
            .expect("the run has steps")
            .push(json!({
                "id": format!("{id}-refused"), "spec_slug": "refused", "kind": "outcome",
                "status": "completed", "completed_at": "2026-11-26T23:47:12Z",
                "completed_by": "automation:rule:complete-marker-on-step-ready",
                "metadata": { "aborted_from": [], "outcome_kind": "aborted" } }));
        r
    }

    /// The item's `build` as c4ab4e11's stood: ACTIVE on the claimant,
    /// the edge naming the refused run, the agent block that made it
    /// pullable still on it.
    fn claimed_build(id: &str, run: &str) -> serde_json::Value {
        let mut item = packet(id, Some(run));
        item["steps"][1]["assignee_id"] = json!("agent-codex");
        item["steps"][1]["metadata"] = json!({
            "agent_run": run,
            "agent_profile": "builder",
            "agent_model": "opus-5-5",
            "agent_budget_usd": 2.0,
            "agent_effort": "medium",
            "authority_role": "platform-admin",
            "completion_contract": "item-awaits-its-car-v1",
        });
        item
    }

    /// THE WHOLE SEQUENCE (backlog dd49f300, twin 5224e3f2). A run
    /// reports `refused`; the shipped rule's next tick finds its step
    /// still claimed and gives it back — `ready`, nobody's, the edge
    /// gone, the run and its REASON on the step — and the pull's own
    /// filter then offers it to the next seat. Before this rule the step
    /// stood active under agent-codex for five hours, out of every pull.
    #[tokio::test]
    async fn a_refused_runs_step_is_ready_nobodys_and_the_next_pull_offers_it() {
        const RUN: &str = DEAD_RUN;
        let (base, writes) = mock_jobs(vec![claimed_build(PACKET, RUN), refused_run(RUN)]).await;
        let h = JobsReclaimAbandonedStep::with_client(crate::handlers::common::api_client(), &base);
        let args = shipped_args(REFUSED_RULE);
        h.invoke(&args, &ctx(tick("2026-11-27T00:00:00Z")))
            .await
            .expect("the tick runs");

        let step = stored_step(&base, PACKET, &format!("{PACKET}-build")).await;
        assert_eq!(step["status"], "ready", "{step}");
        assert_eq!(step["assignee_id"], serde_json::Value::Null, "{step}");
        assert!(step["metadata"].get("agent_run").is_none(), "{step}");
        let note = &step["metadata"]["returned_refused"];
        assert_eq!(note["from_run"], RUN, "{note}");
        assert_eq!(note["from_actor"], "agent-codex", "{note}");
        assert_eq!(
            note["report"], REFUSAL,
            "why the run stopped rides on the step it gave back: {note}"
        );

        // THE NEXT PULL OFFERS IT: ready, held by nobody, holding no
        // place in a pool's line, and admitted by the pull's own filter
        // for a seat that holds the step's role and runs its model.
        assert!(!boss_jobs::flow_resources::holds_its_place(
            &step["metadata"]
        ));
        let settings = boss_jobs::agent_spec::projected(&step["metadata"])
            .expect("the agent block that made it pullable is kept");
        let seat = boss_jobs::station_claim::PullExecutor {
            ids: vec!["agent-claude-b".into()],
            roles: vec!["platform-admin".into()],
            model: Some("opus-5-5".into()),
            model_class: Some("opus".into()),
        };
        assert_eq!(
            seat.refusal(
                &step["metadata"],
                step["assignee_id"].as_str(),
                &settings.model,
                &boss_jobs::step_executor::ExecutorDemand::parse("model:opus|sol"),
            ),
            None,
            "the next seat's pull takes it: {step}"
        );

        let before = writes.lock().unwrap().len();
        h.invoke(&args, &ctx(tick("2026-11-27T00:15:00Z")))
            .await
            .expect("the next tick runs");
        assert_eq!(writes.lock().unwrap().len(), before, "written once");
    }

    #[tokio::test]
    async fn a_refused_return_carries_bounded_worker_start_evidence_separately() {
        // Run c6a2a42a carried both a report and a worker-door refusal
        // under this key. The rule returned only the report.
        let receipt = json!({
            "why": "published worker controller exited exit status: 75:\ndev-build: REFUSED — [Errno 28] No space left on device\n",
            "by": "agent-codex",
        });
        let oversized = json!({ "why": "é".repeat(CARRY_RUN_MAX_CHARS), "by": "agent-codex" });
        for (observed, has_report) in [
            (Some(receipt), true),
            (Some(oversized.clone()), false),
            (Some(json!("legacy note of unknown shape")), false),
            (None, false),
        ] {
            let mut run = refused_run(DEAD_RUN);
            if !has_report {
                run["metadata"].as_object_mut().unwrap().remove("report");
            }
            if let Some(observed) = &observed {
                run["steps"][1]["metadata"]["returned_to_waiting"] = observed.clone();
            }
            let (base, _) = mock_jobs(vec![claimed_build(PACKET, DEAD_RUN), run]).await;
            let handler =
                JobsReclaimAbandonedStep::with_client(crate::handlers::common::api_client(), &base);
            handler
                .invoke(
                    &shipped_args(REFUSED_RULE),
                    &ctx(tick("2026-11-27T00:00:00Z")),
                )
                .await
                .expect("the tick runs");

            let step = stored_step(&base, PACKET, &format!("{PACKET}-build")).await;
            let note = &step["metadata"]["returned_refused"];
            assert_eq!(step["status"], "ready", "{step}");
            assert_eq!(note["from_run"], DEAD_RUN, "{note}");
            assert_eq!(
                note["report"].as_str(),
                has_report.then_some(REFUSAL),
                "{note}"
            );
            let carried = &note["returned_to_waiting"];
            if observed.as_ref() == Some(&oversized) {
                let words = oversized.to_string();
                assert_eq!(carried["chars"], words.chars().count(), "{carried}");
                assert_eq!(
                    carried["text"],
                    words.chars().take(CARRY_RUN_MAX_CHARS).collect::<String>(),
                    "{carried}"
                );
                assert_eq!(carried["truncated"], true, "{carried}");
                assert_eq!(carried["whole_on"], DEAD_RUN, "{carried}");
            } else {
                assert_eq!(
                    *carried,
                    observed.unwrap_or(serde_json::Value::Null),
                    "{note}"
                );
            }
        }
    }

    /// A NEWER OPEN RUN HOLDS THE STEP (ac42dad9's window). A re-dispatch
    /// files its run before it writes the step's edge, so for that
    /// window the edge still names the refused run while a live one is
    /// already working the step. The board shows the live run naming
    /// this packet and step; the step is left alone.
    #[tokio::test]
    async fn a_step_a_newer_open_run_names_is_not_released() {
        let mut newer = running(LIVE_RUN);
        newer["metadata"]["packet"] = json!(PACKET);
        let (base, writes) = mock_jobs(vec![
            claimed_build(PACKET, DEAD_RUN),
            refused_run(DEAD_RUN),
            newer,
        ])
        .await;
        let h = JobsReclaimAbandonedStep::with_client(crate::handlers::common::api_client(), &base);
        h.invoke(
            &shipped_args(REFUSED_RULE),
            &ctx(tick("2026-11-27T00:00:00Z")),
        )
        .await
        .expect("the tick runs");
        assert!(
            writes.lock().unwrap().is_empty(),
            "a live run on the step holds it: {:?}",
            writes.lock().unwrap()
        );
        let step = stored_step(&base, PACKET, &format!("{PACKET}-build")).await;
        assert_eq!(step["status"], "active", "{step}");
    }

    /// The board is a filter; the write is judged on a FRESH read. A
    /// step whose claim moved after the board was read — a new edge, a
    /// new holder, a status no longer `active` — is left alone.
    #[test]
    fn the_release_is_judged_on_a_fresh_read_of_the_step() {
        let step_id = format!("{PACKET}-build");
        let judged = claimed_build(PACKET, DEAD_RUN);
        assert_eq!(
            moved_since_judged(&judged, &step_id, DEAD_RUN, Some("agent-codex")),
            None
        );
        let mut redispatched = judged.clone();
        redispatched["steps"][1]["metadata"]["agent_run"] = json!(LIVE_RUN);
        assert!(
            moved_since_judged(&redispatched, &step_id, DEAD_RUN, Some("agent-codex")).is_some()
        );
        let mut reheld = judged.clone();
        reheld["steps"][1]["assignee_id"] = json!("agent-claude-b");
        assert!(moved_since_judged(&reheld, &step_id, DEAD_RUN, Some("agent-codex")).is_some());
        let mut released = judged.clone();
        released["steps"][1]["status"] = json!("ready");
        assert!(moved_since_judged(&released, &step_id, DEAD_RUN, Some("agent-codex")).is_some());
        assert!(moved_since_judged(&judged, "no-such-step", DEAD_RUN, None).is_some());
    }

    /// What a release copies off the RUN PACKET is bounded: a report is
    /// prose of any length, the step keeps a sentence of it and says
    /// where the rest is (builder rule 21.1).
    #[test]
    fn a_carried_run_key_is_bounded_and_names_where_the_rest_is() {
        let mut r = refused_run(DEAD_RUN);
        assert_eq!(carried_from_run(&r, "report"), json!(REFUSAL));
        assert_eq!(carried_from_run(&r, "absent"), serde_json::Value::Null);
        let long = "é".repeat(CARRY_RUN_MAX_CHARS + 10);
        r["metadata"]["report"] = json!(long);
        let carried = carried_from_run(&r, "report");
        let text = carried["text"].as_str().expect("a bounded text");
        assert_eq!(text.chars().count(), CARRY_RUN_MAX_CHARS);
        assert_eq!(carried["chars"], CARRY_RUN_MAX_CHARS + 10);
        assert_eq!(carried["truncated"], true);
        assert_eq!(carried["whole_on"], DEAD_RUN);
    }

    /// The evidence without a `carry` is the evidence as it was; with
    /// one the run does not hold, it says it looked.
    #[test]
    fn the_evidence_carries_only_what_the_rule_names() {
        let r = run(DEAD_RUN, "died", Some("2026-09-19T12:00:00Z"));
        let base = json!({ "from_run": DEAD_RUN });
        assert_eq!(
            release_evidence(&r, "building", None, base.clone()),
            base,
            "no carry, no new key"
        );
        assert_eq!(
            release_evidence(&r, "building", Some("gate_run"), base.clone())["gate_run"],
            serde_json::Value::Null
        );
        assert_eq!(
            release_evidence(&r, "building", Some("result"), base)["result"],
            "died"
        );
    }

    /// A run that ended some other way is not a death. `refused` is a
    /// hand's word, and the hand that writes it can release the step
    /// itself; a clock has no such excuse.
    #[tokio::test]
    async fn only_the_named_dead_result_frees_a_step() {
        for ending in ["refused", "gated", "delivered"] {
            let (base, puts) = mock_jobs(vec![
                packet(PACKET, Some(DEAD_RUN)),
                run(DEAD_RUN, ending, Some("2026-09-19T10:00:00Z")),
            ])
            .await;
            let h =
                JobsReclaimAbandonedStep::with_client(crate::handlers::common::api_client(), &base);
            h.invoke(&args(), &ctx(tick("2026-09-19T15:00:00Z")))
                .await
                .expect("the tick runs");
            assert!(puts.lock().unwrap().is_empty(), "{ending} freed a step");
        }
    }

    /// GUARD 1, the new fact doing its work: a step RE-DISPATCHED after
    /// its first run died carries the NEW run's id, so the old death
    /// frees nothing. Without the edge this case is indistinguishable
    /// from the abandoned one, and the release would take the step out
    /// from under a live executor.
    #[tokio::test]
    async fn a_redispatched_step_is_judged_against_its_current_run() {
        let (base, puts) = mock_jobs(vec![
            packet(PACKET, Some(LIVE_RUN)),
            run(DEAD_RUN, "died", Some("2026-09-19T10:00:00Z")),
            running(LIVE_RUN),
        ])
        .await;
        let h = JobsReclaimAbandonedStep::with_client(crate::handlers::common::api_client(), &base);
        h.invoke(&args(), &ctx(tick("2026-09-19T15:00:00Z")))
            .await
            .expect("the tick runs");
        assert!(puts.lock().unwrap().is_empty());
    }

    /// GUARD 4: a run that MOVED after it died is one somebody is
    /// attending — a late handback recorded by hand — and its step is
    /// not free, whatever the bound says.
    #[test]
    fn a_run_that_moved_after_its_death_holds_its_step() {
        let mut r = run(DEAD_RUN, "died", Some("2026-09-19T10:00:00Z"));
        assert!(matches!(
            run_verdict(&r, "building", "died", DEFAULT_EVIDENCE_KEY),
            RunVerdict::Dead { .. }
        ));
        r["steps"][0]["completed_at"] = json!("2026-09-19T13:00:00Z");
        let held = run_verdict(&r, "building", "died", DEFAULT_EVIDENCE_KEY);
        assert!(
            matches!(&held, RunVerdict::Holds { why } if why.contains("after it died")),
            "{held:?}"
        );
    }

    /// An `agent-run` in the shape a death leaves it LIVE, copied from
    /// run db18726d (2026-10-17): `building` completed `died`, then the
    /// run's own `died` OUTCOME completed 0.285 s later as the
    /// consequence of that death, the other terminals and `reported`
    /// skipped. The fixture above has no outcome steps at all, which is
    /// how GUARD 4 shipped reading this shape as movement (41229ba2).
    fn died_as_live(id: &str) -> serde_json::Value {
        let task = |slug: &str, status: &str, at: Option<&str>| {
            json!({ "id": format!("{id}-{slug}"), "spec_slug": slug, "kind": "task",
                    "status": status, "completed_at": at, "metadata": {} })
        };
        let outcome = |slug: &str, status: &str, at: Option<&str>| {
            json!({ "id": format!("{id}-{slug}"), "spec_slug": slug, "kind": "outcome",
                    "status": status, "completed_at": at, "metadata": {} })
        };
        let mut building = task("building", "completed", Some("2026-10-17T09:00:13.506620Z"));
        building["metadata"] = json!({ "result": "died" });
        json!({
            "id": id,
            "kind": "agent-run",
            "status": "closed",
            "metadata": { "packet": PACKET, "step": "build", "agent": "claude@algedonic.dev" },
            "steps": [
                { "id": format!("{id}-claimed"), "spec_slug": "claimed", "kind": "trigger",
                  "status": "completed", "completed_at": "2026-10-17T04:13:59.994706Z",
                  "metadata": {} },
                task("briefed", "completed", Some("2026-10-17T04:14:02.385080Z")),
                building,
                task("reported", "skipped", None),
                outcome("landed", "skipped", None),
                outcome("unreported", "skipped", None),
                outcome("refused", "skipped", None),
                outcome("died", "completed", Some("2026-10-17T09:00:13.791093Z")),
            ],
        })
    }

    /// THE OBSERVED SHAPE (backlog 41229ba2). The run's own `died`
    /// outcome closes a fraction of a second AFTER `building` is
    /// stamped `died` — it is the death's consequence, not somebody
    /// attending the run — so GUARD 4 must not read it as movement.
    /// Read as movement, it held EVERY died run's step forever: 21
    /// agent-codex claims sat six hours past their bound.
    #[test]
    fn a_runs_own_died_outcome_is_not_movement_after_its_death() {
        assert_eq!(
            run_verdict(
                &died_as_live(DEAD_RUN),
                "building",
                "died",
                DEFAULT_EVIDENCE_KEY
            ),
            RunVerdict::Dead {
                at: DateTime::parse_from_rfc3339("2026-10-17T09:00:13.506620Z")
                    .unwrap()
                    .with_timezone(&Utc)
            }
        );
    }

    /// GUARD 4 still holds for what it was written for: a TASK step
    /// completed after the death — a late `reported` handback — is
    /// somebody attending the run, outcome terminal or not.
    #[test]
    fn a_late_handback_after_the_death_still_holds_the_step() {
        let mut r = died_as_live(DEAD_RUN);
        r["steps"][3]["status"] = json!("completed");
        r["steps"][3]["completed_at"] = json!("2026-10-17T10:30:00Z");
        let held = run_verdict(&r, "building", "died", DEFAULT_EVIDENCE_KEY);
        assert!(
            matches!(&held, RunVerdict::Holds { why } if why.contains("after it died")),
            "{held:?}"
        );
    }

    /// The same live shape end to end: past the two-hour bound the
    /// tick releases the step the dead run held.
    #[tokio::test]
    async fn a_step_held_by_a_run_dead_in_the_live_shape_is_released_past_the_bound() {
        let (base, puts) =
            mock_jobs(vec![packet(PACKET, Some(DEAD_RUN)), died_as_live(DEAD_RUN)]).await;
        let h = JobsReclaimAbandonedStep::with_client(crate::handlers::common::api_client(), &base);
        h.invoke(&args(), &ctx(tick("2026-10-17T11:05:00Z")))
            .await
            .expect("the tick runs");
        let step = stored_step(&base, PACKET, &format!("{PACKET}-build")).await;
        assert_eq!(step["status"], "ready", "{:?}", puts.lock().unwrap());
        assert!(step["metadata"].get("agent_run").is_none(), "{step}");
        assert_eq!(step["metadata"]["reclaimed"]["from_run"], DEAD_RUN);
    }

    /// A death with no instant is a finding, not a licence to start the
    /// clock at now — which would free the step `after_hours` later on
    /// an age nobody measured.
    #[test]
    fn a_death_with_no_instant_holds_the_step() {
        let mut r = run(DEAD_RUN, "died", None);
        r["steps"][1]["metadata"]["aged_out"] = json!({ "bound_hours": 4.0 });
        let held = run_verdict(&r, "building", "died", DEFAULT_EVIDENCE_KEY);
        assert!(
            matches!(&held, RunVerdict::Holds { why } if why.contains("carries no instant")),
            "{held:?}"
        );
    }

    /// The death rule's own tick stands in for a row whose
    /// `completed_at` predates the column.
    #[test]
    fn the_death_instant_falls_back_to_the_rules_tick() {
        let mut r = run(DEAD_RUN, "died", None);
        r["steps"][1]["metadata"]["aged_out"] = json!({ "at": "2026-09-19T11:30:00Z" });
        assert_eq!(
            run_verdict(&r, "building", "died", DEFAULT_EVIDENCE_KEY),
            RunVerdict::Dead {
                at: DateTime::parse_from_rfc3339("2026-09-19T11:30:00Z")
                    .unwrap()
                    .with_timezone(&Utc)
            }
        );
    }

    /// A daily firing carries no `_at`; the handler refuses rather than
    /// reading a clock of its own, and says which cadence to use — the
    /// same contract `jobs.age_out_step` holds one level up.
    #[tokio::test]
    async fn a_firing_without_an_instant_is_a_permanent_refusal() {
        let (base, puts) = mock_jobs(vec![
            packet(PACKET, Some(DEAD_RUN)),
            run(DEAD_RUN, "died", Some("2026-09-19T10:00:00Z")),
        ])
        .await;
        let h = JobsReclaimAbandonedStep::with_client(crate::handlers::common::api_client(), &base);
        let err = h
            .invoke(&args(), &ctx(json!({ "_day": "2026-09-19" })))
            .await
            .expect_err("no _at, no judgement");
        assert!(
            matches!(err, HandlerError::Permanent(ref m) if m.contains("_at") && m.contains("hourly")),
            "{err}"
        );
        assert!(puts.lock().unwrap().is_empty());
    }

    #[test]
    fn a_bound_that_is_not_a_number_is_permanent() {
        for bad in ["-2", "soon", ""] {
            let mut a = args();
            a[4].1 = Value::String(bad.into());
            assert!(
                matches!(after_hours(&a), Err(HandlerError::Permanent(_))),
                "{bad:?}"
            );
        }
        assert_eq!(after_hours(&args()).unwrap(), 2.0);
        let mut zero = args();
        zero[4].1 = Value::String("0".into());
        assert_eq!(
            after_hours(&zero).unwrap(),
            0.0,
            "zero is the rule's argument to make, not this shape's"
        );
    }

    /// THE SHIPPED RULE IS THE ONE THIS HANDLER READS. Every noun here
    /// is a rule arg, so a renamed arg is a rule that silently does
    /// nothing — `arg_string` errors at the first tick and the only
    /// reader is a journal. Parsed through the registry's own parser,
    /// the one the seed publishes with, rather than a second reading of
    /// the file. The `link` VALUE is the key `boss dispatch` stamps on
    /// the step it claims (dd6d44b7), and it is asserted against the
    /// CORE CONST rather than a literal (backlog 1783c6dd).
    ///
    /// WHY THAT MATTERS, AND WHY A LITERAL LOOKED FINE. Production
    /// already reads `boss_jobs::agent_runs::EDGE_KEY` everywhere; it
    /// was only the pins that spelled the key out. Rename the const and
    /// the Rust side moves with it, so every test comparing produced
    /// JSON to produced JSON still agrees — but the RULE FILE is data
    /// and does not move, and a pin that compares the file to a LITERAL
    /// agrees with it. The rename would land green with the rule
    /// following a key nothing writes any more, which is the silent
    /// half of CLAUDE.md 9a: three copies, each held to a different
    /// anchor, so no single test can see them disagree.
    ///
    /// The crate boundary the original builder hit is gone — this crate
    /// depends on `boss-jobs` — so the triangle closes here rather than
    /// needing an equality test between two rule files, which would
    /// have been a fourth anchor rather than one.
    #[test]
    fn the_shipped_rule_carries_the_args_this_handler_reads() {
        const RULE: &str = "an-abandoned-step-is-reclaimed-when-its-run-died";
        let dir = boss_testing::dispatcher_rules_dir();
        let raw = boss_dispatcher::rules::registry::parse_raw_path(&dir)
            .unwrap_or_else(|e| panic!("parse {}: {e}", dir.display()));
        let rule = raw
            .rules
            .iter()
            .find(|r| r.name == RULE)
            .unwrap_or_else(|| panic!("{RULE} is in the shipped registry"));
        let shipped = &rule
            .do_steps
            .first()
            .unwrap_or_else(|| panic!("{RULE} declares a do step"))
            .args;
        // Args are expression sources, so a string literal arrives
        // quoted: `"agent-run"` including the quotes.
        for (key, want) in [
            ("run_kind", "agent-run"),
            ("run_step", "building"),
            ("dead_result", "died"),
            ("link", boss_jobs::agent_runs::EDGE_KEY),
            ("after_hours", "2"),
        ] {
            assert_eq!(
                shipped.get(key).map(String::as_str),
                Some(format!("\"{want}\"").as_str()),
                "the shipped rule's `{key}`"
            );
        }
        // And every arg it carries is read by this handler under that
        // name — an arg nothing reads is a declaration with no effect.
        let handler_args = args();
        let named: Vec<&str> = handler_args.iter().map(|(k, _)| k.as_str()).collect();
        for key in shipped.keys() {
            assert!(
                named.contains(&key.as_str()) || key == "evidence_key" || key == "carry",
                "`{key}` is read by nothing"
            );
        }
    }

    #[test]
    fn the_handler_is_registered_under_its_name() {
        let h = JobsReclaimAbandonedStep::with_client(
            crate::handlers::common::api_client(),
            "http://unused",
        );
        assert_eq!(h.name(), "jobs.reclaim_abandoned_step");
        assert_eq!(
            crate::cascade::handler_emits()
                .get("jobs.reclaim_abandoned_step")
                .cloned(),
            Some(vec!["jobs.step.updated"]),
            "the cascade table knows what this handler emits"
        );
    }
}
