//! `estate.recover` — the half of the estate alarm that closes.
//!
//! `estate.alarm` raises an urgent packet when a HARD finding persists
//! [`PERSIST_N`] consecutive comparisons of one series, deduped on
//! `metadata.estate_finding` — and until this handler nothing ever
//! closed it. The same series keeps arriving; when the finding is
//! ABSENT for [`PERSIST_N`] consecutive comparisons the condition has
//! recovered, the system of record holds the evidence, and the packet
//! still read as an open urgent alarm until a person noticed. Three
//! were closed by hand in two days (backlog ef421cd3: a1b4f3fa
//! boss-gcp-converge `unit_unhealthy`, e3da3202, fdd10ec8
//! boss-codebase-metrics `unit_unhealthy` — the last still open after
//! its fix landed 2026-09-14 15:55), each time the operator reading the
//! recovery off the record and typing it into the triage step. An
//! alarm only a human can clear trains the operator to leave alarms
//! open, and a stale open alarm suppresses the next real raise of the
//! same finding through the dedup.
//!
//! THE RULE IS THE RAISER'S RULE, MIRRORED. Recovery is judged over
//! the recorded comparison series exactly as persistence is
//! (`/api/estate/comparisons?scope=`, newest first, the same
//! `(scope, host)` series filter — the self-scoped host series
//! interleave, and host B's clean rows must not clear host A's alarm),
//! with the same N: N readings with the finding present is a
//! condition, N readings without it is the condition gone. Two things
//! the raiser does not need, this does:
//! - **the clean readings must postdate the raise.** `opened_at` on
//!   the packet (stamped by the jobs API at admission) is the floor;
//!   a row observed before it is not evidence the condition recovered
//!   AFTER it was raised. This is also what makes the silence sweep's
//!   `unobserved:<series>` alarms safe to judge by the same rule: a
//!   series that has gone dark has no new rows, so its newest N are
//!   the pre-silence ones and "the finding is absent there" would
//!   close the alarm the moment it was raised. N rows observed after
//!   the raise IS the series arriving again.
//! - **the N are consecutive.** The newest N same-series rows after
//!   the raise must ALL lack the key — a finding that flaps
//!   present/absent is still a condition, not a recovery.
//! - **the clean readings must have LOOKED** (backlog c11bfb77). A key
//!   absent from a comparison that never evaluated its class is
//!   silence, not recovery — *no evidence is not a pass*, read in
//!   reverse. The forge's host series carried an unmeasured
//!   credentials reading on every row for a week, so an
//!   `ops_credentials_absent:forge` alarm would have been closed by its
//!   next three rows with the words "the condition has recovered". So
//!   a row counts only where it bears on the key
//!   (`estate_alarm::evaluated`): it carries the finding, or it lists
//!   the key in the comparator's `evaluated` record, or the key is
//!   `unobserved:<series>`, whose evidence is a row arriving at all. A
//!   row that did not look is skipped — neither clean nor present.
//!
//! WHY A SIBLING HANDLER AND NOT A THIRD HALF OF `estate.alarm`.
//! The raiser reads the series only when the triggering comparison
//! found something hard, and reads packets only when it has something
//! to raise; recovery needs the opposite firing — the comparison that
//! found NOTHING — and needs the open packets first, to know whether
//! any alarm belongs to the series that just ticked. Folding that in
//! would have meant reordering the raiser's reads around a case it
//! never has, inside a module already carrying two calibrations.
//! A sibling on the same event has its own rule file (its own `why`,
//! its own retirement), its own redelivery budget (a failed close
//! never NAKs a raise), and reads the shared decisions from the
//! raiser (`unrecovered_keys` — its hard keys, plus a door half dark
//! again inside its band, e6406701 — and `PERSIST_N`) rather than restating
//! them. Nothing in this module names a finding class: the raiser's
//! vocabulary is the recovery vocabulary.
//!
//! A RECOVERY IS HELD OPEN BEFORE IT CLOSES (backlog f4b0ad41, THE HOLD
//! — decided by David 2026-11-17; `common::hold`). The first pass that
//! reads the finding absent N times writes the RECOVERED note and leaves
//! the alarm open for the rule's `hold_days` window (seven by default).
//! A HARD finding carried again inside the window is a relapse on its
//! first reading, appended to this alarm through `alarm_item` with the
//! note withdrawn. A BLIND reading is a relapse only when the raiser
//! would raise it — [`PERSIST_N`] in a row, by the raiser's own
//! `persistent_keys` — because one is weather (backlog 657ef05a): every
//! rollout that met the observer left `boss-playground/boss-files`
//! unmeasured for ONE reading, 14 of 1950 and never two together, and
//! each ended the hold and restored `urgent`, so the alarm could not
//! close. A blink still delays a close, never restarts the window; and a
//! series that cannot be read withdraws no blind alarm's note, since the
//! same read is the only thing that could close it. Only the first pass
//! at or past the window, still reading N clean comparisons, closes it
//! as described next, with `recovered_at` the instant the note was
//! written. Measured by run 3f4ed839: closing on
//! the clear had filed 55 estate items the hold would have appended.
//!
//! THE CLOSE IS THE STEP THE PACKET IS WAITING ON — `triage`, or, once
//! a person has routed the alarm, the ready `build`/`measure` it was
//! routed to; where the machine may not complete that step it writes a
//! RECOVERED note on the packet instead, and withdraws the note if the
//! finding comes back (backlog a2d8bad3, `common::retraction`). The
//! step is completed with `disposition = stale`
//! — the backlog-item terminal titled "Closed — the claim no longer
//! holds", and what all three hand-closes chose — plus `evidence`
//! naming the finding, the host, and the N clean comparisons with
//! their instants. `recovered_at` rides both the step and the packet's
//! metadata (the held note put it there) so the recovery can be read off
//! the packet without opening the step; the instant is the newest clean
//! comparison's own stamp when the note was written — a fact of the
//! record, the same on every redelivery — not the moment the machine
//! noticed. The step is
//! stamped [`CLEARED_BY`] so the raiser's settled-suppression can tell
//! a machine clear from a human's answer: a finding that recovers and
//! then persists again is a new fact and must re-raise, where a human's
//! `stale` holds for a week.
//!
//! Best-effort throughout, like the raiser: every alarm that could
//! close does; any write that failed is surfaced as one error at the
//! end so the firing is redelivered, where the judgement is idempotent
//! (a closed packet is no longer open, so it is not judged again).

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};

use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext};

use super::alarm_item::{self, Occurrence};
use super::common::{
    Hold, Retraction, api_client, complete_step, get_json, held_evidence, held_recovery, hold,
    hold_end_note, hold_note, hold_priority, hold_window, recovery_note, retraction,
    rows_or_refuse, told_recovered, with_note, write_json,
};
use super::estate_alarm::{
    DEDUP_PAGE, PERSIST_N, evaluated, is_blind_key, persistent_keys, query_safe, unrecovered_keys,
};

/// Stamped on the triage completion this handler writes, so
/// `estate_alarm::settled_recently` can tell a machine clear from a
/// human's answer — the machine's close must not suppress the next
/// genuine raise of the same finding.
pub(super) const CLEARED_BY: &str = "estate.recover";

pub struct EstateRecover {
    client: boss_core::machine_token::Client,
    jobs_base: String,
}

impl EstateRecover {
    pub fn new(jobs_base: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            client: api_client(),
            jobs_base: jobs_base.into(),
        })
    }

    fn base(&self) -> &str {
        self.jobs_base.trim_end_matches('/')
    }

    /// The condition on a told alarm is back: withdraw its RECOVERED
    /// note (a2d8bad3), record the relapse beside it, and restore what
    /// the hold lowered. `carries` says what that was judged on. A write
    /// that fails is pushed onto `errors`.
    async fn relapse(
        &self,
        alarm: &Value,
        carries: &str,
        ctx: &InvocationContext,
        errors: &mut Vec<String>,
    ) {
        let (Some(id), Some(key)) = (alarm.get("id").and_then(Value::as_str), finding_key(alarm))
        else {
            return;
        };
        // The relapse is an occurrence on the alarm, recorded beside
        // the withdrawal (backlog f4b0ad41) — this handler is its one
        // writer for estate alarms; `estate.alarm` holds while open.
        let occ = Occurrence {
            at: ctx
                .event_payload
                .get("observed_at")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| ctx.firing_instant().ok().map(|t| t.to_rfc3339())),
            ..Occurrence::unstamped(format!("estate.recover: {carries} {key} again"))
        };
        let relapse = Value::Object(alarm_item::occurrence_patch(alarm, &occ));
        if let Err(e) = write_json(
            &self.client,
            reqwest::Method::PATCH,
            &format!("{}/api/jobs/{id}/metadata", self.base()),
            &relapse,
            &ctx.rule_name,
        )
        .await
        {
            errors.push(format!(
                "withdrawing the recovery note on the alarm for {key} failed: {e}"
            ));
            return;
        }
        // The hold stopped: what it lowered comes back (595e32f6).
        if let Err(e) = hold_priority(
            &self.client,
            self.base(),
            &with_note(alarm, &relapse),
            &ctx.rule_name,
        )
        .await
        {
            errors.push(format!("restoring the relapsed alarm for {key}: {e}"));
        }
        tracing::info!(finding = %key, packet = %id, "estate.recover: the finding is back; withdrew the recovery note");
    }
}

/// One alarm the record says has recovered — everything the two
/// writes need, decided before either is attempted.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Recovery {
    pub job_id: String,
    pub key: String,
    pub scope: String,
    pub host: Option<String>,
    /// Where the alarm withdraws — its triage step, the build or
    /// measure a person routed it to, or a note on the packet
    /// (`common::retraction`, backlog a2d8bad3).
    pub retraction: Retraction,
    /// The instants of the N clean comparisons, newest first.
    pub clean_at: Vec<DateTime<Utc>>,
}

/// The `estate_finding` key of one packet, if it carries one.
fn finding_key(job: &Value) -> Option<&str> {
    job.get("metadata")?.get("estate_finding")?.as_str()
}

/// The OPEN alarms raised on one series, `(scope, host)` — the same
/// identity the raiser keys persistence on. `host: None` matches the
/// cluster scope's host-less packets and nothing else.
pub(super) fn series_alarms<'a>(
    open_jobs: &'a [Value],
    scope: &str,
    host: Option<&str>,
) -> Vec<&'a Value> {
    open_jobs
        .iter()
        .filter(|j| j.get("status").and_then(Value::as_str) == Some("open"))
        .filter(|j| finding_key(j).is_some())
        .filter(|j| {
            let m = j.get("metadata");
            m.and_then(|m| m.get("scope")).and_then(Value::as_str) == Some(scope)
                && m.and_then(|m| m.get("host")).and_then(Value::as_str) == host
        })
        .collect()
}

/// The comparison inside one recorded row: rows are event envelopes
/// with the comparison in `payload`, recorded verbatim by the dumb
/// door; the row itself is the fallback for a flattened future shape.
fn payload(row: &Value) -> &Value {
    row.get("payload").unwrap_or(row)
}

/// When one recorded comparison was observed: the observation's own
/// stamp (`observed_at`, carried onto the comparison so a replayed
/// reading says when it was taken), else the envelope's timestamp.
fn instant(row: &Value) -> Option<DateTime<Utc>> {
    payload(row)
        .get("observed_at")
        .and_then(Value::as_str)
        .or_else(|| row.get("timestamp").and_then(Value::as_str))
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|t| t.with_timezone(&Utc))
}

/// The alarms of one series whose finding the record now shows
/// recovered — the decision, pure. `rows` is the recorded comparison
/// series newest-first (the API's order), every scope's rows; for each
/// open alarm on `(scope, host)` the newest `n` same-series rows
/// observed after the alarm's `opened_at` that evaluated its key
/// (`estate_alarm::evaluated`) must exist and must ALL lack the key.
/// Fewer than `n` such rows is not enough evidence;
/// an alarm without `opened_at` or without a `triage` step cannot be
/// judged and is left alone. An alarm the machine may only ANNOTATE,
/// and already has, is left alone too: this fires on every comparison,
/// and a packet told once is told.
pub(super) fn recovered(
    open_jobs: &[Value],
    rows: &[Value],
    scope: &str,
    host: Option<&str>,
    n: usize,
) -> Vec<Recovery> {
    series_alarms(open_jobs, scope, host)
        .into_iter()
        .filter_map(|alarm| {
            let key = finding_key(alarm)?;
            let opened_at = alarm
                .get("metadata")?
                .get("opened_at")?
                .as_str()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())?
                .with_timezone(&Utc);
            // The newest `n` rows of THIS series observed after the
            // raise that EVALUATED the key, in record order — the
            // raiser's window, floored at the raise. A row that could
            // not see the finding is skipped, neither clean nor present
            // (c11bfb77).
            let since: Vec<(&Value, DateTime<Utc>)> = rows
                .iter()
                .filter(|r| {
                    let p = payload(r);
                    p.get("scope").and_then(Value::as_str) == Some(scope)
                        && p.get("host").and_then(Value::as_str) == host
                })
                .filter_map(|r| instant(r).map(|t| (r, t)))
                .filter(|(_, t)| *t > opened_at)
                .filter(|(r, _)| evaluated(payload(r), key))
                .take(n)
                .collect();
            if since.len() < n {
                return None;
            }
            if since
                .iter()
                .any(|(r, _)| unrecovered_keys(payload(r)).contains(key))
            {
                return None;
            }
            let retraction = retraction(alarm)?;
            if matches!(retraction, Retraction::Annotate { .. })
                && told_recovered(alarm)
                && !held_recovery(alarm)
            {
                return None;
            }
            Some(Recovery {
                job_id: alarm.get("id")?.as_str()?.to_string(),
                key: key.to_string(),
                scope: scope.to_string(),
                host: host.map(str::to_string),
                retraction,
                clean_at: since.into_iter().map(|(_, t)| t).collect(),
            })
        })
        .collect()
}

/// The fields that close one recovered alarm — at `triage`, or at the
/// `build`/`measure` a person routed it to: what the backlog-item
/// workflow requires at done (`disposition`, and `evidence` on triage)
/// and the machine's stamps. ONLY these: they ride the step merge door,
/// which keeps every key the step already holds ([`complete_step`],
/// backlog e39a9d2a) — this used to copy the step's own metadata in
/// for a PUT that replaced it wholesale.
pub(super) fn clear_step_fields(r: &Recovery, n: usize) -> Map<String, Value> {
    let mut fields = Map::new();
    fields.insert("disposition".into(), json!("stale"));
    fields.insert("evidence".into(), json!(evidence(r, n)));
    fields.insert("cleared_by".into(), json!(CLEARED_BY));
    fields.insert("recovered_at".into(), json!(recovered_at(r)));
    fields
}

/// The merge that tells a routed alarm it has recovered when the
/// machine may not close it ([`Retraction::Annotate`], a2d8bad3).
pub(super) fn note_patch(r: &Recovery, n: usize, why_open: &str) -> Value {
    Value::Object(recovery_note(
        &evidence(r, n),
        CLEARED_BY,
        &recovered_at(r),
        why_open,
    ))
}

/// What the record shows: the finding, its host, and the N clean
/// comparisons with their instants.
fn evidence(r: &Recovery, n: usize) -> String {
    let instants: Vec<String> = r.clean_at.iter().map(DateTime::to_rfc3339).collect();
    let host = r.host.as_deref().unwrap_or(&r.scope);
    format!(
        "estate.recover read the recorded `{scope}` series back: the finding \
         `{key}` on `{host}` has been absent from {n} consecutive comparisons \
         that evaluated it, observed after this alarm was raised, at {instants} \
         (a comparison whose reading of it was unmeasured or unread is not \
         counted). The condition has recovered, so the claim this alarm \
         carried no longer holds. \
         Read by machine from the record, not by judgement (backlog \
         ef421cd3: three of these were read off the record and typed in by \
         hand). The series rides /api/estate/comparisons?scope={scope}.",
        scope = r.scope,
        key = r.key,
        instants = instants.join(", "),
    )
}

/// When the record showed the recovery: the newest clean comparison's
/// own instant. A fact of the data — identical on every redelivery —
/// rather than the moment the machine happened to notice.
fn recovered_at(r: &Recovery) -> String {
    r.clean_at
        .first()
        .map(DateTime::to_rfc3339)
        .unwrap_or_default()
}

/// The RECOVERED note that holds a recovered alarm open for its window
/// (backlog f4b0ad41): the recovery, readable without opening the step,
/// stamped with the newest clean comparison's instant.
pub(super) fn held_patch(r: &Recovery, n: usize, window: chrono::Duration) -> Value {
    Value::Object(hold_note(
        &evidence(r, n),
        CLEARED_BY,
        &recovered_at(r),
        window,
    ))
}

/// The fields that withdraw a held alarm whose window passed with no
/// relapse: [`clear_step_fields`], with the hold said first and the
/// instant the record first showed the recovery — the one the note
/// carried — rather than this pass's newest clean comparison.
pub(super) fn held_step_fields(
    r: &Recovery,
    n: usize,
    held: &str,
    told_at: &str,
) -> Map<String, Value> {
    let mut fields = clear_step_fields(r, n);
    fields.insert(
        "evidence".into(),
        json!(format!("{held} {}", evidence(r, n))),
    );
    fields.insert("recovered_at".into(), json!(told_at));
    fields
}

#[async_trait]
impl Handler for EstateRecover {
    fn name(&self) -> &'static str {
        "estate.recover"
    }

    async fn invoke(
        &self,
        args: &[(String, boss_dispatcher::rules::expr::Value)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let window = hold_window(args).map_err(HandlerError::Permanent)?;
        let comparison = &ctx.event_payload;
        let scope = comparison
            .get("scope")
            .and_then(Value::as_str)
            .unwrap_or_default();
        // An unscoped payload is not an estate comparison at all.
        if scope.is_empty() {
            return Ok(());
        }
        let host = comparison.get("host").and_then(Value::as_str);

        // The open packets first: only an alarm on the series that just
        // ticked can have changed state, and most firings find none.
        // A failed read is the one condition that fails the whole pass
        // — there is nothing to judge without it — and the redelivery
        // repeats a read, not a write.
        //
        // Only the packets carrying `estate_finding`, the key every
        // series alarm has (backlog c5ac71de). Unfiltered, an alarm behind
        // a page of unrelated open items "waited for the next firing",
        // which reads the same page, so it waited for good.
        let listing = get_json(
            &self.client,
            &format!(
                "{}/api/jobs?kind=backlog-item&status=open&metadata_has=estate_finding&full=true&limit={DEDUP_PAGE}",
                self.base()
            ),
            &ctx.rule_name,
        )
        .await?;
        // A listing with no `data` array is no answer. Read as zero
        // rows it found no alarm on the series, returned healthy, and
        // every recovered alarm stayed open with nothing saying why
        // (backlog d4698bc2).
        let open_rows: Vec<Value> = rows_or_refuse(&listing, "the open-alarm read (GET /api/jobs)")
            .map_err(HandlerError::Downstream)?;
        // A truncated page is not a safety problem here the way it is
        // for the raiser's dedup: every close is judged on the series,
        // not on a packet's absence, and an alarm beyond the page is
        // judged on the next firing. Say so, though.
        if let Some(total) = listing.get("total").and_then(Value::as_u64)
            && usize::try_from(total).unwrap_or(usize::MAX) > open_rows.len()
        {
            tracing::warn!(
                rows = open_rows.len(),
                total,
                "estate.recover: open-packet read truncated; alarms beyond the page wait for the next firing"
            );
        }
        let alarms = series_alarms(&open_rows, scope, host);
        if alarms.is_empty() {
            return Ok(());
        }
        // A finding the triggering comparison still carries cannot be
        // absent from the newest N — no series read needed to know.
        let present = unrecovered_keys(comparison);
        let is_present = |a: &Value| finding_key(a).is_some_and(|k| present.contains(k));

        // Best-effort writes: every alarm that could close does, and
        // whatever failed is one aggregated error at the end so the
        // firing is redelivered. The judgement is idempotent under
        // redelivery — a closed packet is no longer open.
        let mut errors: Vec<String> = Vec::new();

        // A routed alarm told RECOVERED whose finding is back must stop
        // saying so (a2d8bad3). A hard finding is a reading, so the first
        // one to carry it withdraws the note, before the series is read
        // and whatever that read does. A blind one is the absence of a
        // reading: the recorded series judges it, below (657ef05a).
        let (blind, hard): (Vec<&Value>, Vec<&Value>) = alarms
            .iter()
            .copied()
            .filter(|a| told_recovered(a) && is_present(a))
            .partition(|a| finding_key(a).is_some_and(is_blind_key));
        for a in hard {
            self.relapse(
                a,
                &format!("a {scope} comparison carries"),
                ctx,
                &mut errors,
            )
            .await;
        }

        if blind.is_empty() && alarms.iter().all(|a| is_present(a)) {
            return finish(errors);
        }

        // The recorded series IS the state, read exactly as the raiser
        // reads it: scoped, the host's own series when it has one
        // (111996f5 — a page of the host scope is forge's alone, so a
        // daily host's alarm never held three rows to recover on),
        // newest first, twenty rows.
        let series = match host {
            Some(h) if query_safe(h) => format!("scope={scope}&host={h}"),
            Some(h) => {
                return Err(HandlerError::Downstream(format!(
                    "estate.recover: host {h:?} cannot ride a query unescaped; its series was not read"
                )));
            }
            None => format!("scope={scope}"),
        };
        let recent = get_json(
            &self.client,
            &format!("{}/api/estate/comparisons?{series}&limit=20", self.base()),
            &ctx.rule_name,
        )
        .await?;
        // No series is not "too few readings yet": read as zero rows it
        // left the alarm open as if the evidence were still arriving
        // (d4698bc2).
        let rows: Vec<Value> = rows_or_refuse(
            &recent,
            &format!("the comparisons read (GET /api/estate/comparisons?scope={scope})"),
        )
        .map_err(HandlerError::Downstream)?;

        // A blind alarm's condition is back when the raiser would raise it,
        // by the raiser's own test over the same rows (657ef05a).
        if !blind.is_empty() {
            let payloads: Vec<Value> = rows.iter().map(|r| payload(r).clone()).collect();
            let persisting = persistent_keys(&payloads, scope, host, PERSIST_N);
            let back = |a: &&Value| finding_key(a).is_some_and(|k| persisting.contains(k));
            for a in blind.into_iter().filter(back) {
                self.relapse(
                    a,
                    &format!("{PERSIST_N} consecutive {scope} comparisons carry"),
                    ctx,
                    &mut errors,
                )
                .await;
            }
        }

        // When this pass reads the record: the comparison's own stamp,
        // else the firing's. With neither, a held alarm's window is never
        // judged to have passed (`common::hold`).
        let now = comparison
            .get("observed_at")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.with_timezone(&Utc))
            .or_else(|| ctx.firing_instant().ok());

        for r in recovered(&open_rows, &rows, scope, host, PERSIST_N) {
            let key = &r.key;
            let Some(alarm) = alarms
                .iter()
                .find(|a| a.get("id").and_then(Value::as_str) == Some(r.job_id.as_str()))
            else {
                continue;
            };
            // THE HOLD (backlog f4b0ad41): a recovery is a RECOVERED note
            // and the alarm stays open; only a window with no relapse —
            // the relapse branch above withdraws the note — closes it.
            let (slug, step_id, told_at) = match hold(alarm, r.retraction.clone(), now, window) {
                // A hold already running still owes its priority (595e32f6).
                Hold::Holding => {
                    if let Err(e) =
                        hold_priority(&self.client, self.base(), alarm, &ctx.rule_name).await
                    {
                        errors.push(format!("the held alarm for {key}: {e}"));
                    }
                    continue;
                }
                Hold::Withdraw {
                    slug,
                    step_id,
                    recovered_at,
                } => (slug, step_id, recovered_at),
                // Held open, or — a route the machine may not
                // complete — told, for a person to close.
                told => {
                    let (note, what) = match &told {
                        Hold::End { why_open } => (
                            Value::Object(hold_end_note(&evidence(&r, PERSIST_N), why_open)),
                            "ended the recovery hold on the routed alarm",
                        ),
                        Hold::Annotate { why_open } => {
                            (note_patch(&r, PERSIST_N, why_open), "told the routed alarm")
                        }
                        _ => (
                            held_patch(&r, PERSIST_N, window),
                            "held the alarm open RECOVERED for its window",
                        ),
                    };
                    if let Err(e) = write_json(
                        &self.client,
                        reqwest::Method::PATCH,
                        &format!("{}/api/jobs/{}/metadata", self.base(), r.job_id),
                        &note,
                        &ctx.rule_name,
                    )
                    .await
                    {
                        errors.push(format!("recovery note on the alarm for {key} failed: {e}"));
                        continue;
                    }
                    // The note first: the lowering is guarded on the hold
                    // it lowers for (595e32f6).
                    let noted = with_note(alarm, &note);
                    if let Err(e) =
                        hold_priority(&self.client, self.base(), &noted, &ctx.rule_name).await
                    {
                        errors.push(format!("the held alarm for {key}: {e}"));
                    }
                    tracing::info!(finding = %key, packet = %r.job_id, "estate.recover: the finding has recovered; {what}");
                    continue;
                }
            };
            let held = match now {
                Some(now) => held_evidence(alarm, CLEARED_BY, window, now),
                None => continue,
            };
            if let Err(e) = complete_step(
                &self.client,
                self.base(),
                &r.job_id,
                &step_id,
                held_step_fields(&r, PERSIST_N, &held, &told_at),
                &ctx.rule_name,
            )
            .await
            {
                errors.push(format!(
                    "close of the alarm for {key} (its `{slug}` step) failed; others still closed: {e}"
                ));
                continue;
            }
            tracing::info!(
                finding = %key,
                scope,
                packet = %r.job_id,
                "estate.recover closed an alarm — held open RECOVERED for its window with no relapse"
            );
        }

        finish(errors)
    }
}

/// One aggregated exit: every alarm that could close did; any write
/// that failed NAKs the firing for redelivery.
fn finish(errors: Vec<String>) -> Result<(), HandlerError> {
    if errors.is_empty() {
        Ok(())
    } else {
        Err(HandlerError::Downstream(format!(
            "estate.recover: {} write(s) failed this pass (every alarm that could close did; the rest retry): {}",
            errors.len(),
            errors.join(" | ")
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::super::common::RECOVERED_AT;
    use super::*;
    use chrono::TimeZone;

    const RAISED_AT: &str = "2026-09-12T05:26:17+00:00";

    /// An open alarm as the raiser files it and the jobs API returns
    /// it: `estate_finding` + `scope` + `host` on the packet,
    /// `opened_at` stamped at admission, and a `triage` step carrying
    /// `authority_role`.
    fn alarm(id: &str, key: &str, scope: &str, host: Option<&str>, status: &str) -> Value {
        let mut metadata = json!({
            "area": "estate",
            "estate_finding": key,
            "scope": scope,
            "opened_at": RAISED_AT,
        });
        if let Some(h) = host {
            metadata["host"] = json!(h);
        }
        json!({
            "id": id,
            "kind": "backlog-item",
            "status": status,
            "metadata": metadata,
            "steps": [
                {"id": format!("{id}-filed"), "spec_slug": "filed", "status": "completed", "metadata": {}},
                {"id": format!("{id}-triage"), "spec_slug": "triage", "status": "ready",
                 "metadata": {"authority_role": "platform-admin"}},
                {"id": format!("{id}-stale"), "spec_slug": "stale", "status": "pending", "metadata": {}},
            ],
        })
    }

    fn at(minutes_after_raise: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 9, 12, 5, 26, 17).unwrap()
            + chrono::Duration::minutes(minutes_after_raise)
    }

    /// One recorded `host-units` comparison row as the API returns
    /// it: an event envelope whose payload is the comparison
    /// `estate.compare` recorded — scope + host stamp + findings, and
    /// the units it evaluated: every one in [`WATCHED`].
    fn units_row(host: &str, unhealthy: &[&str], observed: DateTime<Utc>) -> Value {
        json!({
            "event_id": "e", "timestamp": observed.to_rfc3339(), "source": "jobs",
            "kind": "jobs.estate.compared",
            "payload": {
                "scope": "host-units",
                "host": host,
                "observed_at": observed.to_rfc3339(),
                "findings": {
                    "units_unhealthy": unhealthy.iter().map(|u| json!({
                        "host": host, "unit": u,
                        "load_state": "loaded", "active_state": "failed",
                        "sub_state": "failed", "result": "exit-code",
                    })).collect::<Vec<_>>(),
                },
                "evaluated": {
                    "units_unhealthy": WATCHED.iter().map(|u| format!("{host}/{u}")).collect::<Vec<_>>(),
                },
            }
        })
    }

    /// One recorded `kubernetes-nodes` row observing cp-2.
    fn cluster_row(not_ready: &[&str], observed: DateTime<Utc>) -> Value {
        json!({
            "event_id": "e", "timestamp": observed.to_rfc3339(), "source": "jobs",
            "kind": "jobs.estate.compared",
            "payload": {
                "scope": "kubernetes-nodes",
                "observed_at": observed.to_rfc3339(),
                "findings": {"not_ready": not_ready, "declared_not_observed": []},
                "evaluated": {"not_ready": ["cp-2"], "declared_not_observed": ["cp-2"]},
            }
        })
    }

    const KEY: &str = "unit_unhealthy:boss-gcp/boss-codebase-metrics.service";
    const UNIT: &str = "boss-codebase-metrics.service";
    /// The units every `units_row` reports on.
    const WATCHED: [&str; 2] = [UNIT, "boss-train.service"];

    /// One recorded `door` comparison row (backlog e6406701): host-less,
    /// the halves dark past their band under `door_dark`, the ones
    /// inside it under `door_dimming`.
    fn door_row(dark: &[&str], dimming: &[&str], observed: DateTime<Utc>) -> Value {
        let entry = |id: &&str| json!({"id": id, "door": "dev-ssh", "half": "lan"});
        json!({
            "event_id": "e", "timestamp": observed.to_rfc3339(), "source": "jobs",
            "kind": "jobs.estate.compared",
            "payload": {
                "scope": "door",
                "observed_at": observed.to_rfc3339(),
                "findings": {
                    "door_dark": dark.iter().map(entry).collect::<Vec<_>>(),
                    "door_dimming": dimming.iter().map(entry).collect::<Vec<_>>(),
                },
                "evaluated": {"door_dark": ["dev-ssh/lan"]},
            }
        })
    }

    #[test]
    fn a_door_that_answers_again_closes_its_alarm() {
        // The withdraw half of the door watch: the alarm names no host
        // because the door series' rows carry none, so it matches them.
        const DOOR: &str = "door_dark:dev-ssh/lan";
        let open = [alarm("d00r", DOOR, "door", None, "open")];
        let clean = [
            door_row(&[], &[], at(15)),
            door_row(&[], &[], at(10)),
            door_row(&[], &[], at(5)),
            door_row(&["dev-ssh/lan"], &[], at(-5)),
        ];
        let out = recovered(&open, &clean, "door", None, 3);
        assert_eq!(out.len(), 1, "a door answering three times is recovered");
        assert_eq!(out[0].key, DOOR);

        // Still dark in any of the three: not recovered.
        let still = [
            door_row(&[], &[], at(15)),
            door_row(&["dev-ssh/lan"], &[], at(10)),
            door_row(&[], &[], at(5)),
        ];
        assert!(recovered(&open, &still, "door", None, 3).is_empty());

        // Dark again but inside the band is not answering: a door that
        // opened once and went dark again must not close its alarm on
        // three dimming readings and re-raise a quarter-hour later.
        let dimming = [
            door_row(&[], &["dev-ssh/lan"], at(15)),
            door_row(&[], &["dev-ssh/lan"], at(10)),
            door_row(&[], &["dev-ssh/lan"], at(5)),
        ];
        assert!(recovered(&open, &dimming, "door", None, 3).is_empty());
    }

    #[test]
    fn a_finding_absent_n_times_after_the_raise_closes_its_alarm() {
        // fdd10ec8's shape: raised at 05:26, fix landed, the 5-minute
        // series has read clean three times since.
        let open = [alarm(
            "fdd10ec8",
            KEY,
            "host-units",
            Some("boss-gcp"),
            "open",
        )];
        let rows = [
            units_row("boss-gcp", &[], at(45)),
            units_row("boss-gcp", &[], at(40)),
            units_row("boss-gcp", &[], at(35)),
            units_row("boss-gcp", &[UNIT], at(-5)),
            units_row("boss-gcp", &[UNIT], at(-10)),
        ];
        let out = recovered(&open, &rows, "host-units", Some("boss-gcp"), 3);
        assert_eq!(out.len(), 1, "one alarm, one recovery");
        let r = &out[0];
        assert_eq!(r.job_id, "fdd10ec8");
        assert_eq!(r.key, KEY);
        assert_eq!(r.host.as_deref(), Some("boss-gcp"));
        let Retraction::Complete { slug, step_id } = &r.retraction else {
            panic!("an untriaged alarm closes at its triage step");
        };
        assert_eq!(
            (slug.as_str(), step_id.as_str()),
            ("triage", "fdd10ec8-triage"),
            "the close is the triage step, addressed by id"
        );
        assert_eq!(
            r.clean_at,
            vec![at(45), at(40), at(35)],
            "the N clean instants, newest first — the evidence the close names"
        );
    }

    #[test]
    fn absent_n_minus_one_times_is_not_yet_a_recovery() {
        let open = [alarm("a", KEY, "host-units", Some("boss-gcp"), "open")];
        let rows = [
            units_row("boss-gcp", &[], at(40)),
            units_row("boss-gcp", &[], at(35)),
            units_row("boss-gcp", &[UNIT], at(30)),
        ];
        assert!(recovered(&open, &rows, "host-units", Some("boss-gcp"), 3).is_empty());
    }

    #[test]
    fn a_finding_that_flaps_is_still_a_condition() {
        // Absent, present, absent: three clean readings exist in the
        // window but they are not consecutive. One flapped reading is
        // weather in both directions.
        let open = [alarm("a", KEY, "host-units", Some("boss-gcp"), "open")];
        let rows = [
            units_row("boss-gcp", &[], at(50)),
            units_row("boss-gcp", &[UNIT], at(45)),
            units_row("boss-gcp", &[], at(40)),
            units_row("boss-gcp", &[], at(35)),
        ];
        assert!(recovered(&open, &rows, "host-units", Some("boss-gcp"), 3).is_empty());
    }

    #[test]
    fn an_alarm_a_human_already_closed_is_untouched() {
        let closed = [alarm("a", KEY, "host-units", Some("boss-gcp"), "closed")];
        let rows = [
            units_row("boss-gcp", &[], at(45)),
            units_row("boss-gcp", &[], at(40)),
            units_row("boss-gcp", &[], at(35)),
        ];
        assert!(recovered(&closed, &rows, "host-units", Some("boss-gcp"), 3).is_empty());
    }

    #[test]
    fn two_hosts_series_do_not_clear_each_other() {
        // The raiser's per-(scope, host) rule, applied to recovery:
        // boss-gcp and the forge both post host-units every five
        // minutes. The forge's clean rows interleave with boss-gcp's
        // still-sick ones and must not read as boss-gcp recovering.
        let open = [
            alarm("gcp", KEY, "host-units", Some("boss-gcp"), "open"),
            alarm(
                "forge",
                "unit_unhealthy:forge-host/boss-train.service",
                "host-units",
                Some("forge-host"),
                "open",
            ),
        ];
        let rows = [
            units_row("forge-host", &[], at(46)),
            units_row("boss-gcp", &[UNIT], at(45)),
            units_row("forge-host", &[], at(41)),
            units_row("boss-gcp", &[UNIT], at(40)),
            units_row("forge-host", &[], at(36)),
            units_row("boss-gcp", &[UNIT], at(35)),
        ];
        assert!(
            recovered(&open, &rows, "host-units", Some("boss-gcp"), 3).is_empty(),
            "boss-gcp is still sick; the forge's clean rows are not its evidence"
        );
        // And the forge's own firing closes the forge's alarm only.
        let out = recovered(&open, &rows, "host-units", Some("forge-host"), 3);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].job_id, "forge");
    }

    #[test]
    fn readings_before_the_raise_are_not_evidence_of_recovery() {
        // Three clean rows exist but every one predates `opened_at`:
        // the record shows the condition before it was raised, not
        // after. This is what keeps an `unobserved:<host>` alarm —
        // whose series has, by definition, stopped producing rows —
        // from closing itself against the pre-silence readings.
        let open = [alarm(
            "quiet",
            "unobserved:boss-gcp",
            "host-units",
            Some("boss-gcp"),
            "open",
        )];
        let before = [
            units_row("boss-gcp", &[], at(-5)),
            units_row("boss-gcp", &[], at(-10)),
            units_row("boss-gcp", &[], at(-15)),
        ];
        assert!(recovered(&open, &before, "host-units", Some("boss-gcp"), 3).is_empty());
        // Once the series arrives again — three rows after the raise —
        // the same rule closes it: observed rows ARE the recovery.
        let after = [
            units_row("boss-gcp", &[], at(15)),
            units_row("boss-gcp", &[], at(10)),
            units_row("boss-gcp", &[], at(5)),
            units_row("boss-gcp", &[], at(-5)),
        ];
        assert_eq!(
            recovered(&open, &after, "host-units", Some("boss-gcp"), 3).len(),
            1
        );
    }

    #[test]
    fn an_alarm_without_a_raise_instant_cannot_be_judged() {
        let mut a = alarm("a", KEY, "host-units", Some("boss-gcp"), "open");
        a["metadata"].as_object_mut().unwrap().remove("opened_at");
        let rows = [
            units_row("boss-gcp", &[], at(45)),
            units_row("boss-gcp", &[], at(40)),
            units_row("boss-gcp", &[], at(35)),
        ];
        assert!(recovered(&[a], &rows, "host-units", Some("boss-gcp"), 3).is_empty());
    }

    #[test]
    fn the_cluster_series_is_host_less_and_judged_on_its_own_rows() {
        // `not_ready:cp-2` on the kubernetes-nodes scope: the packet
        // carries no host, the rows carry no host stamp, and a
        // host-scoped firing must not judge it.
        let open = [alarm(
            "cp2",
            "not_ready:cp-2",
            "kubernetes-nodes",
            None,
            "open",
        )];
        let rows = [
            cluster_row(&[], at(45)),
            units_row("boss-gcp", &[], at(44)),
            cluster_row(&[], at(30)),
            cluster_row(&[], at(15)),
            cluster_row(&["cp-2"], at(-15)),
        ];
        assert_eq!(
            recovered(&open, &rows, "kubernetes-nodes", None, 3).len(),
            1
        );
        assert!(recovered(&open, &rows, "host-units", Some("boss-gcp"), 3).is_empty());
    }

    #[test]
    fn a_cluster_silence_alarm_closes_when_its_host_less_series_returns() {
        // 3908d555: `unobserved:kubernetes-nodes` is raised by the
        // silence sweep on the cluster scope, whose rows carry no host.
        // Filed host-less (as the raiser now does), the cluster
        // observer coming back — N host-less rows after the raise — is
        // its recovery, judged by the same rule as every other alarm.
        let open = [alarm(
            "quiet-cluster",
            "unobserved:kubernetes-nodes",
            "kubernetes-nodes",
            None,
            "open",
        )];
        let rows = [
            cluster_row(&[], at(45)),
            units_row("boss-gcp", &[], at(44)),
            cluster_row(&[], at(30)),
            cluster_row(&[], at(15)),
            cluster_row(&[], at(-60)),
        ];
        let out = recovered(&open, &rows, "kubernetes-nodes", None, 3);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].job_id, "quiet-cluster");
        assert_eq!(out[0].host, None);
        assert_eq!(out[0].clean_at, vec![at(45), at(30), at(15)]);
        // And the shape the sweep used to file — host stamped with the
        // series NAME — matches no series at all, which is the defect:
        // the key the raise stamps must be the key the record carries.
        let mislabelled = [alarm(
            "quiet-cluster",
            "unobserved:kubernetes-nodes",
            "kubernetes-nodes",
            Some("kubernetes-nodes"),
            "open",
        )];
        assert!(recovered(&mislabelled, &rows, "kubernetes-nodes", None, 3).is_empty());
        assert!(
            recovered(
                &mislabelled,
                &rows,
                "kubernetes-nodes",
                Some("kubernetes-nodes"),
                3
            )
            .is_empty(),
            "no comparison row carries that host either"
        );
    }

    #[test]
    fn only_the_series_that_ticked_is_judged() {
        let open = [
            alarm("gcp", KEY, "host-units", Some("boss-gcp"), "open"),
            alarm("cp2", "not_ready:cp-2", "kubernetes-nodes", None, "open"),
            json!({"id": "plain", "status": "open", "metadata": {"claim": "no estate key"}}),
        ];
        let gcp = series_alarms(&open, "host-units", Some("boss-gcp"));
        assert_eq!(gcp.len(), 1);
        assert_eq!(gcp[0]["id"], "gcp");
        assert_eq!(series_alarms(&open, "kubernetes-nodes", None).len(), 1);
        assert!(series_alarms(&open, "host", Some("boss-gcp")).is_empty());
    }

    // ----- a comparison that never looked is not a clean one (c11bfb77) -----

    /// One recorded row wrapping a comparison `estate.compare` itself
    /// computed — the shape the series really has, not a hand copy of
    /// it, so these tests move when the comparator does.
    fn recorded(mut comparison: Value, scope: &str, observed: DateTime<Utc>) -> Value {
        comparison["scope"] = json!(scope);
        comparison["observed_at"] = json!(observed.to_rfc3339());
        json!({
            "event_id": "e", "timestamp": observed.to_rfc3339(), "source": "jobs",
            "kind": "jobs.estate.compared", "payload": comparison,
        })
    }

    /// The forge's host comparison with its credentials reading in
    /// `state` — the observer's own words (`present`, `not ready: …`,
    /// `unmeasured: …`).
    fn forge_row(state: &str, observed: DateTime<Utc>) -> Value {
        use crate::handlers::estate_compare::compare_host;
        let declared = [json!({"id": "forge", "role": "forge", "roles": ["cluster-operator"]})];
        let obs = json!({"scope": "host", "nodes": [{
            "id": "forge", "cpu": 16, "memory_gb": 30, "disk_gb": 437, "disk_free_gb": 300,
            "ready": true, "ops_credentials": {"dir": "/etc/boss-ops", "state": state}}]});
        recorded(compare_host(&declared, &obs), "host", observed)
    }

    const UNSEARCHABLE: &str = "unmeasured: /etc/boss-ops is not searchable by david";

    /// The live forge series as triage measured it, 2026-09-28: 667
    /// comparisons in a week and every one that carried a credentials
    /// reading carried THIS one, so `ops_credentials_absent` was
    /// evaluated on none of them. Three such rows lack the key only
    /// because nothing looked; read as recovery they would machine-close
    /// a hard alarm with the evidence "the condition has recovered".
    #[test]
    fn three_rows_that_could_not_read_the_finding_do_not_close_its_alarm() {
        let open = [alarm(
            "forge-ops",
            "ops_credentials_absent:forge",
            "host",
            Some("forge"),
            "open",
        )];
        let blind = [
            forge_row(UNSEARCHABLE, at(45)),
            forge_row(UNSEARCHABLE, at(30)),
            forge_row(UNSEARCHABLE, at(15)),
        ];
        assert!(
            recovered(&open, &blind, "host", Some("forge"), 3).is_empty(),
            "no evidence is not a pass: three unmeasured readings are not three clean ones"
        );
        // Three readings that LOOKED and found the files present are the
        // recovery, exactly as before.
        let seeing = [
            forge_row("present", at(45)),
            forge_row("present", at(30)),
            forge_row("present", at(15)),
        ];
        assert_eq!(recovered(&open, &seeing, "host", Some("forge"), 3).len(), 1);
    }

    /// A blind reading between seeing ones is no evidence either way: it
    /// neither breaks the run nor counts toward it, and the close names
    /// only the instants of the comparisons that looked.
    #[test]
    fn a_blind_reading_is_skipped_not_counted() {
        let open = [alarm(
            "forge-ops",
            "ops_credentials_absent:forge",
            "host",
            Some("forge"),
            "open",
        )];
        let rows = [
            forge_row("present", at(60)),
            forge_row(UNSEARCHABLE, at(50)),
            forge_row("present", at(40)),
            forge_row(UNSEARCHABLE, at(35)),
            forge_row("present", at(30)),
        ];
        let out = recovered(&open, &rows, "host", Some("forge"), 3);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].clean_at, vec![at(60), at(40), at(30)]);
        // And a reading that looked and still found it is a presence,
        // whatever blind rows surround it.
        let still = [
            forge_row("present", at(60)),
            forge_row(UNSEARCHABLE, at(50)),
            forge_row("not ready: kubeconfig:absent", at(40)),
            forge_row("present", at(30)),
        ];
        assert!(recovered(&open, &still, "host", Some("forge"), 3).is_empty());
    }

    /// A `blind:` alarm (a276f7c2) closes on the evidence c11bfb77
    /// recorded for it: N rows after the raise that LIST the host as
    /// evaluated for the class — whatever they found, since the alarm
    /// is about not looking; an absence found is its own hard alarm.
    #[test]
    fn a_blind_alarm_closes_when_n_rows_list_the_host_evaluated() {
        let key = "blind:ops_credentials_absent/forge";
        let open = [alarm("forge-blind", key, "host", Some("forge"), "open")];
        let still_blind = [
            forge_row(UNSEARCHABLE, at(45)),
            forge_row(UNSEARCHABLE, at(30)),
            forge_row(UNSEARCHABLE, at(15)),
        ];
        assert!(recovered(&open, &still_blind, "host", Some("forge"), 3).is_empty());
        let two = [
            forge_row("present", at(45)),
            forge_row("present", at(30)),
            forge_row(UNSEARCHABLE, at(15)),
        ];
        assert!(recovered(&open, &two, "host", Some("forge"), 3).is_empty());
        for state in ["present", "not ready: kubeconfig:absent"] {
            let seeing = [
                forge_row(state, at(45)),
                forge_row(state, at(30)),
                forge_row(state, at(15)),
            ];
            let out = recovered(&open, &seeing, "host", Some("forge"), 3);
            assert_eq!(out.len(), 1, "{state}");
            assert_eq!(out[0].key, key);
        }
    }

    /// The cluster series' own blind spot: a dispatcher the observer
    /// could not read yields `dead_letters_unrecorded: []`, which read
    /// exactly like a dispatcher with nothing unrecorded (4 of 673 rows
    /// in the triage's week).
    #[test]
    fn an_unread_dispatcher_is_not_a_clean_dead_letter_reading() {
        use crate::handlers::estate_compare::compare;
        let row = |dispatcher: Option<Value>, observed: DateTime<Utc>| {
            let mut obs = json!({"scope": "kubernetes-nodes", "nodes": []});
            match dispatcher {
                Some(d) => obs["dispatcher"] = d,
                None => obs["dispatcher_unread"] = json!("curl: (7) Failed to connect"),
            }
            recorded(compare(&[], &obs), "kubernetes-nodes", observed)
        };
        let open = [alarm(
            "c6c797cd",
            "dead_letters_unrecorded:boss-dispatcher",
            "kubernetes-nodes",
            None,
            "open",
        )];
        let unread = [row(None, at(45)), row(None, at(30)), row(None, at(15))];
        assert!(recovered(&open, &unread, "kubernetes-nodes", None, 3).is_empty());
        let read = json!({"dead_letters": 3, "dead_letters_unrecorded": 0});
        let clean = [
            row(Some(read.clone()), at(45)),
            row(Some(read.clone()), at(30)),
            row(Some(read), at(15)),
        ];
        assert_eq!(
            recovered(&open, &clean, "kubernetes-nodes", None, 3).len(),
            1
        );
    }

    /// A row recorded before comparisons listed what they evaluated
    /// carries no `evaluated` record, so its silence is no evidence: an
    /// alarm open when this lands waits for three rows that looked.
    #[test]
    fn a_row_that_records_no_evaluation_is_no_evidence_of_absence() {
        let open = [alarm("a", KEY, "host-units", Some("boss-gcp"), "open")];
        let bare = |t| {
            let mut r = units_row("boss-gcp", &[], t);
            r["payload"].as_object_mut().unwrap().remove("evaluated");
            r
        };
        let rows = [bare(at(45)), bare(at(40)), bare(at(35))];
        assert!(recovered(&open, &rows, "host-units", Some("boss-gcp"), 3).is_empty());
    }

    /// One SICK comparison per comparator, computed by the comparator
    /// itself — between them they raise every hard class there is.
    fn every_comparators_sick_comparison() -> Vec<(&'static str, Value)> {
        use crate::handlers::estate_compare::{
            compare, compare_door, compare_host, compare_memory, compare_units, compare_volumes,
        };
        vec![
            (
                "node-memory",
                compare_memory(&json!({"scope": "node-memory", "window_minutes": 60,
                    "nodes": [{"id": "w-3", "corrected": 41, "uncorrected": 1, "modules": []}]})),
            ),
            (
                "instance-volumes",
                compare_volumes(&json!({"scope": "instance-volumes", "nodes": [{
                    "id": "boss/pgdata-postgres-0", "namespace": "boss",
                    "claim": "pgdata-postgres-0", "volume": "pvc-93e11a6e",
                    "capacity_bytes": 32_212_254_720_i64, "free_bytes": 1_073_741_824_i64,
                    "scheduled_job": {"id":"boss/boss-pg-backup", "state":"failed",
                        "job_uid":"failed-uid", "cronjob_uid":"cron-uid",
                        "reason":"BackoffLimitExceeded"}}]})),
            ),
            (
                "kubernetes-nodes",
                compare(
                    &[
                        json!({"id": "cp-2", "role": "talos-worker"}),
                        json!({"id": "w-2", "role": "talos-worker"}),
                    ],
                    &json!({"scope": "kubernetes-nodes", "observed_at":"2026-10-30T14:00:00Z",
                        "nodes": [{"id": "cp-2", "ready": false, "disk_gb": 929, "disk_free_gb": 10}],
                        "dispatcher": {"dead_letters": 5, "dead_letters_unrecorded": 2,
                                       "last_unrecorded_dead_letter_unix": 1793368800,
                                       "rules_consumer_lag":{"status":"observed","observed_at_unix":1793368800,
                                           "pending":1001,"ack_pending":12}}}),
                ),
            ),
            (
                "host",
                compare_host(
                    &[json!({"id": "forge", "role": "forge", "roles": ["cluster-operator"]})],
                    &json!({"scope": "host", "nodes": [{"id": "forge", "ready": false,
                        "disk_gb": 437, "disk_free_gb": 10,
                        "ops_credentials": {"state": "not ready: kubeconfig:absent"}}]}),
                ),
            ),
            (
                "host-units",
                compare_units(&json!({"scope": "host-units", "nodes": [{"id": "boss-gcp",
                    "units": [{"unit": "boss-jobs-api.service", "healthy": false}]}]})),
            ),
            (
                "door",
                compare_door(
                    &json!({"scope": "door", "nodes": [{"id": "dev-ssh", "band_s": 900,
                    "halves": [{"half": "lan", "open": false}]}]}),
                ),
            ),
        ]
    }

    /// THE PIN (c11bfb77): every class the raiser can key is raised by
    /// some comparator. A class added to `HARD_CLASSES` — the boot's
    /// `break_glass_unbound` was the one in flight — fails here, by
    /// name, until a comparator produces it AND records evaluating it,
    /// so no class can be raised that recovery has no evidence for.
    #[test]
    fn every_hard_class_is_raised_by_a_comparator() {
        use super::super::estate_alarm::{HARD_CLASSES, hard_finding_keys};
        let raised: std::collections::BTreeSet<String> = every_comparators_sick_comparison()
            .iter()
            .flat_map(|(_, c)| hard_finding_keys(c))
            .filter_map(|k| k.split_once(':').map(|(p, _)| p.to_string()))
            .collect();
        for (field, prefix) in HARD_CLASSES {
            assert!(
                raised.contains(prefix),
                "no comparator raises `{prefix}` (findings field `{field}`): a class \
                 the raiser keys needs a comparator that produces it and lists what \
                 it evaluated, or its alarm can only close on silence"
            );
        }
    }

    /// And every finding a comparator records is one it LISTS as
    /// evaluated — read through `lists_as_evaluated`, not the
    /// present-is-observed shortcut, so a comparator that raises a class
    /// without recording its evaluation fails here, naming the key.
    #[test]
    fn every_finding_a_comparator_records_is_one_it_evaluated() {
        use super::super::estate_alarm::{hard_finding_keys, lists_as_evaluated};
        for (scope, c) in every_comparators_sick_comparison() {
            let keys = hard_finding_keys(&c);
            assert!(!keys.is_empty(), "the {scope} fixture is sick: {c}");
            for key in keys {
                assert!(
                    lists_as_evaluated(&c, &key),
                    "the {scope} comparator raised `{key}` without listing it evaluated: {c}"
                );
            }
        }
    }

    fn a_recovery() -> Recovery {
        Recovery {
            job_id: "fdd10ec8".into(),
            key: KEY.into(),
            scope: "host-units".into(),
            host: Some("boss-gcp".into()),
            retraction: Retraction::Complete {
                slug: "triage".into(),
                step_id: "fdd10ec8-triage".into(),
            },
            clean_at: vec![at(45), at(40), at(35)],
        }
    }

    #[test]
    fn the_close_completes_triage_with_every_field_the_workflow_requires() {
        // infra/platform/workflows/backlog-item.toml, step `triage`:
        // `disposition` (enum, required) and `evidence` (string,
        // required) at done. `stale` is the terminal the three hand
        // closes chose — "the claim no longer holds".
        let m = clear_step_fields(&a_recovery(), 3);
        assert_eq!(m["disposition"], "stale");
        let evidence = m["evidence"].as_str().expect("evidence is a string");
        assert!(evidence.contains(KEY), "names the finding");
        assert!(evidence.contains("boss-gcp"), "names the host");
        assert!(evidence.contains("3 consecutive"), "names N");
        assert!(
            evidence.contains("that evaluated it"),
            "says the N are readings that looked (c11bfb77)"
        );
        for t in [at(45), at(40), at(35)] {
            assert!(
                evidence.contains(&t.to_rfc3339()),
                "names each clean comparison's instant: {}",
                t.to_rfc3339()
            );
        }
        assert_eq!(m["cleared_by"], CLEARED_BY);
        assert_eq!(
            m["recovered_at"],
            at(45).to_rfc3339(),
            "the newest clean comparison's own instant, not the machine's clock"
        );
        let mut keys: Vec<&str> = m.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["cleared_by", "disposition", "evidence", "recovered_at"],
            "its own fields only — the merge door keeps the step's (e39a9d2a)"
        );
    }

    /// The held note carries the recovery instant, who read it, and the
    /// evidence — the three keys a relapse withdraws (f4b0ad41).
    #[test]
    fn the_held_note_carries_the_recovery_instant_and_the_window() {
        let patch = held_patch(&a_recovery(), 3, chrono::Duration::days(7));
        assert_eq!(patch[RECOVERED_AT], at(45).to_rfc3339());
        assert_eq!(patch["recovered_by"], CLEARED_BY);
        let text = patch["recovery"].as_str().expect("a sentence");
        assert!(text.contains(KEY), "{text}");
        assert!(text.contains("HELD OPEN for 7 day(s)"), "{text}");
        let relapse = super::super::common::relapse_patch();
        assert_eq!(
            patch.as_object().map(|m| m.keys().collect::<Vec<_>>()),
            relapse.as_object().map(|m| m.keys().collect::<Vec<_>>()),
        );
    }

    /// The close at the end of a quiet window: the workflow's fields,
    /// the hold said first, and the instant the NOTE carried.
    #[test]
    fn a_held_close_carries_the_instant_it_was_told() {
        let m = held_step_fields(
            &a_recovery(),
            3,
            "held seven days.",
            "2026-09-05T00:00:00+00:00",
        );
        assert_eq!(m["disposition"], "stale");
        assert_eq!(m["cleared_by"], CLEARED_BY);
        assert_eq!(m["recovered_at"], "2026-09-05T00:00:00+00:00");
        let evidence = m["evidence"].as_str().unwrap();
        assert!(evidence.starts_with("held seven days. "), "{evidence}");
        assert!(evidence.contains("3 consecutive"), "{evidence}");
    }

    // ----- the writes, witnessed against a stub jobs API -----

    use crate::handlers::listing_stub::{
        end_state_step_put, step_is_terminal, terminal_step_refusal,
    };
    use axum::response::IntoResponse;
    use axum::{Json, Router, extract::Path, extract::Query, routing::get};
    use std::sync::Mutex;

    type Writes = Arc<Mutex<Vec<(String, Value)>>>;

    /// A jobs API that answers the open-packet listing and the
    /// comparison series from fixtures and records every PUT and
    /// PATCH — the two writes a recovery is.
    async fn stub(open: Vec<Value>, rows: Vec<Value>) -> (String, Writes, Writes) {
        let puts: Writes = Arc::new(Mutex::new(Vec::new()));
        let patches: Writes = Arc::new(Mutex::new(Vec::new()));
        let open_for_puts = open.clone();
        let open = Arc::new(open);
        let rows = Arc::new(rows);
        let app = Router::new()
            .route(
                "/api/jobs",
                get(move |Query(q): Query<Map<String, Value>>| {
                    let open = open.clone();
                    async move {
                        assert_eq!(
                            q.get("status").and_then(Value::as_str),
                            Some("open"),
                            "recovery reads OPEN packets only"
                        );
                        // Answered as the jobs API answers it, behind more
                        // unrelated open items than one page (c5ac71de).
                        Json(crate::handlers::listing_stub::backlog_listing(
                            &open,
                            q.get("metadata_has").and_then(Value::as_str),
                            q.get("limit")
                                .and_then(Value::as_str)
                                .and_then(|l| l.parse().ok()),
                        ))
                    }
                }),
            )
            .route(
                "/api/estate/comparisons",
                get(move |Query(q): Query<Map<String, Value>>| {
                    let rows = rows.clone();
                    async move {
                        assert!(q.contains_key("scope"), "the series read is scoped");
                        Json(json!({"data": *rows}))
                    }
                }),
            )
            .route("/api/jobs/{id}/steps/{step_id}", {
                let puts = puts.clone();
                axum::routing::put(
                    move |Path((id, step_id)): Path<(String, String)>, Json(body): Json<Value>| {
                        let puts = puts.clone();
                        let finished = step_is_terminal(&open_for_puts, &id, &step_id);
                        async move {
                            // A step a person already answered is
                            // refused as the real step API refuses it
                            // (d4698bc2) — this stub used to accept it.
                            if finished {
                                puts.lock()
                                    .unwrap()
                                    .push((format!("{step_id} (409)"), body));
                                return terminal_step_refusal(&step_id);
                            }
                            // The decided end state (e39a9d2a).
                            if let Some(refused) = end_state_step_put(&id, &step_id, &body) {
                                puts.lock()
                                    .unwrap()
                                    .push((format!("{step_id} (409)"), body));
                                return refused;
                            }
                            puts.lock().unwrap().push((step_id, body));
                            axum::http::StatusCode::NO_CONTENT.into_response()
                        }
                    },
                )
            })
            // The step merge door: recorded beside the step PUTs, in
            // order, as `<step>/metadata`.
            .route("/api/jobs/{id}/steps/{step_id}/metadata", {
                let puts = puts.clone();
                axum::routing::patch(
                    move |Path((_, step_id)): Path<(String, String)>, Json(body): Json<Value>| {
                        let puts = puts.clone();
                        async move {
                            puts.lock()
                                .unwrap()
                                .push((format!("{step_id}/metadata"), body));
                            axum::http::StatusCode::NO_CONTENT
                        }
                    },
                )
            })
            .route("/api/jobs/{id}/metadata", {
                let patches = patches.clone();
                axum::routing::patch(move |Path(id): Path<String>, Json(body): Json<Value>| {
                    let patches = patches.clone();
                    async move {
                        patches.lock().unwrap().push((id, body));
                        axum::http::StatusCode::NO_CONTENT
                    }
                })
            });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}"), puts, patches)
    }

    fn firing(comparison: Value) -> InvocationContext {
        InvocationContext {
            event_timestamp: None,
            rule_name: "estate-recover-on-comparison".into(),
            triggering_event_id: "evt-test".into(),
            triggering_topic: "jobs.estate.compared".into(),
            event_payload: comparison,
        }
    }

    /// THE HOLD, pin 1 (backlog f4b0ad41): a recovered alarm is NOT
    /// closed — it stays open, told RECOVERED, with no step written.
    #[tokio::test]
    async fn a_clear_keeps_the_item_open_and_recovered() {
        let (clean, rows) = clean_series();
        let open = vec![alarm(
            "fdd10ec8",
            KEY,
            "host-units",
            Some("boss-gcp"),
            "open",
        )];
        let (base, puts, patches) = stub(open, rows).await;
        EstateRecover::new(&base)
            .invoke(&[], &firing(payload(&clean).clone()))
            .await
            .expect("the note answered");

        assert!(
            puts.lock().unwrap().is_empty(),
            "no step is completed on the clear: {:?}",
            puts.lock().unwrap()
        );
        let patches = patches.lock().unwrap();
        assert_eq!(patches.len(), 1, "one note: {patches:?}");
        assert_eq!(patches[0].0, "fdd10ec8");
        assert_eq!(patches[0].1[RECOVERED_AT], at(45).to_rfc3339());
        assert_eq!(patches[0].1["recovered_by"], CLEARED_BY);
        let text = patches[0].1["recovery"].as_str().expect("a sentence");
        assert!(text.contains("HELD OPEN for 7 day(s)"), "{text}");
    }

    /// The alarm the clear above left: open, told RECOVERED at `told`.
    fn held(id: &str, told: DateTime<Utc>) -> Value {
        let mut a = alarm(id, KEY, "host-units", Some("boss-gcp"), "open");
        a["metadata"][RECOVERED_AT] = json!(told.to_rfc3339());
        a["metadata"]["recovered_by"] = json!(CLEARED_BY);
        a["metadata"]["recovery"] = json!("RECOVERED — ... HELD OPEN for 7 day(s) ...");
        a
    }

    /// The same clean series as [`clean_series`], `days` later.
    fn clean_series_after(days: i64) -> (Value, Vec<Value>) {
        let d = days * 1440;
        let clean = units_row("boss-gcp", &[], at(d + 45));
        let rows = vec![
            clean.clone(),
            units_row("boss-gcp", &[], at(d + 40)),
            units_row("boss-gcp", &[], at(d + 35)),
            units_row("boss-gcp", &[UNIT], at(-5)),
        ];
        (clean, rows)
    }

    /// Inside its window a held alarm is left alone: the comparison
    /// fires every few minutes, and a packet told once is told.
    #[tokio::test]
    async fn a_held_alarm_inside_its_window_writes_nothing() {
        let (clean, rows) = clean_series_after(6);
        let (base, puts, patches) = stub(vec![held("fdd10ec8", at(45))], rows).await;
        EstateRecover::new(&base)
            .invoke(&[], &firing(payload(&clean).clone()))
            .await
            .expect("a hold is not an error");
        assert!(puts.lock().unwrap().is_empty());
        assert!(patches.lock().unwrap().is_empty());
    }

    /// THE HOLD, pin 3: the first comparison at or past the window,
    /// still clean, withdraws the alarm through its triage step, stamped
    /// `cleared_by` (so the raiser re-raises a later persistence) and
    /// carrying the instant it was told.
    #[tokio::test]
    async fn a_quiet_window_withdraws_the_held_alarm() {
        let (clean, rows) = clean_series_after(7);
        let (base, puts, patches) = stub(vec![held("fdd10ec8", at(45))], rows).await;
        EstateRecover::new(&base)
            .invoke(&[], &firing(payload(&clean).clone()))
            .await
            .expect("both writes answered");
        let puts = puts.lock().unwrap();
        assert_eq!(puts.len(), 2, "the merge, then the flip: {puts:?}");
        assert_eq!(puts[0].0, "fdd10ec8-triage/metadata");
        assert_eq!(puts[0].1["disposition"], "stale");
        assert_eq!(puts[0].1["cleared_by"], CLEARED_BY);
        assert_eq!(puts[0].1["recovered_at"], at(45).to_rfc3339());
        let evidence = puts[0].1["evidence"].as_str().unwrap();
        assert!(
            evidence.contains("held this item open 7 day(s)"),
            "{evidence}"
        );
        assert_eq!(puts[1].0, "fdd10ec8-triage");
        assert_eq!(puts[1].1, json!({"status": "completed"}));
        assert!(
            patches.lock().unwrap().is_empty(),
            "the packet already carries recovered_at — the note put it there"
        );
    }

    /// THE HOLD, pin 2: a relapse inside the window is appended to the
    /// held alarm — counted, logged as a relapse — and the note is
    /// withdrawn; nothing is closed and nothing new is filed.
    #[tokio::test]
    async fn a_relapse_in_the_window_appends_to_the_held_alarm() {
        let sick = units_row("boss-gcp", &[UNIT], at(3 * 1440));
        let (base, puts, patches) = stub(vec![held("fdd10ec8", at(45))], vec![sick.clone()]).await;
        EstateRecover::new(&base)
            .invoke(&[], &firing(payload(&sick).clone()))
            .await
            .expect("the append answered");
        assert!(puts.lock().unwrap().is_empty());
        let patches = patches.lock().unwrap();
        assert_eq!(patches.len(), 1, "one append: {patches:?}");
        assert_eq!(patches[0].0, "fdd10ec8");
        assert_eq!(patches[0].1[RECOVERED_AT], Value::Null);
        assert_eq!(patches[0].1["recovery"], Value::Null);
        assert_eq!(patches[0].1[alarm_item::OCCURRENCES], 2);
        assert_eq!(patches[0].1[alarm_item::OCCURRENCE_LOG][0]["relapse"], true);
    }

    // ----- a blind reading relapses when the raiser would raise it -----
    // (backlog 657ef05a)

    const BLIND_KEY: &str = "blind:ops_credentials_absent/forge";

    /// The blind alarm on the forge's host series, held RECOVERED from
    /// `told` and lowered out of the pull by that hold, as the jobs API
    /// serves it.
    fn held_blind(id: &str, told: DateTime<Utc>) -> Value {
        use super::super::common::{HELD_DAYS, HOLD_LOWERING};
        let mut a = alarm(id, BLIND_KEY, "host", Some("forge"), "open");
        a["priority"] = json!("scheduled");
        a["metadata"][RECOVERED_AT] = json!(told.to_rfc3339());
        a["metadata"]["recovered_by"] = json!(CLEARED_BY);
        a["metadata"]["recovery"] = json!("RECOVERED — ... HELD OPEN for 7 day(s) ...");
        a["metadata"][HELD_DAYS] = json!(7);
        a["metadata"][boss_jobs::priority::PRIORITY_CHANGES_KEY] = json!([{
            "from": "urgent", "to": "scheduled",
            "why": format!("{HOLD_LOWERING}: held RECOVERED from {}: ...", told.to_rfc3339()),
        }]);
        a
    }

    /// One pass over the forge's host series: `rows` newest first, the
    /// newest of them the comparison that fires it.
    async fn forge_pass(
        open: Vec<Value>,
        rows: &[Value],
    ) -> (
        crate::handlers::listing_stub::Stub,
        Result<(), HandlerError>,
    ) {
        let total = open.len();
        let stub = crate::handlers::listing_stub::serve(vec![
            ("/api/jobs", json!({ "data": open, "total": total })),
            (
                "/api/estate/comparisons?scope=host&host=forge",
                json!({ "data": rows, "total": rows.len() }),
            ),
        ])
        .await;
        let res = EstateRecover::new(&stub.base)
            .invoke(&[], &firing(payload(&rows[0]).clone()))
            .await;
        (stub, res)
    }

    /// ONE BLIND READING IS WEATHER HERE TOO. `boss-playground/boss-files`
    /// was unmeasured in 14 of 1950 comparisons, never two in a row, each
    /// as a rollout replaced the pod that mounts it; `estate.alarm` raises
    /// on three, and every one of them ended this hold and restored
    /// `urgent`, so the alarm could not close.
    #[tokio::test]
    async fn one_or_two_blind_readings_do_not_end_the_hold() {
        let d = 2 * 1440;
        for states in [
            [UNSEARCHABLE, "present", "present"],
            [UNSEARCHABLE, UNSEARCHABLE, "present"],
            [UNSEARCHABLE, "present", UNSEARCHABLE],
        ] {
            let rows = [
                forge_row(states[0], at(d + 45)),
                forge_row(states[1], at(d + 30)),
                forge_row(states[2], at(d + 15)),
            ];
            let (stub, res) = forge_pass(vec![held_blind("657ef05a", at(45))], &rows).await;
            res.expect("weather is not an error");
            assert_eq!(stub.writes(), Vec::<String>::new(), "{states:?}");
        }
    }

    /// Three in a row is the condition back, by the raiser's own test:
    /// the note is withdrawn, the relapse counted, the priority restored.
    #[tokio::test]
    async fn three_blind_readings_end_the_hold_as_a_relapse() {
        let d = 2 * 1440;
        let rows = [45, 30, 15].map(|m| forge_row(UNSEARCHABLE, at(d + m)));
        let (stub, res) = forge_pass(vec![held_blind("657ef05a", at(45))], &rows).await;
        res.expect("both writes answered");
        let sent = stub.sent();
        assert_eq!(
            stub.writes(),
            [
                "PATCH /api/jobs/657ef05a/metadata",
                "PUT /api/jobs/657ef05a/priority"
            ]
        );
        assert_eq!(sent[0].1.get(RECOVERED_AT), Some(&Value::Null));
        assert_eq!(sent[0].1.get("recovery"), Some(&Value::Null));
        let relapse = &sent[0].1[alarm_item::OCCURRENCE_LOG][0];
        assert_eq!(relapse["relapse"], true);
        assert_eq!(relapse["at"], at(d + 45).to_rfc3339());
        assert!(
            relapse["evidence"]
                .as_str()
                .is_some_and(|e| e.contains("3 consecutive") && e.contains(BLIND_KEY)),
            "says what the withdrawal was judged on: {relapse}"
        );
        // The restored number, as the hold sends it (design 67f17da0 D5).
        assert_eq!(sent[1].1["priority"], 800);
    }

    /// Past the window a blink still closes nothing — the close waits for
    /// three readings that looked — and it no longer restarts the window.
    #[tokio::test]
    async fn a_blink_past_the_window_delays_the_close_and_does_not_restart_it() {
        let d = 7 * 1440;
        let mut rows = vec![
            forge_row(UNSEARCHABLE, at(d + 60)),
            forge_row("present", at(d + 45)),
            forge_row("present", at(d + 30)),
        ];
        let (stub, res) = forge_pass(vec![held_blind("657ef05a", at(45))], &rows).await;
        res.expect("weather is not an error");
        assert_eq!(stub.writes(), Vec::<String>::new());

        for (m, closes) in [(75, false), (90, false), (105, true)] {
            rows.insert(0, forge_row("present", at(d + m)));
            let (stub, res) = forge_pass(vec![held_blind("657ef05a", at(45))], &rows).await;
            res.expect("the pass answered");
            let expected: &[&str] = if closes {
                &[
                    "PATCH /api/jobs/657ef05a/steps/657ef05a-triage/metadata",
                    "PUT /api/jobs/657ef05a/steps/657ef05a-triage",
                ]
            } else {
                &[]
            };
            assert_eq!(stub.writes(), expected, "at +{m}");
        }
    }

    /// A SERIES THAT CANNOT BE READ ENDS NO HOLD ON BLINDNESS, and says
    /// so: the pass is an error, redelivered. Leaving the note is the safe
    /// side — the hold can close only on three clean rows of the same read
    /// — where withdrawing it would record a relapse nobody read. A HARD
    /// finding on the same comparison is a reading: withdrawn regardless.
    #[tokio::test]
    async fn an_unreadable_series_withdraws_the_hard_note_and_not_the_blind_one() {
        let d = 2 * 1440;
        let mut row = forge_row(UNSEARCHABLE, at(d + 45));
        row["payload"]["findings"]["disk_tight"] = json!([{"id": "forge", "free_gb": 3}]);
        let mut hard = held_blind("e1fea3b2", at(45));
        hard["metadata"]["estate_finding"] = json!("disk_tight:forge");
        let open = vec![held_blind("657ef05a", at(45)), hard];
        let stub = crate::handlers::listing_stub::serve(vec![(
            "/api/jobs",
            json!({ "data": open, "total": 2 }),
        )])
        .await;
        stub.refuse("GET /api/estate/comparisons");
        let res = EstateRecover::new(&stub.base)
            .invoke(&[], &firing(payload(&row).clone()))
            .await;
        assert!(matches!(res, Err(HandlerError::Downstream(_))), "{res:?}");
        assert_eq!(
            stub.writes(),
            [
                "PATCH /api/jobs/e1fea3b2/metadata",
                "PUT /api/jobs/e1fea3b2/priority"
            ]
        );
    }

    /// The live shape, a claim no pod mounts for one `instance-volumes`
    /// pass, on that host-less series.
    #[tokio::test]
    async fn a_claim_unmounted_for_one_rollout_keeps_its_hold() {
        let d = 2 * 1440;
        let key = "blind:disk_tight/boss-playground/boss-files";
        let row = |mounted: bool, m: i64| {
            let id = "boss-playground/boss-files";
            let (unmeasured, evaluated) = if mounted {
                (json!([]), json!([id]))
            } else {
                (
                    json!([{"id": id, "state": "no kubelet reports it"}]),
                    json!([]),
                )
            };
            recorded(
                json!({"findings": {"disk_tight": [], "disk_unmeasured": unmeasured},
                       "evaluated": {"disk_tight": evaluated}}),
                "instance-volumes",
                at(d + m),
            )
        };
        let mut held = held_blind("657ef05a", at(45));
        held["metadata"]["estate_finding"] = json!(key);
        held["metadata"]["scope"] = json!("instance-volumes");
        held["metadata"].as_object_mut().unwrap().remove("host");
        for (blind, writes) in [(1, 0), (3, 2)] {
            let rows: Vec<Value> = (0..4).map(|i| row(i >= blind, 60 - 15 * i)).collect();
            let stub = crate::handlers::listing_stub::serve(vec![
                ("/api/jobs", json!({ "data": [held], "total": 1 })),
                (
                    "/api/estate/comparisons?scope=instance-volumes",
                    json!({ "data": rows, "total": 4 }),
                ),
            ])
            .await;
            EstateRecover::new(&stub.base)
                .invoke(&[], &firing(payload(&rows[0]).clone()))
                .await
                .expect("the pass answered");
            assert_eq!(stub.writes().len(), writes, "{blind} blind in a row");
        }
    }

    /// The shipped row declares the seven-day hold of David's decision
    /// rather than leaving it to the default.
    #[test]
    fn the_shipped_rule_declares_a_seven_day_hold() {
        let raw =
            boss_dispatcher::rules::registry::parse_raw_path(boss_testing::dispatcher_rules_dir())
                .expect("parse the shipped rule registry");
        let declared: Vec<&str> = raw
            .rules
            .iter()
            .flat_map(|r| r.do_steps.iter())
            .filter(|d| d.handler == "estate.recover")
            .filter_map(|d| d.args.get(super::super::common::HOLD_DAYS))
            .map(|v| v.trim())
            .collect();
        assert_eq!(declared, ["7"]);
    }

    /// The window is the rule's: a declared `hold_days` shortens it, and
    /// a malformed one refuses the firing by name before any write.
    #[tokio::test]
    async fn the_window_is_the_rules_hold_days() {
        use boss_dispatcher::rules::expr::Value as Arg;
        let (clean, rows) = clean_series_after(2);
        let (base, puts, _) = stub(vec![held("fdd10ec8", at(45))], rows).await;
        let handler = EstateRecover::new(&base);
        handler
            .invoke(
                &[(super::super::common::HOLD_DAYS.into(), Arg::Int(2))],
                &firing(payload(&clean).clone()),
            )
            .await
            .expect("both writes answered");
        assert_eq!(puts.lock().unwrap().len(), 2, "two days is a passed window");
        let refused = handler
            .invoke(
                &[(super::super::common::HOLD_DAYS.into(), Arg::Int(0))],
                &firing(payload(&clean).clone()),
            )
            .await;
        assert!(
            matches!(refused, Err(HandlerError::Permanent(_))),
            "{refused:?}"
        );
    }

    /// THE OPEN-ALARM READ ASKS ONLY FOR ESTATE PACKETS (backlog
    /// c5ac71de). Unfiltered, it counted every open backlog-item, and an
    /// alarm past the first page "waited for the next firing" — which
    /// reads the same page, so it waited for good. The stub answers as
    /// the jobs API does, the alarm behind more unrelated open items than
    /// the page holds; a recovered series must still close it.
    #[tokio::test]
    async fn a_backlog_past_one_page_does_not_hide_a_recovered_alarm() {
        use crate::handlers::listing_stub::UNRELATED_BACKLOG;
        const {
            assert!(
                UNRELATED_BACKLOG > DEDUP_PAGE,
                "the fixture outgrows a page"
            )
        };
        let (clean, rows) = clean_series();
        let open = vec![alarm(
            "fdd10ec8",
            KEY,
            "host-units",
            Some("boss-gcp"),
            "open",
        )];
        let (base, _, patches) = stub(open, rows).await;
        EstateRecover::new(&base)
            .invoke(&[], &firing(payload(&clean).clone()))
            .await
            .expect("the note answered");
        let patches = patches.lock().unwrap();
        assert_eq!(
            patches.len(),
            1,
            "found past the page and held: {patches:?}"
        );
        assert_eq!(patches[0].0, "fdd10ec8");
        assert_eq!(patches[0].1[RECOVERED_AT], at(45).to_rfc3339());
    }

    /// The alarm after a person triaged it: `triage` completed with
    /// `disposition`, and the routed step at `status`.
    fn routed(id: &str, disposition: &str, slug: &str, status: &str) -> Value {
        let mut a = alarm(id, KEY, "host-units", Some("boss-gcp"), "open");
        a["steps"][1]["status"] = json!("completed");
        a["steps"][1]["metadata"]["disposition"] = json!(disposition);
        a["steps"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": format!("{id}-{slug}"), "spec_slug": slug, "status": status,
                         "metadata": {"authority_role": "platform-admin", "agent_profile": "builder"}}));
        a
    }

    fn clean_series() -> (Value, Vec<Value>) {
        let clean = units_row("boss-gcp", &[], at(45));
        let rows = vec![
            clean.clone(),
            units_row("boss-gcp", &[], at(40)),
            units_row("boss-gcp", &[], at(35)),
            units_row("boss-gcp", &[UNIT], at(-5)),
        ];
        (clean, rows)
    }

    /// Backlog a2d8bad3 — the estate shape of a6a4ae18: e1fea3b2
    /// (disk_tight:w-1) and c6c797cd were triaged to `build`, and the
    /// machine's only exit was the triage step a person had already
    /// completed. Now it withdraws at the ready build step, stamped, so
    /// the raiser reads it as a machine clear and re-raises a relapse —
    /// once its hold window has passed (f4b0ad41).
    #[tokio::test]
    async fn a_recovered_alarm_routed_to_build_closes_at_its_build_step() {
        let (clean, rows) = clean_series_after(7);
        let mut routed = routed("e1fea3b2", "build", "build", "ready");
        routed["metadata"][RECOVERED_AT] = json!(at(45).to_rfc3339());
        let (base, puts, patches) = stub(vec![routed], rows).await;
        EstateRecover::new(&base)
            .invoke(&[], &firing(payload(&clean).clone()))
            .await
            .expect("both writes answered");
        let puts = puts.lock().unwrap();
        assert_eq!(puts.len(), 2, "one step completion, two writes: {puts:?}");
        assert_eq!(
            puts[0].0, "e1fea3b2-build/metadata",
            "the step the packet waits on"
        );
        assert_eq!(puts[0].1["disposition"], "stale");
        assert_eq!(puts[0].1["cleared_by"], CLEARED_BY);
        assert!(
            puts[0].1.get("agent_profile").is_none(),
            "the step's own keys are not re-sent: the merge door keeps them"
        );
        assert_eq!(puts[0].1["recovered_at"], at(45).to_rfc3339());
        assert_eq!(puts[1].0, "e1fea3b2-build");
        assert_eq!(puts[1].1, json!({"status": "completed"}));
        assert!(patches.lock().unwrap().is_empty());
    }

    /// A route the machine may not complete — the design route here —
    /// is TOLD: no step write, one packet note saying RECOVERED and why
    /// it is still open.
    #[tokio::test]
    async fn a_recovery_hold_ends_on_a_design_routed_estate_alarm_without_completing_it() {
        let (clean, rows) = clean_series();
        let mut alarm = routed("d1", "design", "draft-design", "ready");
        alarm["metadata"][RECOVERED_AT] = json!(at(40).to_rfc3339());
        alarm["metadata"]["held_days"] = json!(7);
        let (base, puts, patches) = stub(vec![alarm], rows).await;
        EstateRecover::new(&base)
            .invoke(&[], &firing(payload(&clean).clone()))
            .await
            .unwrap();
        assert!(puts.lock().unwrap().is_empty());
        let patches = patches.lock().unwrap();
        assert_eq!(patches.len(), 1, "{patches:?}");
        assert_eq!(patches[0].1.get("held_days"), Some(&Value::Null));
        assert!(
            patches[0].1["recovery"]
                .as_str()
                .unwrap()
                .contains("HOLD ENDED")
        );
    }

    #[tokio::test]
    async fn a_recovered_alarm_routed_to_design_is_told_not_closed() {
        let (clean, rows) = clean_series();
        let (base, puts, patches) =
            stub(vec![routed("d1", "design", "draft-design", "ready")], rows).await;
        EstateRecover::new(&base)
            .invoke(&[], &firing(payload(&clean).clone()))
            .await
            .expect("the note answered");
        assert!(puts.lock().unwrap().is_empty(), "no step completed");
        let patches = patches.lock().unwrap();
        assert_eq!(patches.len(), 1, "one note");
        assert_eq!(patches[0].0, "d1");
        assert_eq!(patches[0].1["recovered_at"], at(45).to_rfc3339());
        assert_eq!(patches[0].1["recovered_by"], CLEARED_BY);
        let text = patches[0].1["recovery"].as_str().expect("a sentence");
        assert!(text.contains(KEY), "{text}");
        assert!(text.contains("`design`"), "{text}");
    }

    /// The comparison fires every few minutes: a packet already told is
    /// not told again on every tick.
    #[test]
    fn an_alarm_already_told_it_recovered_is_not_told_again() {
        let (_, rows) = clean_series();
        let mut a = routed("d1", "design", "draft-design", "ready");
        assert_eq!(
            recovered(&[a.clone()], &rows, "host-units", Some("boss-gcp"), 3).len(),
            1
        );
        a["metadata"]["recovered_at"] = json!(at(45).to_rfc3339());
        assert!(recovered(&[a], &rows, "host-units", Some("boss-gcp"), 3).is_empty());
    }

    /// And a packet told RECOVERED whose finding is back must stop
    /// saying so — a troubled packet must look troubled.
    #[tokio::test]
    async fn a_relapse_withdraws_the_recovery_note() {
        let sick = units_row("boss-gcp", &[UNIT], at(60));
        let mut a = routed("d1", "design", "draft-design", "ready");
        a["metadata"]["recovered_at"] = json!(at(45).to_rfc3339());
        a["metadata"]["recovery"] = json!("RECOVERED — ...");
        let (base, puts, patches) = stub(vec![a], vec![sick.clone()]).await;
        EstateRecover::new(&base)
            .invoke(&[], &firing(payload(&sick).clone()))
            .await
            .expect("the withdrawal answered");
        assert!(puts.lock().unwrap().is_empty());
        let patches = patches.lock().unwrap();
        assert_eq!(patches.len(), 1, "one withdrawal");
        assert_eq!(patches[0].0, "d1");
        for (key, withdrawn) in super::super::common::relapse_patch().as_object().unwrap() {
            assert_eq!(&patches[0].1[key], withdrawn, "{key}: {patches:?}");
        }
        // The relapse is an occurrence on the alarm (backlog f4b0ad41).
        assert_eq!(patches[0].1[alarm_item::OCCURRENCES], 2);
        assert_eq!(patches[0].1[alarm_item::OCCURRENCE_LOG][0]["relapse"], true);
    }

    #[tokio::test]
    async fn a_still_present_finding_writes_nothing() {
        let sick = units_row("boss-gcp", &[UNIT], at(45));
        let rows = vec![
            sick.clone(),
            units_row("boss-gcp", &[UNIT], at(40)),
            units_row("boss-gcp", &[UNIT], at(35)),
        ];
        let open = vec![alarm(
            "fdd10ec8",
            KEY,
            "host-units",
            Some("boss-gcp"),
            "open",
        )];
        let (base, puts, patches) = stub(open, rows).await;
        let handler = EstateRecover::new(&base);

        handler
            .invoke(&[], &firing(payload(&sick).clone()))
            .await
            .expect("a no-op is not an error");

        assert!(puts.lock().unwrap().is_empty());
        assert!(patches.lock().unwrap().is_empty());
    }

    /// Backlog d4698bc2: an open-alarm listing with no `data` array read
    /// as "no alarms on this series", so the pass returned healthy and
    /// every recovered alarm stayed open with nothing saying why. It
    /// now refuses by name and the firing is redelivered.
    #[tokio::test]
    async fn an_open_alarm_read_with_no_data_array_refuses_and_writes_nothing() {
        use crate::handlers::listing_stub::{assert_refused_by_name, no_data_array, serve};
        let (clean, _) = clean_series();
        let stub = serve(vec![(
            "/api/jobs?metadata_has=estate_finding",
            no_data_array(),
        )])
        .await;
        let res = EstateRecover::new(&stub.base)
            .invoke(&[], &firing(payload(&clean).clone()))
            .await;
        assert_eq!(stub.writes(), Vec::<String>::new());
        assert_refused_by_name(res, "the open-alarm read");
    }

    /// And the series itself: a comparisons read with no `data` array
    /// read as zero rows — too few to judge, so the alarm silently
    /// stayed open. No series is not "not enough evidence yet".
    #[tokio::test]
    async fn a_comparisons_read_with_no_data_array_refuses_and_writes_nothing() {
        use crate::handlers::listing_stub::{assert_refused_by_name, no_data_array, serve};
        let (clean, _) = clean_series();
        let open = alarm("fdd10ec8", KEY, "host-units", Some("boss-gcp"), "open");
        let stub = serve(vec![
            (
                "/api/jobs?metadata_has=estate_finding",
                json!({ "data": [open], "total": 1 }),
            ),
            ("/api/estate/comparisons", no_data_array()),
        ])
        .await;
        let res = EstateRecover::new(&stub.base)
            .invoke(&[], &firing(payload(&clean).clone()))
            .await;
        assert_eq!(stub.writes(), Vec::<String>::new());
        assert_refused_by_name(res, "the comparisons read");
    }

    /// Recovery reads the host's OWN series, as the raiser now does
    /// (backlog 111996f5). A disk_tight alarm on boss-gcp, whose
    /// comparisons come once a day, recovers on its three clean days —
    /// but a page of the host SCOPE is twenty rows of forge's
    /// fifteen-minute series, so read that way it never held three of
    /// boss-gcp's rows and the alarm could only ever be closed by hand.
    #[tokio::test]
    async fn a_daily_hosts_alarm_recovers_behind_a_busy_neighbour() {
        use crate::handlers::listing_stub::serve;
        let row = |host: &str, observed: DateTime<Utc>| {
            json!({
                "event_id": "e", "timestamp": observed.to_rfc3339(), "source": "jobs",
                "kind": "jobs.estate.compared",
                "payload": {"scope": "host", "host": host, "observed_at": observed.to_rfc3339(),
                            "findings": {"disk_tight": [], "not_ready": []},
                            "evaluated": {"disk_tight": [host], "not_ready": [host]}},
            })
        };
        // Three clean days of boss-gcp after the raise, newest first,
        // and the day after them forge's fifteen-minute rows.
        let gcp: Vec<Value> = (1..=3)
            .rev()
            .map(|d| row("boss-gcp", at(d * 1440)))
            .collect();
        let forge: Vec<Value> = (0..20)
            .map(|i| row("forge", at(3 * 1440 + 300 - 15 * i)))
            .collect();
        let open = alarm(
            "b0550c9e",
            "disk_tight:boss-gcp",
            "host",
            Some("boss-gcp"),
            "open",
        );
        let stub = serve(vec![
            ("/api/jobs", json!({ "data": [open], "total": 1 })),
            (
                "/api/estate/comparisons?scope=host&host=boss-gcp",
                json!({ "data": gcp, "total": 3 }),
            ),
            (
                "/api/estate/comparisons?scope=host",
                json!({ "data": forge, "total": 400 }),
            ),
        ])
        .await;
        EstateRecover::new(&stub.base)
            .invoke(&[], &firing(payload(&gcp[0]).clone()))
            .await
            .expect("the pass completes");
        assert_eq!(
            stub.writes(),
            vec!["PATCH /api/jobs/b0550c9e/metadata".to_string()],
            "the recovered alarm is held open RECOVERED (f4b0ad41)"
        );
    }

    /// The stub answers a close aimed at a step a person already
    /// answered the way the real step API does — 409, recorded — so a
    /// handler that regressed to writing the completed triage fails
    /// here instead of on every live pass (backlog d4698bc2; the
    /// regression itself was a2d8bad3).
    #[tokio::test]
    async fn the_stub_refuses_a_write_to_a_finished_step_as_the_step_api_does() {
        let (_, rows) = clean_series();
        let (base, puts, _) = stub(vec![routed("e1fea3b2", "build", "build", "ready")], rows).await;
        let answer = reqwest::Client::new()
            .put(format!("{base}/api/jobs/e1fea3b2/steps/e1fea3b2-triage"))
            .json(&json!({ "status": "completed" }))
            .send()
            .await
            .unwrap();
        assert_eq!(answer.status(), 409);
        let puts = puts.lock().unwrap();
        assert_eq!(puts.len(), 1);
        assert_eq!(puts[0].0, "e1fea3b2-triage (409)");
    }

    #[tokio::test]
    async fn an_unscoped_payload_is_not_a_comparison() {
        let (base, puts, _) = stub(vec![], vec![]).await;
        let handler = EstateRecover::new(&base);
        handler
            .invoke(&[], &firing(json!({"hello": "world"})))
            .await
            .expect("ignored, not failed");
        assert!(puts.lock().unwrap().is_empty());
    }
}
