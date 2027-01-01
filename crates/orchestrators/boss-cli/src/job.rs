//! `boss job` — read, file, and patch packets without hand-building
//! the HTTP that talks about them.
//!
//! WHY THIS IS A VERB. Counted on 2026-08-30, one session: ~23
//! hand-typed `curl` invocations against the jobs API, each carrying
//! the `x-boss-user` header inline (514b39d8). Every one of those is a
//! chance at the two failure classes this crate keeps re-learning:
//!
//! - THE WRONG ACTOR READS AS AN EMPTY SYSTEM. A misspelled role or a
//!   missing header does not error — the API deliberately returns an
//!   empty collection, which once read as catastrophic data loss.
//!   A verb carries the one correct identity; a fresh curl carries
//!   whatever was typed.
//! - THE 422 DANCE. `POST /api/jobs` reports ONE missing envelope
//!   field per 422 (f5dd5167), so filing a packet by hand is three
//!   round-trips of guessing. `file` defaults the whole envelope.
//!
//! CONFIRMATION OVER STATUS CODES, everywhere. This same session hit
//! two silent 204 no-ops — a step PUT carrying an unknown field name,
//! and the write-once class (a07cfddd) — so no action here reports
//! success from a status code: `file` re-reads the packet it created,
//! and `patch` re-reads and FAILS unless every key it sent is now
//! actually on the packet.
//!
//! DELIBERATELY EXCLUDED: step completion (three verbs already own
//! their steps, and a generic step-writer would grade its own
//! homework), and the full-body job PUT — a read-modify-write replace
//! that has corrupted the system of record before. Not wrapped;
//! wrapping it would make it convenient.

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

/// A full job id as the API expects it: 36 chars, dashed. Anything
/// else goes through list-and-match resolution. One definition, in core,
/// which the release door also asks (backlog ed8e5c85).
pub(crate) use boss_jobs::car_release::looks_like_uuid;

pub(crate) async fn read_publish_source_gate(
    source_sha: &str,
    control: Option<(&str, uuid::Uuid)>,
) -> Result<()> {
    use boss_jobs::publish_source_gate::{
        GateReadFailure, SourceGateCheck, SourceMainGate, decode_gate_list_response,
        read_source_gate_with,
    };

    let source = SourceMainGate::new("origin/main", source_sha)
        .context("the publish source must be a full lowercase SHA")?;
    let control = control
        .map(|(sha, gate)| {
            if sha == source_sha || gate.is_nil() {
                bail!("the positive control needs a different source and a known gate");
            }
            let source = SourceMainGate::new("origin/main", sha)
                .context("the positive control source must be a full lowercase SHA")?;
            Ok((source, gate))
        })
        .transpose()?;
    let bound_control = control.as_ref().map(|(source, gate)| (source, *gate));
    let http = crate::sor_client::machine_client_with(
        reqwest::Client::builder().timeout(std::time::Duration::from_secs(15)),
    )?;
    let base = crate::sor_client::jobs_base()?;
    let url = format!("{}/api/jobs", base.trim_end_matches('/'));
    let viewer = crate::identity::header(&crate::identity::reader());
    let observed_at = boss_clock_client::ClockClient::now(&boss_clock_client::WallClockClient)
        .await
        .now;
    let observed = read_source_gate_with(&source, bound_control, observed_at, async |source| {
        let response = http
            .get(&url)
            .header("x-boss-user", &viewer)
            .query(&source.list_query())
            .send()
            .await
            .map_err(|error| {
                let detail = match error.downcast::<reqwest::Error>() {
                    Ok(error) => error.without_url().to_string(),
                    Err(error) => error.to_string(),
                };
                GateReadFailure::Unavailable(detail)
            })?;
        decode_gate_list_response(response).await
    })
    .await;
    let evidence = observed.into_approval_evidence();
    println!("{}", serde_json::to_string(&evidence)?);
    match evidence.source_gate_check {
        SourceGateCheck::NoKnownFailure => Ok(()),
        SourceGateCheck::KnownFailure => {
            bail!("the exact-source full main gate recorded a failure")
        }
        SourceGateCheck::Unavailable => {
            bail!("the exact-source full main gate evidence is unavailable")
        }
    }
}

/// Resolve a job reference against fetched rows, in `boss job`'s own
/// vocabulary. The matching semantics live in `prove::matching_jobs`
/// — shared, not copied — but the refusals speak about jobs of any
/// kind, because that is what this verb sees.
pub(crate) fn resolve<'a>(rows: &'a [Value], given: &str) -> Result<&'a Value> {
    let matches = crate::prove::matching_jobs(rows, given);
    match matches.len() {
        1 => Ok(matches[0]),
        0 => {
            if given.len() < 8 && !given.contains('/') {
                bail!(
                    "{given:?} is too short to resolve — give at least 8 characters \
                     of the id, the full uuid, or the branch exactly"
                );
            }
            bail!("no job matches {given:?} in the fetched rows")
        }
        n => {
            // LIST THEM, never pick one. And read the id and the name
            // through `envelope`, so a row that spells them `job_id` /
            // `job_title` is listed rather than rendered as `?  ?` —
            // which is a refusal the reader cannot act on.
            let mut listed = String::new();
            for m in &matches {
                listed.push_str(&format!(
                    "\n  {}  {}",
                    crate::envelope::job_id(m).unwrap_or("?"),
                    crate::envelope::job_title(m).unwrap_or("?")
                ));
            }
            bail!("{n} jobs match {given:?} — say which:{listed}")
        }
    }
}

/// The envelope `POST /api/jobs` actually requires, learned one 422 at
/// a time (f5dd5167). Explicit values win; everything else lands.
///
/// No `opened_on`: the create handler injects it off the authoritative
/// (sim-aware) clock AND stamps the precise filing instant beside it as
/// `metadata.opened_at` — but only when the clock owns the date. This
/// envelope used to send the caller's `today`, which read as a
/// deliberate (backdated) date and silenced the stamp on every packet
/// `boss job file` / `boss ops` filed, so timing one meant reading its
/// event stream (backlog a7a07ffb, 2026-09-15).
pub(crate) fn envelope(
    kind: &str,
    title: &str,
    priority: Option<&str>,
    subject_id: Option<&str>,
    owner_id: &str,
    metadata: Option<Value>,
) -> Value {
    json!({
        "kind": kind,
        "title": title,
        "tags": [],
        "subject": {
            "id": subject_id.unwrap_or("bosspipeline"),
            "subject_kind": "custom",
        },
        "owner_id": owner_id,
        "status": "open",
        "priority": priority.map_or_else(|| json!("standard"), filed_priority),
        "metadata": metadata.unwrap_or_else(|| json!({})),
    })
}

/// PURE: a `--priority` token as a filing sends it. A decimal token goes
/// as the JSON NUMBER it is; any other token as the text typed, so a band
/// name or a stored word reaches the wire exactly as before and a word is
/// not turned into a number here (that is the writers car's, design
/// 67f17da0 D4). The wire's typed reader refuses a number in quotes, so
/// `--priority 650` sent as "650" answered 422 at the create and was
/// logged on a follow-up as a priority nothing reads (review 48d91cdd
/// F1, 2026-12-18). Range is the server's to judge: 1001 goes as 1001
/// and is refused naming the range.
pub(crate) fn filed_priority(token: &str) -> Value {
    let t = token.trim();
    match t.parse::<u64>() {
        Ok(n) if t.bytes().all(|b| b.is_ascii_digit()) => json!(n),
        _ => json!(token),
    }
}

/// One list line: 8-char id, kind, status, title — cut to `width` so a
/// narrow terminal shows one job per line instead of a wrapped mess.
pub(crate) fn list_line(row: &Value, width: usize) -> String {
    // Through `envelope`, so one definition of "where the id is" serves
    // every row shape this verb can be handed.
    let id = crate::envelope::job_id(row).unwrap_or("????????");
    let line = format!(
        "{}  {}  {}  {}",
        &id[..8.min(id.len())],
        row.get("kind").and_then(Value::as_str).unwrap_or("?"),
        row.get("status").and_then(Value::as_str).unwrap_or("?"),
        crate::envelope::job_title(row).unwrap_or("?")
    );
    fit(&line, width)
}

pub(crate) fn fit(s: &str, width: usize) -> String {
    if s.chars().count() <= width {
        return s.to_string();
    }
    let cut: String = s.chars().take(width.saturating_sub(3)).collect();
    format!("{cut}...")
}

/// The packet, for a person, in a shape that is THIS VERB's contract
/// rather than the endpoint's envelope (backlog d44f6152).
///
/// It answers the three questions actually asked of a packet:
///
/// 1. WHAT KIND OF PACKET IS THIS — kind plus the protocol version it
///    is pinned to. The version is load-bearing: without it a step slug
///    cannot be resolved against the Workflow row this packet is
///    actually running, and in-flight packets stay pinned to the
///    version they were admitted under.
/// 2. WHICH STEP IS READY AND WHO OWNS IT — every step by `spec_slug`
///    (the stable handle; `title` is prose that gets reworded between
///    versions), its kind, its holder, and the `authority_role` that
///    says who may complete it. The ready/active one is marked.
/// 3. WHAT DOES IT LINK TO — one line per metadata key, value fitted.
///
/// THE METADATA IS KEYS-WITH-PREVIEWS, NOT A DUMP. A 4 KB `claim` used
/// to push the steps off the screen. Every key still appears, so an
/// absence here is a real absence, and the line naming `--json` says
/// where the untouched copy is — a reduction that hides where the full
/// record went is the defect CLAUDE.md §Diagnosis describes.
///
/// Reads every shape through [`crate::envelope`]: the id, the steps and
/// the receipt each have ONE definition there, so this renderer cannot
/// mis-key a row the way fifteen throwaway parsers did.
pub(crate) fn render_packet(job: &Value, width: usize) -> String {
    let g = |k: &str| job.get(k).and_then(Value::as_str).unwrap_or("-");
    // Read as served, word or number (design 67f17da0 D3, 2026-12-09).
    let priority = boss_core::priority::spelt(&job["priority"]).unwrap_or_else(|| "-".into());
    let version = job
        .get("workflow_version")
        .and_then(Value::as_i64)
        .map(|v| format!(" v{v}"))
        .unwrap_or_default();
    let mut out = format!(
        "{}\n{}{}   status {}   priority {}   opened {}\n{}\nowner {}   subject {}/{}\n",
        crate::envelope::job_id(job).unwrap_or("-"),
        g("kind"),
        version,
        g("status"),
        priority,
        g("opened_on"),
        crate::envelope::job_title(job).unwrap_or("-"),
        g("owner_id"),
        job.pointer("/subject/subject_kind")
            .and_then(Value::as_str)
            .unwrap_or("-"),
        job.pointer("/subject/id")
            .and_then(Value::as_str)
            .unwrap_or("-"),
    );
    if let Some(outcome) = boss_jobs::effective_company_outcome(
        g("kind"),
        job.get("metadata")
            .and_then(|metadata| metadata.get(boss_jobs::COMPANY_OUTCOME_KEY)),
    ) {
        let label = format!("company outcome {}", outcome.escape_debug());
        out.push_str(&fit(&label, width));
        out.push('\n');
    }

    let steps = crate::envelope::steps(job);
    if !steps.is_empty() {
        let lines: Vec<crate::envelope::StepLine> = steps
            .iter()
            .map(|s| crate::envelope::step_line(s))
            .collect();
        let sw = lines
            .iter()
            .map(|l| l.slug.chars().count())
            .max()
            .unwrap_or(0);
        let kw = lines
            .iter()
            .map(|l| l.kind.chars().count())
            .max()
            .unwrap_or(0);
        let stw = lines
            .iter()
            .map(|l| l.status.chars().count())
            .max()
            .unwrap_or(0);
        // The holder column is padded too, so the authority that follows
        // it lands in one column instead of sliding per row.
        let aw = lines
            .iter()
            .map(|l| l.assignee.as_deref().unwrap_or("—").chars().count())
            .max()
            .unwrap_or(0);
        out.push_str(&format!(
            "\nsteps ({})   * = where the packet is now\n",
            lines.len()
        ));
        for l in &lines {
            let authority = l
                .authority_role
                .as_deref()
                .map(|r| format!("  authority {r}"))
                .unwrap_or_default();
            let row = format!(
                "  {} {:stw$}  {:sw$}  {:kw$}  {:aw$}{}",
                if l.now { '*' } else { ' ' },
                l.status,
                l.slug,
                l.kind,
                l.assignee.as_deref().unwrap_or("—"),
                authority,
            );
            // `trim_end` before fitting: a step with no authority would
            // otherwise carry the holder column's padding as trailing
            // blanks, which diff tools and copy-paste both pick up.
            out.push_str(&fit(row.trim_end(), width));
            out.push('\n');
        }
    }

    if let Some(notice) = run_delivery_notice(job, &steps) {
        out.push_str(&format!("\n{}\n", fit(notice, width)));
    }
    if g("kind") == "ops-request"
        && let Some(execution) = boss_jobs::ops_execution::of_packet(job)
    {
        out.push_str(&format!(
            "\n{}\n",
            fit(&ops_execution_line(&execution), width)
        ));
    }

    // A gate receipt, when the packet carries one. A verdict must name
    // what failed (CLAUDE.md §Diagnosis), so a red lists its fails here
    // rather than sending the reader to re-derive them.
    if let Some((step, r)) = crate::envelope::receipt(job) {
        // The head gets its own line and is never shortened: a sha is
        // for copying, and a truncated one invites the hand-authored
        // half-sha that memory `never-write-a-sha-you-did-not-read` is
        // about. Everything else fits on one line.
        out.push_str(&format!(
            "\nreceipt (on \"{step}\")\n    {}   mode {}   {} check(s), {} fail(s)\n    head {}\n",
            r.verdict,
            r.mode,
            r.checks,
            r.fails.len(),
            r.head,
        ));
        for f in &r.fails {
            out.push_str(&fit(&format!("    {f}"), width));
            out.push('\n');
        }
    }

    let md = job.get("metadata").cloned().unwrap_or_else(|| json!({}));
    let keys = crate::envelope::metadata_lines(&md, width.saturating_sub(4));
    out.push_str(&format!(
        "\nmetadata ({} key(s))   values fitted — --json prints the full copy\n",
        keys.len()
    ));
    for k in keys {
        out.push_str(&format!("    {k}\n"));
    }
    out
}

/// Display how the verb ended alongside the terminal its pinned protocol recorded.
fn ops_execution_line(execution: &boss_jobs::ops_execution::Execution) -> String {
    use boss_jobs::ops_execution::{Effect, Execution, NOT_YET_EXIT};

    let result = match execution {
        Execution::Refused { .. } => "refused before invocation".to_string(),
        Execution::Answered { effect } => {
            let qualification = match effect {
                Effect::Shown(_) => ", effect shown",
                Effect::Unproven(_) => ", effect not shown",
                Effect::Unread(_) => ", effect unread",
                Effect::Undeclared => "",
            };
            format!("exit 0{qualification}")
        }
        e if e.not_yet() => format!("not yet (exit {NOT_YET_EXIT})"),
        Execution::Failed {
            exit,
            timed_out: true,
        } => format!("failed (exit {exit}, wrapper timed out)"),
        Execution::Failed { exit, .. } => format!("failed (exit {exit})"),
        Execution::Indeterminate {
            raw: Some(raw),
            cause,
        } => format!("indeterminate ({cause}, recorded exit {raw:?})"),
        Execution::Indeterminate { raw: None, cause } => format!("indeterminate ({cause})"),
    };
    format!("Execution result  {result}")
}

/// Read the terminal already on the run. A legacy delivered result with
/// no bound receipt needs reconciliation (dd49f300, design a0951d90).
/// The report's free text and an absent link supply no delivery verdict.
fn run_delivery_notice(run: &Value, steps: &[&Value]) -> Option<&'static str> {
    if run.get("kind")?.as_str()? != "agent-run" || run.get("status")?.as_str()? != "closed" {
        return None;
    }
    let terminal = crate::dispatch::run_terminal(run)?;
    let metadata = run.get("metadata")?;
    let building = steps.iter().find(|step| {
        step.get("spec_slug").and_then(Value::as_str) == Some(crate::dispatch::BUILDING_SLUG)
    })?;
    let result = crate::dispatch::building_result(run);
    let recorded = |value: Option<&Value>| value.is_some_and(|value| !value.is_null());
    let gate_link = [
        boss_jobs::gate_handoff::KEY,
        "gate_run",
        "gate_request",
        "car",
    ]
    .iter()
    .any(|key| recorded(metadata.get(*key)))
        || steps
            .iter()
            .any(|step| recorded(step.pointer("/metadata/gate_run")));
    let other_delivery = recorded(metadata.get(crate::dispatch::TENANT_RECEIPT_KEY))
        || recorded(metadata.pointer("/review/verdict"));
    let delivery = building.pointer("/metadata/delivered");

    if terminal == crate::dispatch::EVIDENCE_TERMINAL {
        if gate_link
            || other_delivery
            || recorded(delivery)
            || matches!(result, Some("gated" | "delivered" | "handed"))
        {
            return Some("Evidence-recorded terminal conflicts with delivery evidence");
        }
        return Some(
            if result == Some(boss_jobs::agent_runs::evidence_only::EVIDENCE_RESULT)
                && evidence_receipt_matches(run, metadata, steps).unwrap_or(false)
            {
                "Recorded terminal: evidence-recorded (receipt matches report and claim)"
            } else {
                "Evidence-recorded terminal lacks a matching receipt"
            },
        );
    }
    if !matches!(terminal, "landed" | "unreported") || result != Some("delivered") {
        return None;
    }
    if gate_link {
        return Some("Legacy delivered result also carries a gate or car reference");
    }
    if other_delivery || delivery.is_some_and(|receipt| matching_run_delivery(metadata, receipt)) {
        return None;
    }
    if delivery.is_some_and(|receipt| unbound_legacy_rule_delivery(metadata, receipt)) {
        return Some(
            "Legacy rule-written delivery receipt is present with no verified step binding",
        );
    }
    Some("Legacy delivered result lacks a matching receipt on this packet")
}

/// The original writer named the parent as `car` and only later added
/// `step`. Without a claim step ID the reader can recognise this receipt
/// without asserting that it binds to the step for this run (review 7c680467).
fn unbound_legacy_rule_delivery(metadata: &Value, receipt: &Value) -> bool {
    let parent = metadata.get("packet").and_then(Value::as_str);
    metadata.pointer("/claim_receipt/id").is_none()
        && parent.is_some_and(looks_like_uuid)
        && receipt.get("by_rule").and_then(Value::as_str)
            == Some("agent-run-delivers-when-its-step-is-done")
        && receipt.get("car").and_then(Value::as_str) == parent
        && receipt
            .get("packet")
            .is_none_or(|value| value.as_str() == parent)
        && receipt
            .get("step")
            .is_none_or(|value| value.as_str().is_some_and(looks_like_uuid))
}

fn matching_run_delivery(metadata: &Value, receipt: &Value) -> bool {
    let Some((parent, step_id)) = run_claim_binding(metadata) else {
        return false;
    };
    receipt.get("step").and_then(Value::as_str) == Some(step_id)
        && ["packet", "car"]
            .iter()
            .any(|key| receipt.get(*key).and_then(Value::as_str) == Some(parent))
        && ["packet", "car"].iter().all(|key| {
            receipt
                .get(*key)
                .is_none_or(|value| value.as_str() == Some(parent))
        })
}

fn run_claim_binding(metadata: &Value) -> Option<(&str, &str)> {
    let parent = metadata.get("packet")?.as_str()?;
    let slug = metadata.get("step")?.as_str()?;
    let claim = metadata.get("claim_receipt")?;
    let step_id = claim.get("id")?.as_str()?;
    (looks_like_uuid(parent)
        && looks_like_uuid(step_id)
        && !slug.is_empty()
        && claim.get("job_id").and_then(Value::as_str) == Some(parent)
        && claim.get("spec_slug").and_then(Value::as_str) == Some(slug))
    .then_some((parent, step_id))
}

fn evidence_receipt_matches(run: &Value, metadata: &Value, steps: &[&Value]) -> Option<bool> {
    let (parent, step_id) = run_claim_binding(metadata)?;
    let report = metadata.get("report")?.as_str()?;
    let terminal = steps.iter().find(|step| {
        step.get("spec_slug").and_then(Value::as_str) == Some(crate::dispatch::EVIDENCE_TERMINAL)
            && step.get("kind").and_then(Value::as_str) == Some("outcome")
            && step.get("status").and_then(Value::as_str) == Some("completed")
    })?;
    let receipt = terminal.pointer("/metadata/evidence_receipt")?;
    Some(boss_jobs::agent_runs::evidence_only::receipt_matches(
        receipt,
        crate::envelope::job_id(run)?,
        parent,
        step_id,
        report,
    ))
}

/// A station's queue: the station's own facts, then one line per packet.
///
/// WHY THE STATION'S FACTS COME FIRST. A queue depth alone does not say
/// whether the queue is healthy. The discipline that orders it is on
/// the envelope already. And the page size is stated next to
/// the real `total`, because a truncated page answers a smaller question
/// without saying so (memory: `a-limit-is-not-a-filter`).
///
/// An EMPTY queue says so in words. A header with no rows under it reads
/// identically to a failed read, which is precisely the
/// indistinguishable-from-a-true-negative class this verb exists to end.
///
/// A body with no rows array REFUSES (backlog 7b7e0529): read as zero
/// rows, a station answering an error envelope printed "empty", which is
/// that same class one layer down.
pub(crate) fn station_table(body: &Value, width: usize) -> Result<String> {
    let g = |k: &str| body.get(k).and_then(Value::as_str).unwrap_or("-");
    let total = body.get("total").and_then(Value::as_u64).unwrap_or(0);
    let rows = crate::train::rows(Some(body.clone()))?;
    let discipline = body
        .get("discipline")
        .and_then(Value::as_array)
        .map(|d| {
            d.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_else(|| "-".to_string());
    let mut out = format!(
        "{}   {}   discipline {discipline}\n{} packet(s) at the station, {} on this page\n",
        g("station"),
        g("kind"),
        total,
        rows.len(),
    );
    if rows.is_empty() {
        out.push_str("  (empty — the station holds nothing)\n");
        return Ok(out);
    }
    let kw = rows
        .iter()
        .map(|r| r.get("kind").and_then(Value::as_str).unwrap_or("?").len())
        .max()
        .unwrap_or(0);
    for r in &rows {
        // `id`, via `envelope` — a station row spells it `id` and an
        // assignments row `job_id`, and asking the wrong one reported a
        // filed packet as NOT VISIBLE on this very surface.
        let id = crate::envelope::job_id(r).unwrap_or("????????");
        let line = format!(
            "  {}  {:kw$}  {:8}  {}  {}",
            &id[..8.min(id.len())],
            r.get("kind").and_then(Value::as_str).unwrap_or("?"),
            // Word or number, as served (design 67f17da0 D3).
            boss_core::priority::spelt(&r["priority"]).unwrap_or_else(|| "?".into()),
            r.get("opened_on").and_then(Value::as_str).unwrap_or("-"),
            crate::envelope::job_title(r).unwrap_or("?"),
        );
        out.push_str(&fit(&line, width));
        out.push('\n');
    }
    Ok(out)
}

/// What the packet holds NOW for each key the patch sent — the whole
/// point of the verb. Returns the report and whether every key took;
/// a 204 that changed nothing must fail loudly, not print "patched".
pub(crate) fn confirm_patch(now: &Value, sent: &Value) -> (String, bool) {
    let mut out = String::new();
    let mut all_took = true;
    let empty = serde_json::Map::new();
    let sent_obj = sent.as_object().unwrap_or(&empty);
    for (k, v) in sent_obj {
        let current = now.get(k);
        if v.is_null() {
            match current {
                None => out.push_str(&format!("  {k}: removed\n")),
                Some(c) => {
                    all_took = false;
                    out.push_str(&format!(
                        "! {k}: sent null but the packet still holds {c}\n"
                    ));
                }
            }
        } else {
            match current {
                Some(c) if c == v => out.push_str(&format!("  {k}: {}\n", fit(&c.to_string(), 80))),
                Some(c) => {
                    all_took = false;
                    out.push_str(&format!(
                        "! {k}: wrote {} but the packet holds {}\n",
                        fit(&v.to_string(), 60),
                        fit(&c.to_string(), 60)
                    ));
                }
                None => {
                    all_took = false;
                    out.push_str(&format!(
                        "! {k}: wrote a value but the packet has no such key\n"
                    ));
                }
            }
        }
    }
    (out, all_took)
}

fn width() -> usize {
    std::env::var("COLUMNS")
        .ok()
        .and_then(|c| c.parse().ok())
        .unwrap_or(100)
}

/// One page of the job list.
pub(crate) const RESOLVE_PAGE: usize = 500;

/// How many closed rows a prefix lookup will read before giving up.
///
/// The list is `ORDER BY opened_on DESC, created_at DESC`, so "the
/// newest 500 closed" is the newest 500 BY OPENING DATE — and a busy
/// day closes a thousand rows (gate-runs, chores, ops-requests), so a
/// packet opened this morning and closed tonight sat past page one and
/// `boss job get <prefix>` said "no job matches … give the full uuid if
/// it is older than that" for a packet closed seconds earlier, three
/// times in one evening (71d2334c). Ten pages covers about a week of
/// this deployment's closings; the refusal names the depth it read.
const RESOLVE_CLOSED_MAX: usize = 5_000;

/// How many closed rows to read for a prefix lookup: the whole set when
/// it fits, else the bound. Pure, so the arithmetic is pinned.
pub(crate) fn closed_rows_to_read(total: usize) -> usize {
    total.min(RESOLVE_CLOSED_MAX)
}

/// Fetch rows to resolve a reference against: open first (most lookups
/// are live work), then closed — page by page, newest opening date
/// first, up to [`RESOLVE_CLOSED_MAX`] rows — stopping at the first
/// page that matches.
pub(crate) async fn fetch_and_resolve(
    http: &crate::machine_http::MachineClient,
    job_ref: &str,
) -> Result<String> {
    if looks_like_uuid(job_ref) {
        return Ok(job_ref.to_string());
    }
    let page = |status: &'static str, offset: usize| async move {
        let path = format!("/api/jobs?status={status}&limit={RESOLVE_PAGE}&offset={offset}");
        crate::sor_client::api(http, reqwest::Method::GET, &path, None).await
    };
    resolve_through(page, job_ref).await
}

/// [`fetch_and_resolve`] over any page reader — the seam its tests go
/// through, so the paging rules are pinned without a socket.
pub(crate) async fn resolve_through<F, Fut>(page: F, job_ref: &str) -> Result<String>
where
    F: Fn(&'static str, usize) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>>>,
{
    let id_of = |row: &Value| {
        row.get("id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .context("matched a job with no id")
    };
    let open = crate::train::rows(page("open", 0).await?)?;
    match resolve(&open, job_ref) {
        Ok(row) => return id_of(row),
        Err(e) if e.to_string().starts_with("no job matches") => {}
        Err(e) => return Err(e),
    }
    let mut read = 0usize;
    let mut to_read = RESOLVE_CLOSED_MAX;
    while read < to_read {
        // A page without its `total` is refused, never read as zero
        // closed jobs (backlog 10776b6c): zero set the depth to nothing
        // and the verb answered "no job matches" for a packet it had
        // not looked for.
        let body = page("closed", read)
            .await?
            .context("a closed-jobs page answered no JSON body")?;
        to_read = closed_rows_to_read(crate::train::list_total(&body)?);
        let rows = crate::train::rows(Some(body))?;
        if rows.is_empty() {
            break;
        }
        read += rows.len();
        match resolve(&rows, job_ref) {
            Ok(row) => return id_of(row),
            Err(e) if e.to_string().starts_with("no job matches") => continue,
            Err(e) => return Err(e),
        }
    }
    bail!(
        "no job matches {job_ref:?} in the newest {} open or the newest {read} closed (by \
         opening date) — give the full uuid if it is older than that",
        open.len()
    )
}

pub async fn get(job_ref: &str, raw: bool) -> Result<()> {
    let http = crate::sor_client::machine_client()?;
    let id = fetch_and_resolve(&http, job_ref).await?;
    let job = crate::sor_client::api(
        &http,
        reqwest::Method::GET,
        &format!("/api/jobs/{id}"),
        None,
    )
    .await?
    .context("the job read returned no body")?;
    if raw {
        println!("{}", serde_json::to_string_pretty(&job)?);
    } else {
        print!("{}", render_packet(&job, width()));
    }
    Ok(())
}

/// `boss job station <name>` — what is queued at a station.
///
/// `--json` prints the NORMALIZED rows rather than the raw body, which
/// is the opposite choice from `get --json` and deliberate: a machine
/// reading a station wants one spelling for the packet's id, and the
/// raw body is one `boss-api` call away if it wants the envelope.
pub async fn station(name: &str, raw: bool) -> Result<()> {
    let http = crate::sor_client::machine_client()?;
    let body = crate::sor_client::api(
        &http,
        reqwest::Method::GET,
        &format!("/api/stations/{name}/queue"),
        None,
    )
    .await?
    .with_context(|| format!("the station read for {name:?} returned no body"))?;
    if raw {
        let packets: Vec<Value> = crate::train::rows(Some(body.clone()))?
            .iter()
            .map(|r| {
                json!({
                    "id": crate::envelope::job_id(r),
                    "kind": r.get("kind"),
                    "status": r.get("status"),
                    "priority": r.get("priority"),
                    "opened_on": r.get("opened_on"),
                    "owner_id": r.get("owner_id"),
                    "title": crate::envelope::job_title(r),
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "station": body.get("station"),
                "kind": body.get("kind"),
                "discipline": body.get("discipline"),
                "total": body.get("total"),
                "on_this_page": packets.len(),
                "packets": packets,
            }))?
        );
    } else {
        print!("{}", station_table(&body, width())?);
    }
    Ok(())
}

/// RFC 3986 unreserved set — everything but `A-Z a-z 0-9 - . _ ~` is
/// percent-encoded. A `--where` document goes into ONE query value, so
/// the `{ " : , /` of its JSON, and any `&` or `+` inside a value, must
/// not be read as query syntax on the far side.
pub(crate) const QUERY_VALUE: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// The flat containment document `--where key=value` pairs compose:
/// one object, string values, everything after the FIRST `=` is the
/// value (a branch or a probe text carries `=` of its own). What is
/// composed then passes the server's own rule for `metadata=`
/// (`where_containment`), so nothing this door sends is a 400.
///
/// Composed as WIRE TEXT, not as a `Value`, because of the one thing
/// only the text can show: a repeated key. A JSON object holds a key
/// once, so `--where k=1 --where k=2` read into a map is `{"k":"2"}`
/// with the first value gone without a word. Writing the pairs out as
/// the JSON this door would send — repeats and all — and handing that
/// to the server's own parser is what lets the server refuse it here,
/// in its own sentence. Until 2026-09-14 the composer caught the repeat
/// itself and said "names k twice" while the server said "key k
/// repeated" for the same document: one rule, two wordings, no pin
/// (backlog a452b11a).
pub(crate) fn where_object(wheres: &[String]) -> Result<Value> {
    let pairs = wheres
        .iter()
        .map(|w| match w.split_once('=') {
            Some((k, v)) if !k.is_empty() => Ok(format!("{}:{}", json!(k), json!(v))),
            _ => bail!("--where takes key=value, e.g. --where branch=feat/x — got {w:?}"),
        })
        .collect::<Result<Vec<_>>>()?;
    where_containment(&format!("{{{}}}", pairs.join(",")))
}

/// Judge the `--where` wire text by the server's own rule for
/// `metadata=` — `boss_jobs::metadata_containment::parse`, the ONE
/// definition and the very function the 400 comes out of, not a
/// restatement of it (until 2026-09-14 this side decided the shape
/// alone, related to the server's by a comment; backlog 88a3b072).
/// Refused HERE, before the round trip, with the sentence the 400 would
/// carry; the only word this door adds is the name of its own flag.
fn where_containment(text: &str) -> Result<Value> {
    boss_jobs::metadata_containment::parse(text)
        .map(Value::Object)
        .map_err(|why| anyhow!("--where {why}"))
}

/// Validate a `--has` key by the server's own rule for `metadata_has`
/// — `boss_jobs::metadata_key`, the ONE definition, not a copy of it
/// (a copy is what lived here until 2026-09-14; backlog b46e9d8e).
/// Refused HERE, before the round trip, with the sentence the 400 would
/// carry; the only word this door adds is the name of its own flag.
fn has_key(key: &str) -> Result<&str> {
    boss_jobs::metadata_key::check(key).map_err(|why| anyhow!("--has {why}"))
}

/// The query `boss job list` sends. Pure, so what reaches the wire is
/// pinned: `--where` pairs become one url-encoded `metadata=` document,
/// `--has` becomes `metadata_has=`, and asking for neither sends the
/// query this verb has always sent.
///
/// WHY. `GET /api/jobs` learned `metadata=` (containment) and
/// `metadata_has=` on #366, and one day later every operator and every
/// builder brief was still `boss-api GET ... | jq` over a PAGE — the
/// shape `a-limit-is-not-a-filter` names — because the terminal door
/// could only say kind/status/limit (backlog 58eef0f5).
pub(crate) fn list_query(
    kind: Option<&str>,
    status: &str,
    limit: u32,
    wheres: &[String],
    has: &[String],
) -> Result<String> {
    let mut path = format!("/api/jobs?status={status}&limit={limit}");
    if let Some(k) = kind {
        path.push_str(&format!("&kind={k}"));
    }
    if !wheres.is_empty() {
        let doc = where_object(wheres)?.to_string();
        path.push_str(&format!(
            "&metadata={}",
            percent_encoding::utf8_percent_encode(&doc, QUERY_VALUE)
        ));
    }
    match has {
        [] => {}
        [one] => path.push_str(&format!("&metadata_has={}", has_key(one)?)),
        // The API takes ONE key. Sending two would keep whichever the
        // query parser saw last and drop the other without a word.
        many => bail!(
            "--has takes one key per run (the API's metadata_has filters on a \
             single top-level key) — got {}: {}",
            many.len(),
            many.iter()
                .map(|k| format!("{k:?}"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
    Ok(path)
}

fn with_unassigned_ready_step(path: String, slug: &str) -> String {
    format!(
        "{path}&unassigned_ready_step={}",
        percent_encoding::utf8_percent_encode(slug, QUERY_VALUE)
    )
}

fn list_total(body: Option<&Value>, unassigned_ready_step: Option<&str>) -> Result<Option<u64>> {
    let total = body.and_then(|b| b.get("total")).and_then(Value::as_u64);
    if let Some(slug) = unassigned_ready_step {
        let echoed = body
            .and_then(|b| b.get("unassigned_ready_step"))
            .and_then(Value::as_str);
        if echoed != Some(slug) {
            bail!("--unassigned-ready-step {slug:?}: jobs API did not confirm the exact filter");
        }
        if total.is_none() {
            bail!("--unassigned-ready-step {slug:?}: jobs API did not return the filtered total");
        }
    }
    Ok(total)
}

/// The list's closing line. When the page is smaller than the answer
/// it says so — `showing N of TOTAL` — because a truncated page that
/// looks complete answers a smaller question without telling the
/// reader (memory: `a-limit-is-not-a-filter`).
pub(crate) fn list_footer(shown: usize, total: Option<u64>) -> String {
    match total {
        Some(t) if t > shown as u64 => format!("boss job: showing {shown} of {t}"),
        _ => format!("boss job: {shown} row(s)"),
    }
}

pub async fn list(
    kind: Option<String>,
    status: String,
    limit: u32,
    wheres: Vec<String>,
    has: Vec<String>,
    unassigned_ready_step: Option<String>,
) -> Result<()> {
    let slug = unassigned_ready_step.as_deref();
    let mut path = list_query(kind.as_deref(), &status, limit, &wheres, &has)?;
    if let Some(slug) = slug {
        path = with_unassigned_ready_step(path, slug);
    }
    let http = crate::sor_client::machine_client()?;
    let body = crate::sor_client::api(&http, reqwest::Method::GET, &path, None).await?;
    let total = list_total(body.as_ref(), slug)?;
    let rows = crate::train::rows(body)?;
    let w = width();
    for r in &rows {
        println!("{}", list_line(r, w));
    }
    println!("{}", list_footer(rows.len(), total));
    Ok(())
}

/// Kinds whose INPUT LANE is a question — work-originating packets,
/// the ones `boss channels` reads. Filing one without saying where it
/// came from is refused (c5dc81a1): the filer knows the origin, and the
/// keyword classifier that used to guess it missed 252 of 310 items
/// measured on 2026-09-20, climbing to 91% missed on 09-19. A kind that
/// is not work-originating has no lane to state.
const LANE_IS_REQUIRED_OF: [&str; 1] = ["backlog-item"];

/// The lane this filing records, validated against the one vocabulary
/// (`channels::FILEABLE_LANES`). `Ok(None)` means nothing to merge —
/// either the kind has no lane, or the metadata file already carries
/// one. Refuses BEFORE the POST, the way an unnamed actor is refused,
/// so the fix arrives instead of a packet nobody can classify.
fn resolve_channel(kind: &str, flag: Option<&str>, md: &Option<Value>) -> Result<Option<String>> {
    let in_md = md
        .as_ref()
        .and_then(|m| m.get(crate::channels::RECORDED_KEY))
        .and_then(Value::as_str)
        .map(str::to_string);
    let vocabulary = || {
        crate::channels::FILEABLE_LANES
            .iter()
            .map(|c| c.label())
            .collect::<Vec<_>>()
            .join(" | ")
    };
    let check = |lane: &str| -> Result<()> {
        if crate::channels::InputChannel::parse(lane).is_none() {
            bail!("{lane} is not an input lane — one of: {}", vocabulary());
        }
        Ok(())
    };
    if let Some(lane) = flag {
        check(lane)?;
        if let Some(said) = &in_md
            && said != lane
        {
            bail!(
                "--channel {lane} disagrees with the metadata's {} {said} — say it once",
                crate::channels::RECORDED_KEY
            );
        }
        return Ok(Some(lane.to_string()));
    }
    if let Some(lane) = &in_md {
        check(lane)?;
        // Already in the body the caller hands us; nothing to merge.
        return Ok(None);
    }
    if LANE_IS_REQUIRED_OF.contains(&kind) {
        bail!(
            "a {kind} must say which lane it came in through: --channel <{}>",
            vocabulary()
        );
    }
    Ok(None)
}

/// What a filing records about its own origin, beside the lane:
/// `--source` and `--area` (design 3036296f mechanism D; the rules are
/// in `item_source`), and `--defect-class` (backlog f4b0ad41 rule 2; the
/// rules are in `defect_class`), and `--not-duplicate-of` with `--why`
/// (backlog eaa23544; the rules are in `near_duplicate`).
pub struct Origin {
    pub source: Option<String>,
    pub area: Option<String>,
    pub defect_class: Option<String>,
    pub not_duplicate: crate::near_duplicate::Waiver,
}

/// The metadata key `--decider` records: the field the approval
/// protocol's decide step is bound to (`audience = { individual =
/// "{metadata.decider}" }`, backlog 65396fb4). Admission judges it; this
/// verb only carries it.
pub(crate) const DECIDER_KEY: &str = "decider";

/// `--decider` merged into the metadata the filing sends. Said twice —
/// the flag and the metadata file disagreeing — is refused rather than
/// one silently winning; a blank flag names no one and is refused here,
/// before the POST, as admission would.
pub(crate) fn with_decider(md: Option<Value>, decider: Option<&str>) -> Result<Option<Value>> {
    let Some(decider) = decider else {
        return Ok(md);
    };
    let decider = decider.trim();
    if decider.is_empty() {
        bail!("--decider names no one — give the id of a registered person or agent");
    }
    let mut md = md.unwrap_or_else(|| json!({}));
    let Some(o) = md.as_object_mut() else {
        bail!("--metadata must be a JSON object to carry --decider");
    };
    if let Some(said) = o.get(DECIDER_KEY)
        && said.as_str().map(str::trim) != Some(decider)
    {
        bail!(
            "--decider {decider} disagrees with the metadata's {DECIDER_KEY} {said} — say it once"
        );
    }
    o.insert(DECIDER_KEY.to_string(), json!(decider));
    Ok(Some(md))
}

#[allow(clippy::too_many_arguments)]
pub async fn file(
    kind: &str,
    title: &str,
    priority: Option<String>,
    metadata: Option<std::path::PathBuf>,
    subject_id: Option<String>,
    channel: Option<String>,
    decider: Option<String>,
    origin: Origin,
) -> Result<()> {
    let md = match &metadata {
        Some(p) => Some(
            serde_json::from_str(
                &std::fs::read_to_string(p)
                    .with_context(|| format!("reading metadata {}", p.display()))?,
            )
            .with_context(|| format!("{} is not JSON", p.display()))?,
        ),
        None => None,
    };
    let md = with_decider(md, decider.as_deref())?;
    let filing = Filing {
        kind,
        title,
        priority: priority.as_deref(),
        subject_id: subject_id.as_deref(),
        channel: channel.as_deref(),
        metadata: md,
    };
    let report = file_on(&crate::steps::Wire::live()?, filing, origin).await?;
    println!("{report}");
    Ok(())
}

/// One filing, as `boss job file` was handed it — the metadata file
/// already read.
pub(crate) struct Filing<'a> {
    pub kind: &'a str,
    pub title: &'a str,
    pub priority: Option<&'a str>,
    pub subject_id: Option<&'a str>,
    pub channel: Option<&'a str>,
    pub metadata: Option<Value>,
}

/// [`file`] on an explicit wire — the base and the caller as values, so
/// a test drives the whole verb against the REAL jobs router and its
/// admission (backlog 443eedc9: the CLI and admission each owned
/// `opened_by`, and the two landed cars refused every filing).
/// Answers the report the verb prints.
pub(crate) async fn file_on(
    wire: &crate::steps::Wire,
    filing: Filing<'_>,
    origin: Origin,
) -> Result<String> {
    file_admitted_on(wire, filing, origin, Admission::Ordinary).await
}

/// Which admission a filing asks the create route for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Admission {
    /// The route's own: fenced only if the protocol declares it.
    Ordinary,
    /// Only if no open packet of this kind already names the subject,
    /// under the jobs API's open-subject fence (backlog 66304b06,
    /// `boss_jobs::open_subject`). An occupied subject is refused naming
    /// the open packet, and an answer that does not say it was fenced is
    /// an error naming what was filed.
    IfNoOpenSubject,
}

/// [`file_on`] asking for a named [`Admission`].
pub(crate) async fn file_admitted_on(
    wire: &crate::steps::Wire,
    filing: Filing<'_>,
    origin: Origin,
    admission: Admission,
) -> Result<String> {
    let Filing {
        kind,
        title,
        priority,
        subject_id,
        channel,
        metadata: md,
    } = filing;
    // The lane is RECORDED here, at the point it is known, rather than
    // inferred later from the title's words (c5dc81a1).
    let mut md = md;
    if let Some(lane) = resolve_channel(kind, channel, &md)? {
        match md.get_or_insert_with(|| json!({})).as_object_mut() {
            Some(o) => {
                o.insert(crate::channels::RECORDED_KEY.to_string(), json!(lane));
            }
            None => bail!("--metadata must be a JSON object to carry the input lane"),
        }
    }
    // What produced it, and where it lands — recorded as data, and
    // refused for a finding that names nothing (9b473d4a). Judged on
    // the lane as it now stands, flag or metadata alike, and every
    // check that needs no socket runs before the one that does.
    let lane = md
        .as_ref()
        .and_then(|m| m.get(crate::channels::RECORDED_KEY))
        .and_then(Value::as_str)
        .map(str::to_string);
    let source =
        crate::item_source::requested(kind, lane.as_deref(), origin.source.as_deref(), &md)?;
    let area = crate::item_source::area(origin.area.as_deref(), &md)?;
    // The class of defect it is, required of a follow-up (backlog
    // f4b0ad41 rule 2) — judged here with the other socket-free checks.
    let class =
        crate::defect_class::requested(kind, lane.as_deref(), origin.defect_class.as_deref(), &md)?;
    // The packet is owned by whoever filed it. This used to stamp the
    // train conductor's id on every hand-filed packet — the same
    // mis-attribution `completed_by` exposed on steps (backlog
    // 5083d6f5). Resolved BEFORE the POST so an unnamed caller is
    // refused with the fix rather than filing under automation.
    let owner = wire.signer(&reqwest::Method::POST, "/api/jobs")?;
    crate::defect_class::check_registered_filing_evidence(
        wire,
        &owner,
        kind,
        lane.as_deref(),
        class.as_deref(),
        area.as_deref(),
        &md,
    )
    .await?;
    let source = match &source {
        Some(s) => {
            let get =
                |path: String| async move { wire.call(reqwest::Method::GET, &path, None).await };
            Some(crate::item_source::pin(get, s).await?)
        }
        None => None,
    };
    // Who FILED it is not sent: admission stamps `opened_by` from the
    // signed caller, as the login door resolved it, and refuses a body
    // naming anyone else (958edca6). Sending it here refused every
    // filing on 2026-09-27 (backlog 443eedc9) — see item_source::merge.
    let mut md = crate::item_source::merge(md, source, area)?;
    if let Some(c) = &class {
        md[crate::defect_class::DEFECT_CLASS_KEY] = json!(c);
        // ONE ITEM PER DEFECT CLASS: an open item of this class takes
        // the follow-up as evidence, and nothing is filed.
        let entry = crate::defect_class::entry(title, priority, subject_id, &md);
        if let Some(report) = crate::defect_class::join(wire, c, entry).await? {
            return Ok(report);
        }
    }
    // No open item names the class — so read the area for one whose
    // title reads like this one, and refuse it naming that item unless
    // the filer answered it (backlog eaa23544; rules in near_duplicate).
    let area = md
        .get(crate::item_source::AREA_KEY)
        .and_then(Value::as_str)
        .map(str::to_string);
    if let Some(answer) = crate::near_duplicate::check(
        wire,
        kind,
        lane.as_deref(),
        area.as_deref(),
        title,
        &origin.not_duplicate,
    )
    .await?
    {
        md[crate::near_duplicate::NOT_DUPLICATE_OF_KEY] = answer;
    }
    let origin_keys = [
        crate::item_source::SOURCE_KEY,
        crate::item_source::AREA_KEY,
        crate::defect_class::DEFECT_CLASS_KEY,
        crate::near_duplicate::NOT_DUPLICATE_OF_KEY,
    ];
    let recorded: serde_json::Map<String, Value> = origin_keys
        .iter()
        .filter_map(|k| md.get(*k).map(|v| (k.to_string(), v.clone())))
        .collect();
    let body = envelope(kind, title, priority, subject_id, &owner, Some(md));
    let created = match admission {
        Admission::Ordinary => wire
            .call(reqwest::Method::POST, "/api/jobs", Some(body))
            .await?
            .context("the create returned no body")?,
        Admission::IfNoOpenSubject => {
            create_if_no_open_subject(wire, kind, subject_id.unwrap_or_default(), body).await?
        }
    };
    let id = created
        .get("id")
        .and_then(Value::as_str)
        .context("the create returned no id — refusing to call that filed")?
        .to_string();

    // A 201 is a claim; the read-back is the fact.
    let job = wire
        .call(reqwest::Method::GET, &format!("/api/jobs/{id}"), None)
        .await?
        .context("created a job the API will not read back")?;
    // The origin is the point of the filing's record, so it is read back
    // like a patch's keys: a packet that lost it is not called filed.
    let (report, all_took) = confirm_patch(
        job.get("metadata").unwrap_or(&Value::Null),
        &Value::Object(recorded),
    );
    if !all_took {
        bail!("filed {id}, but its origin did not land as sent:\n{report}");
    }
    // The filer as admission recorded it — read back, not assumed: it is
    // the resolved actor, which may not be the login this verb signed with.
    let filer = job
        .get("metadata")
        .and_then(|m| m.get(crate::item_source::OPENED_BY_KEY))
        .map_or_else(|| "(not recorded)".to_string(), Value::to_string);
    Ok(format!(
        "boss job: filed {id}  \"{}\" — confirmed by reading it back\n  {}: {filer}\n{}",
        job.get("title").and_then(Value::as_str).unwrap_or("?"),
        crate::item_source::OPENED_BY_KEY,
        report.trim_end()
    ))
}

/// The fenced create (backlog 66304b06): answers the create's body, or
/// refuses naming the open packet that occupies the subject. A 201 that
/// does not say it was fenced came from a jobs API that ignored the
/// query parameter; the packet it names WAS filed, so the error says
/// which, rather than that nothing landed.
pub(crate) async fn create_if_no_open_subject(
    wire: &crate::steps::Wire,
    kind: &str,
    subject: &str,
    body: Value,
) -> Result<Value> {
    use boss_jobs::open_subject::{ADMITTED, OCCUPIED, QUERY_PARAM};
    let path = format!("/api/jobs?{QUERY_PARAM}=true");
    let (status, bytes) = wire
        .call_answering(reqwest::Method::POST, &path, Some(body))
        .await?;
    let answer: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    if status == reqwest::StatusCode::CONFLICT
        && answer.get("code").and_then(Value::as_str) == Some(OCCUPIED)
    {
        bail!(
            "refused: an open {kind} packet already names subject {subject} ({}); nothing was \
             filed. Act on that packet, or file again once it has closed.",
            answer.get("open").unwrap_or(&Value::Null)
        );
    }
    if !status.is_success() {
        bail!(
            "POST {path} answered {status}: {}",
            String::from_utf8_lossy(&bytes)
        );
    }
    if answer.get("admission").and_then(Value::as_str) != Some(ADMITTED) {
        bail!(
            "the jobs API filed {} WITHOUT the open-subject fence this filing asked for (it \
             predates {QUERY_PARAM}); that packet exists and was not guarded",
            answer.get("id").unwrap_or(&Value::Null)
        );
    }
    Ok(answer)
}

pub async fn patch(job_ref: &str, path: &std::path::Path) -> Result<()> {
    let http = crate::sor_client::machine_client()?;
    let sent: Value = serde_json::from_str(
        &std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?,
    )
    .with_context(|| format!("{} is not JSON", path.display()))?;
    if !sent.is_object() {
        bail!("a metadata patch must be a JSON object of key -> value (null removes)");
    }
    let id = fetch_and_resolve(&http, job_ref).await?;
    let jobs_base = crate::sor_client::resolve_jobs_base(None)?;
    let content = crate::tenant_publish::service_on_door(&jobs_base, "content")?;
    let path = format!("/api/jobs/{id}/metadata");
    let signature =
        crate::identity::signature_for(&reqwest::Method::PATCH, &path, crate::identity::caller());
    let report = patch_at(&http, &jobs_base, &content, signature, &id, &sent).await?;
    print!("{report}");
    Ok(())
}

/// [`patch`] against explicit bases, signed by the caller's decision —
/// the seam its wire tests go through.
///
/// A value over `boss_core::evidence::EXTERNALISE_ABOVE_BYTES` is kept
/// WHOLE in the file store, attached to this packet and read back, and
/// the patch carries its verified `{"$evidence": …}` reference instead
/// (backlog 4f8783fb, design 6ab85352 point 3): the specimen was this
/// very write, a short note refused because the packet already held
/// 146 KB evidence values inline. If any value cannot be stored and
/// read back, nothing is patched — the refusal names the key, and every
/// original already stored for an earlier key, by file id.
///
/// The same bytes already held for ANOTHER packet cannot be attached to
/// this one: the store keeps one attachment per stored object (review
/// 17c64e1a B1). Such a value goes inline, as it did before this verb
/// stored anything, and the report says so by key; when inline is more
/// than the packet admits, the refusal names the key, that limit, and
/// what to do next.
///
/// Once the read-back confirms the patch, each original it references is
/// pinned to this packet under its key ([`pin_references`]), so the
/// store refuses its detach and the GC sweep keeps its bytes.
pub(crate) async fn patch_at(
    http: &crate::machine_http::MachineClient,
    jobs_base: &str,
    content_base: &str,
    signature: crate::identity::Signature,
    id: &str,
    sent: &Value,
) -> Result<String> {
    let object = sent
        .as_object()
        .context("a metadata patch must be a JSON object of key -> value (null removes)")?;
    let store = crate::evidence_store::FileStore::new(http, content_base, signature.clone(), id);
    let out = boss_core::evidence::externalise_large_values(&store, object)
        .await
        .with_context(|| format!("packet {id}"))?;
    let sent = Value::Object(out.object.clone());
    if let Err(e) = crate::sor_client::api_at_signed(
        http,
        jobs_base,
        reqwest::Method::PATCH,
        &format!("/api/jobs/{id}/metadata"),
        Some(sent.clone()),
        signature.clone(),
    )
    .await
    {
        return Err(match refused_after_store(id, &out) {
            Some(said) => e.context(said),
            None => e,
        });
    }

    // The status code said yes; the packet is the authority.
    let job = crate::sor_client::api_at_signed(
        http,
        jobs_base,
        reqwest::Method::GET,
        &format!("/api/jobs/{id}"),
        None,
        signature.clone(),
    )
    .await?
    .context("could not read the patched job back")?;
    let now = job.get("metadata").cloned().unwrap_or_else(|| json!({}));
    let (mut report, all_took) = confirm_patch(&now, &sent);
    if !all_took {
        // A CONFIRMED REFERENCE IS PINNED EVEN WHEN ANOTHER KEY IS NOT
        // (review 2748d351 B2). The patch committed, and a concurrent
        // writer may have changed one of its keys before this read-back:
        // each reference the packet still holds is pinned, and one it no
        // longer carries is not — a pin naming a reference no packet
        // holds would be permanent and wrong.
        let (confirmed, gone): (Vec<_>, Vec<_>) = out
            .by_reference
            .iter()
            .cloned()
            .partition(|(key, _)| now.get(key) == sent.get(key));
        let (report, mut unpinned) =
            pin_each(http, content_base, signature, id, &confirmed, report).await;
        unpinned.extend(gone.iter().map(|(key, r)| {
            format!(
                "file {} under key {key:?} is NOT pinned (the packet no longer carries its \
                 reference)",
                r.file_id
            )
        }));
        bail!(
            "{report}the API answered 204 but the packet does not hold what was sent — \
             a silent no-op (write-once field, or a key the API ignores){}",
            if unpinned.is_empty() {
                String::new()
            } else {
                format!("; {}", unpinned.join("; "))
            }
        );
    }
    for (key, r) in &out.by_reference {
        report.push_str(&format!(
            "  {key}: held whole as file {} ({} bytes, sha256 {}), attached to the packet \
             and read back; the packet carries the verified reference\n",
            r.file_id, r.size_bytes, r.sha256
        ));
    }
    for (key, said) in &out.kept_inline {
        report.push_str(&format!(
            "  {key:?}: kept inline ({} bytes) — {}; it counts against this packet's budget \
             ({said})\n",
            inline_bytes(&sent[key]),
            HELD_ELSEWHERE
        ));
    }
    report.push_str(&format!(
        "boss job: {id} patched — confirmed by reading it back\n"
    ));
    pin_references(http, content_base, signature, id, &out.by_reference, report).await
}

/// Pin each original the committed patch now references (design 6ab85352
/// car 3's door, backlog 4f8783fb): until it is pinned, the reference
/// names bytes a detach or the GC sweep may still take. It runs only
/// after the read-back confirmed the patch, so a refused patch leaves no
/// pin naming a reference no packet holds. A refused pin cannot unsay the
/// patch, so the error names what landed, each file left unpinned, and
/// the re-run that pins it: the same patch reuses the stored original
/// and the pin door answers a pinned row with the pin it already has.
async fn pin_references(
    http: &crate::machine_http::MachineClient,
    content_base: &str,
    signature: crate::identity::Signature,
    id: &str,
    by_reference: &[(String, boss_core::evidence::EvidenceRef)],
    report: String,
) -> Result<String> {
    let (report, unpinned) =
        pin_each(http, content_base, signature, id, by_reference, report).await;
    if !unpinned.is_empty() {
        bail!(
            "{report}packet {id} patched, and its references stand, but {}; until pinned, a \
             detach or the GC sweep may take those bytes. Next: re-run the same patch — it \
             reuses each stored original and pins it",
            unpinned.join("; ")
        );
    }
    Ok(report)
}

/// Try the pin of each reference, appending each one pinned to `report`
/// and answering, beside it, every one left unpinned with why.
pub(crate) async fn pin_each(
    http: &crate::machine_http::MachineClient,
    content_base: &str,
    signature: crate::identity::Signature,
    id: &str,
    by_reference: &[(String, boss_core::evidence::EvidenceRef)],
    mut report: String,
) -> (String, Vec<String>) {
    let mut unpinned = Vec::new();
    for (key, r) in by_reference {
        match crate::evidence_store::pin_at(
            http,
            content_base,
            signature.clone(),
            r.file_id,
            id,
            key,
        )
        .await
        {
            Ok(pin) => report.push_str(&format!(
                "  {key}: file {} pinned as evidence of packet {} under key {}{}\n",
                r.file_id,
                pin.packet,
                pin.key,
                if pin.now { "" } else { " (already pinned)" }
            )),
            Err(e) => unpinned.push(format!(
                "file {} under key {key:?} is NOT pinned ({e:#})",
                r.file_id
            )),
        }
    }
    (report, unpinned)
}

/// Why a value over the line rode inline after all (review 17c64e1a B1).
const HELD_ELSEWHERE: &str = "the file store already holds these exact bytes under another \
     attachment, and it keeps one attachment per stored object, so they could not also be \
     attached to this packet";

fn inline_bytes(value: &Value) -> usize {
    serde_json::to_vec(value)
        .map(|b| b.len())
        .unwrap_or_default()
}

/// What a refused PATCH owes its reader after the store was touched:
/// each value that went inline because its bytes are held under another
/// attachment — the key, the limit and the next step — and each original
/// already stored, which stays attached. `None` when the store was not
/// touched, so the refusal reads as it always did.
fn refused_after_store(id: &str, out: &boss_core::evidence::Externalised) -> Option<String> {
    let mut said = Vec::new();
    for (key, why) in &out.kept_inline {
        said.push(format!(
            "metadata key {key:?} ({} bytes) went inline: {HELD_ELSEWHERE} ({why}). The patch \
             carrying it was refused (below), so packet {id} was not patched. Next: patch a \
             smaller excerpt of it here, or a short note naming the packet whose attachment \
             already holds this original; one stored object under many packets is follow-up \
             work on the file store (backlog 4f8783fb)",
            inline_bytes(&out.object[key])
        ));
    }
    if !out.by_reference.is_empty() {
        let named: Vec<String> = out
            .by_reference
            .iter()
            .map(|(key, r)| format!("{key:?} as file {}", r.file_id))
            .collect();
        said.push(format!(
            "packet {id} was not patched; these originals were already stored and stay attached \
             to it: {}; a re-run of the same patch reuses them",
            named.join(", ")
        ));
    }
    (!said.is_empty()).then(|| said.join(". "))
}

/// `--to 3` or `--to v3` — the version the way `boss job get` prints it
/// (`kind v3`) or bare.
pub(crate) fn parse_version(s: &str) -> Result<i32> {
    s.trim()
        .trim_start_matches(['v', 'V'])
        .parse::<i32>()
        .with_context(|| format!("--to {s:?} is not a protocol version (e.g. 3 or v3)"))
}

/// A judged move as an operator reads it: from, to, the verdict, each
/// obstacle by step, then what the move writes — each step re-projected
/// with what changed on it and what it kept, and each step inserted.
/// Pure, over the body `GET /api/jobs/{id}/convert` answers (the POST's
/// answer carries the same two lists).
pub(crate) fn render_move(body: &Value) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let n = |k: &str| body.get(k).and_then(Value::as_i64).unwrap_or_default();
    let list = |k: &str| {
        body.get(k)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let words = |v: &Value| {
        v.as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default()
    };
    let _ = writeln!(out, "v{} -> v{}", n("from"), n("to"));
    for o in list("obstacles") {
        let step = o
            .get("step")
            .and_then(Value::as_str)
            .unwrap_or("(protocol)");
        let why = o.get("reason").and_then(Value::as_str).unwrap_or("?");
        let _ = writeln!(out, "  refused  {step}: {why}");
    }
    for r in list("reprojected") {
        let step = r.get("step").and_then(Value::as_str).unwrap_or("?");
        let _ = write!(out, "  re-project  {step}: {}", words(&r["changed"]));
        if r.get("kept").is_some() {
            let _ = write!(out, "  (kept as written: {})", words(&r["kept"]));
        }
        out.push('\n');
    }
    for i in list("inserted") {
        let step = i.get("step").and_then(Value::as_str).unwrap_or("?");
        let _ = writeln!(out, "  insert  {step}");
    }
    out
}

/// `boss job convert <packet> [--to vN] [--dry-run]` — move a packet to
/// another version of its protocol, or preview the move (design
/// 7cf202a9 Q1; the CLI twin of `/api/jobs/{id}/convert`).
///
/// The dry run is a READ (`GET`), so it can be run across a cohort
/// before anyone moves a packet (Q5) and needs no actor. The move is a
/// write, and the API refuses it to anyone who may not publish a
/// protocol version (Q4). Either way the verb asks the preview first
/// and prints it, so a refusal names each obstacle by step instead of
/// arriving as a 409 inside an error line.
///
/// CONFIRMATION OVER STATUS CODES: after a move, the packet is read back
/// and the verb FAILS unless it is pinned to the target and its
/// `repins` record grew by one.
pub async fn convert(job_ref: &str, to: Option<&str>, dry_run: bool) -> Result<()> {
    let to = to.map(parse_version).transpose()?;
    let http = crate::sor_client::machine_client()?;
    let id = fetch_and_resolve(&http, job_ref).await?;
    convert_on(&crate::steps::Wire::live()?, &id, to, dry_run).await
}

/// [`convert`] for one resolved packet, over any wire — the seam its
/// tests and the cohort mode go through.
pub(crate) async fn convert_on(
    wire: &crate::steps::Wire,
    id: &str,
    to: Option<i32>,
    dry_run: bool,
) -> Result<()> {
    let preview = judge(wire, id, to).await?;
    if preview.get("reason").is_some() {
        println!(
            "boss job convert: {id} — {} (v{})",
            preview["reason"].as_str().unwrap_or("nothing to do"),
            preview["workflow_version"]
        );
        return Ok(());
    }
    print!("{}", render_move(&preview));
    let convertible = is_convertible(&preview);
    if dry_run {
        println!(
            "boss job convert: {id} — dry run, nothing written ({})",
            if convertible {
                "convertible"
            } else {
                "refused"
            }
        );
        return Ok(());
    }
    if !convertible {
        bail!(
            "{id} cannot be moved to v{} — the obstacles above name each step",
            preview["to"]
        );
    }
    let now = move_judged(wire, id, to, &preview).await?;
    println!("boss job convert: {id} moved to v{now} — confirmed by reading it back");
    Ok(())
}

/// THE per-packet verdict: the body `GET /api/jobs/{id}/convert`
/// answers — a READ, nothing written. One function for the single
/// packet and the cohort (backlog 56b81861), so a cohort's verdict on a
/// member cannot differ from the member's own.
pub(crate) async fn judge(wire: &crate::steps::Wire, id: &str, to: Option<i32>) -> Result<Value> {
    let query = to.map(|v| format!("?to_version={v}")).unwrap_or_default();
    wire.call(
        reqwest::Method::GET,
        &format!("/api/jobs/{id}/convert{query}"),
        None,
    )
    .await?
    .context("the conversion preview returned no body")
}

/// Whether a judged move may be made: the verdict's own word, and
/// nothing else read into it.
pub(crate) fn is_convertible(preview: &Value) -> bool {
    preview.get("convertible").and_then(Value::as_bool) == Some(true)
}

/// THE per-packet move, for a packet [`judge`] answered convertible:
/// the POST, then the packet read back. CONFIRMATION OVER STATUS CODES
/// — it FAILS unless the packet is pinned to the judged target and its
/// `repins` record grew by one. Answers the version it now holds.
pub(crate) async fn move_judged(
    wire: &crate::steps::Wire,
    id: &str,
    to: Option<i32>,
    preview: &Value,
) -> Result<i64> {
    let before = wire
        .packet(id)
        .await
        .context("could not read the packet before moving it")?;
    let body = match to {
        Some(v) => json!({ "to_version": v }),
        None => json!({}),
    };
    wire.call(
        reqwest::Method::POST,
        &format!("/api/jobs/{id}/convert"),
        Some(body),
    )
    .await?;

    // The status code said yes; the packet is the authority.
    let after = wire
        .packet(id)
        .await
        .context("could not read the moved packet back")?;
    let repins = |job: &Value| {
        job.pointer("/metadata/repins")
            .and_then(Value::as_array)
            .map_or(0, Vec::len)
    };
    if after["workflow_version"] != preview["to"] || repins(&after) != repins(&before) + 1 {
        bail!(
            "the API answered the move but the packet does not show it: pinned v{}, {} repins \
             record(s) (was {})",
            after["workflow_version"],
            repins(&after),
            repins(&before)
        );
    }
    after["workflow_version"]
        .as_i64()
        .context("the moved packet reads back with no workflow_version")
}

/// What `boss job priority` and `boss job file --priority` set (design
/// 67f17da0 D4): a number 0..=1000 or a band's name, read by the registry,
/// so `high` sets 500. A word of the old enum is refused as the door
/// refuses it, naming its band and number. Anything else is refused naming
/// the bands, never guessed.
pub(crate) fn parse_priority(word: &str) -> Result<boss_core::job::Priority> {
    let word = word.trim();
    let bands = boss_core::priority::bands()
        .map_err(|e| anyhow!("the tree's priority bands do not validate: {e}"))?;
    let names = bands
        .all()
        .iter()
        .rev()
        .map(|b| b.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    bands
        .setting(word)
        .and_then(boss_core::job::Priority::try_from)
        .map_err(|e| {
            anyhow!("{word:?} is not a priority — a number 0..=1000 or a band ({names}): {e}")
        })
}

/// The body `PUT /api/jobs/{id}/priority` takes: the priority as the wire
/// serialises it, its NUMBER. It sent `priority::word`, a string, and the door reads a
/// string only as a word, so a High 650 was refused (note_raise_parent_wire,
/// review accf9cd8 F3).
pub(crate) fn priority_ask(p: boss_core::job::Priority, why: &str) -> Value {
    json!({ "priority": p, "why": why })
}

/// PURE: what `boss job priority` reports, judged against the packet
/// read back AFTER the door answered — never against the answer alone.
/// Fails unless the packet holds the priority asked for and, when the
/// door says it moved, the last `priority_changes` record is the one it
/// answered, carrying this reason.
pub(crate) fn confirm_priority(
    answer: &Value,
    after: &Value,
    asked: boss_core::job::Priority,
    why: &str,
) -> std::result::Result<String, String> {
    let id = after.get("id").and_then(Value::as_str).unwrap_or("?");
    let asked = boss_jobs::priority::word(asked);
    // The packet's priority and its record's, each read as served, word
    // or number, and spelt as the asked one is (design 67f17da0 D3).
    let spelt = |v: Option<&Value>| {
        v.and_then(boss_core::priority::spelt)
            .unwrap_or_else(|| "?".into())
    };
    let holds = spelt(after.get("priority"));
    if holds != asked {
        return Err(format!(
            "the door answered but packet {id} reads priority {holds}, not {asked}"
        ));
    }
    if answer.get("changed") != Some(&json!(true)) {
        return Ok(format!(
            "boss job priority: {id} is already {asked} — nothing written, confirmed by reading it back"
        ));
    }
    let last = after
        .pointer(&format!(
            "/metadata/{}",
            boss_jobs::priority::PRIORITY_CHANGES_KEY
        ))
        .and_then(Value::as_array)
        .and_then(|l| l.last());
    match last {
        Some(r) if Some(r) == answer.get("record") && r.get("why") == Some(&json!(why)) => {
            if r.get("from") == r.get("to") {
                return Ok(format!(
                    "boss job priority: {id} is still {asked}, reaffirmed by {}, why: {why} — its \
                     lapse is counted from now, confirmed by reading it back",
                    r.get("by").and_then(Value::as_str).unwrap_or("?"),
                ));
            }
            Ok(format!(
                "boss job priority: {id} {} -> {asked}, by {}, why: {why} — confirmed by reading it back",
                spelt(r.get("from")),
                r.get("by").and_then(Value::as_str).unwrap_or("?"),
            ))
        }
        _ => Err(format!(
            "the door answered a move but packet {id}'s last priority record is {} — \
             not the record it answered",
            last.map_or_else(|| "absent".to_string(), Value::to_string)
        )),
    }
}

/// `boss job priority <packet> <level> --why` — move one field, with a
/// reason, through the narrow door (backlog eb26059d), then read the
/// packet back and judge it there. A closed packet is refused by the
/// door (409) and the refusal is printed as it came.
pub async fn priority(job_ref: &str, level: &str, why: &str) -> Result<()> {
    let asked = parse_priority(level)?;
    // The door records the reason trimmed; judge the read-back by it.
    let why = why.trim();
    let http = crate::sor_client::machine_client()?;
    let id = fetch_and_resolve(&http, job_ref).await?;
    let answer = crate::sor_client::api(
        &http,
        reqwest::Method::PUT,
        &format!("/api/jobs/{id}/priority"),
        Some(priority_ask(asked, why)),
    )
    .await?
    .context("the priority door answered no body")?;
    let after = crate::sor_client::api(
        &http,
        reqwest::Method::GET,
        &format!("/api/jobs/{id}"),
        None,
    )
    .await?
    .context("could not read the packet back")?;
    let said = confirm_priority(&answer, &after, asked, why).map_err(|e| anyhow!(e))?;
    println!("{said}");
    Ok(())
}

/// PURE: the `outcome` a CLOSED packet's metadata owes — derived from
/// its completed declared terminal under the version it is pinned to,
/// by the one rule every close uses
/// ([`boss_jobs::WorkflowSpec::completed_terminal_outcome`]) — or
/// `None` when it already records it, or the refusal. Never invented:
/// a packet that closed with no completed terminal has no outcome to
/// derive, and a recorded outcome that disagrees is not overwritten.
pub(crate) fn owed_outcome(
    job: &Value,
    spec: &boss_jobs::WorkflowSpec,
) -> std::result::Result<Option<String>, String> {
    let id = job.get("id").and_then(Value::as_str).unwrap_or("?");
    let id = &id[..8.min(id.len())];
    let status = job.get("status").and_then(Value::as_str).unwrap_or("?");
    if status != "closed" {
        return Err(format!(
            "packet {id} is {status} — an outcome is written by the close, and this repairs \
             only a close that lost it"
        ));
    }
    let steps = job
        .get("steps")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let derived = spec
        .completed_terminal_outcome(steps.iter().map(|s| {
            (
                s.get("sort_order")
                    .and_then(Value::as_i64)
                    .and_then(|n| i32::try_from(n).ok())
                    .unwrap_or(-1),
                s.get("status").and_then(Value::as_str) == Some("completed"),
            )
        }))
        .ok_or_else(|| {
            format!(
                "packet {id} closed with no completed declared terminal under {} v{} — there \
                 is no outcome to derive, and none is invented",
                spec.kind, spec.version
            )
        })?;
    match job.pointer("/metadata/outcome").and_then(Value::as_str) {
        Some(recorded) if recorded == derived => Ok(None),
        Some(recorded) => Err(format!(
            "packet {id} records outcome {recorded:?} but its completed terminal declares \
             {derived:?} — a recorded outcome is not overwritten; read the packet"
        )),
        None => Ok(Some(derived.to_string())),
    }
}

/// `boss job outcome <packet> [--dry-run]` — write the `outcome` a
/// closed packet lost, re-derived from its completed terminal step
/// (228c9a7d). Car 6b23d135 closed through `disproved` and a racing
/// catch-all close erased the outcome its terminal close had stamped;
/// the server no longer writes that close without it, and this is the
/// door for a packet closed before it did — not a hand PATCH of a value
/// someone read off the steps. Confirmed by reading the packet back.
pub async fn outcome(job_ref: &str, dry_run: bool) -> Result<()> {
    let http = crate::sor_client::machine_client()?;
    let id = fetch_and_resolve(&http, job_ref).await?;
    let job = crate::sor_client::api(
        &http,
        reqwest::Method::GET,
        &format!("/api/jobs/{id}"),
        None,
    )
    .await?
    .context("could not read the packet")?;
    let kind = job
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("packet {id} has no kind"))?;
    let version = job
        .get("workflow_version")
        .and_then(Value::as_i64)
        .ok_or_else(|| anyhow!("packet {id} is pinned to no version"))?;
    let spec: boss_jobs::WorkflowSpec = serde_json::from_value(
        crate::sor_client::api(
            &http,
            reqwest::Method::GET,
            &format!("/api/workflows/{kind}/versions/{version}"),
            None,
        )
        .await?
        .with_context(|| format!("{kind} v{version} is not in the registry"))?,
    )
    .with_context(|| format!("{kind} v{version} did not read as a protocol version"))?;
    let owed = owed_outcome(&job, &spec).map_err(|e| anyhow!("boss job outcome: REFUSED — {e}"))?;
    let Some(owed) = owed else {
        println!("boss job outcome: {id} already records its terminal's outcome — nothing to do");
        return Ok(());
    };
    if dry_run {
        println!(
            "boss job outcome: {id} — dry run, would write outcome {owed:?} (its completed \
             terminal under {kind} v{version})"
        );
        return Ok(());
    }
    let sent = json!({ "outcome": owed });
    crate::sor_client::api(
        &http,
        reqwest::Method::PATCH,
        &format!("/api/jobs/{id}/metadata"),
        Some(sent.clone()),
    )
    .await?;
    let after = crate::sor_client::api(
        &http,
        reqwest::Method::GET,
        &format!("/api/jobs/{id}"),
        None,
    )
    .await?
    .context("could not read the packet back")?;
    let (report, took) = confirm_patch(
        &after.get("metadata").cloned().unwrap_or_else(|| json!({})),
        &sent,
    );
    print!("{report}");
    if !took {
        bail!("the API answered but packet {id} does not hold the outcome that was sent");
    }
    println!(
        "boss job outcome: {id} records outcome {owed:?}, derived from its completed terminal \
         — confirmed by reading it back"
    );
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    /// eb26059d: `boss job priority` takes a band's name or a number and
    /// refuses anything else before a request is made. A word of the old
    /// enum is refused as the door refuses it, naming its band and number
    /// (design 67f17da0 D4).
    #[test]
    fn a_priority_word_is_the_apis_or_refused_by_name() {
        use boss_core::job::Priority;
        for (word, band, number) in [
            ("urgent", "`critical`", "800"),
            (" emergency ", "`critical`", "900"),
            ("scheduled", "`standard`", "100"),
        ] {
            let err = super::parse_priority(word).unwrap_err().to_string();
            assert!(err.contains(band) && err.contains(number), "{word}: {err}");
        }
        // A band's name sets its default, and a number 0..=1000 sets
        // itself (design 67f17da0 D4; backlog 9ca42fe5, the writers car).
        assert_eq!(super::parse_priority("high").unwrap().number(), 500);
        assert_eq!(super::parse_priority("critical").unwrap(), Priority::Urgent);
        assert_eq!(super::parse_priority(" 650 ").unwrap().number(), 650);
        for refused in ["1001", "-1", "hgih", ""] {
            let err = super::parse_priority(refused).unwrap_err().to_string();
            assert!(err.contains("critical, high, standard"), "{refused}: {err}");
        }
    }

    /// note_raise_parent_wire (review accf9cd8 F3): a priority between
    /// the words goes on the wire as the NUMBER the door reads, never as
    /// the string "650", which the door reads only as a word and refuses.
    #[test]
    fn the_priority_ask_carries_the_number_the_door_reads() {
        use boss_core::job::Priority;
        let high = Priority::try_from(650).unwrap();
        let ask = super::priority_ask(high, "w");
        assert_eq!(ask["priority"], serde_json::json!(650), "{ask}");
        assert_eq!(boss_core::priority::on_wire(&ask["priority"]), Some(high));
        let ask = super::priority_ask(Priority::Urgent, "w");
        assert_eq!(ask["priority"], 800, "{ask}");
    }

    /// eb26059d: the verb's report is judged on the packet READ BACK. A
    /// move confirms only when the packet holds the priority and its last
    /// record is the one the door answered, with this reason; a no-op
    /// says nothing was written; a packet that does not hold what the
    /// door said fails, naming what it holds.
    #[test]
    fn a_priority_move_is_confirmed_by_the_packet_not_the_answer() {
        use boss_core::job::Priority;
        use serde_json::json;
        let record = json!({"from": "standard", "to": "urgent", "by": "agent-claude-b",
                            "why": "blocked", "at": "2026-10-20T08:00:00+00:00"});
        let answer = json!({"changed": true, "from": "standard", "priority": "urgent",
                            "record": record});
        let after = json!({"id": "eb26059d", "priority": "urgent",
                           "metadata": {"priority_changes": [record]}});
        let said = super::confirm_priority(&answer, &after, Priority::Urgent, "blocked").unwrap();
        assert!(
            said.contains("standard -> urgent, by agent-claude-b, why: blocked"),
            "{said}"
        );

        // Set to the band it is in: reaffirmed, never "urgent -> urgent".
        let again = json!({"from": 800, "to": 800, "by": "agent-claude-b",
                           "why": "still blocked", "at": "2026-10-21T08:00:00+00:00"});
        let kept = json!({"id": "eb26059d", "priority": 800,
                          "metadata": {"priority_changes": [record, again]}});
        let answer_kept = json!({"changed": true, "from": 800, "priority": 800, "record": again});
        let said = super::confirm_priority(&answer_kept, &kept, Priority::Urgent, "still blocked")
            .unwrap();
        assert!(
            said.contains("still urgent, reaffirmed by agent-claude-b, why: still blocked"),
            "{said}"
        );

        let noop = json!({"changed": false, "from": "urgent", "priority": "urgent"});
        let said = super::confirm_priority(&noop, &after, Priority::Urgent, "x").unwrap();
        assert!(said.contains("already urgent"), "{said}");

        let unmoved = json!({"id": "eb26059d", "priority": "standard", "metadata": {}});
        let err =
            super::confirm_priority(&answer, &unmoved, Priority::Urgent, "blocked").unwrap_err();
        assert!(err.contains("reads priority standard"), "{err}");

        let unrecorded = json!({"id": "eb26059d", "priority": "urgent", "metadata": {}});
        let err =
            super::confirm_priority(&answer, &unrecorded, Priority::Urgent, "blocked").unwrap_err();
        assert!(err.contains("absent"), "{err}");

        let other_reason = super::confirm_priority(&answer, &after, Priority::Urgent, "other");
        assert!(other_reason.is_err(), "{other_reason:?}");

        // Readers first (design 67f17da0 D3, 2026-12-08): the packet read
        // back serves its priority as the NUMBER, and the move confirms
        // as it does on the word; a record moving from a number between
        // the consts names that number. As a string read, `800` failed
        // the move that landed, reading priority `?`.
        let numbered = json!({"from": 650, "to": "urgent", "by": "agent-claude-b",
                              "why": "blocked", "at": "2026-10-20T08:00:00+00:00"});
        let answer = json!({"changed": true, "from": 650, "priority": "urgent",
                            "record": numbered});
        let served = json!({"id": "eb26059d", "priority": 800,
                            "metadata": {"priority_changes": [numbered]}});
        let said = super::confirm_priority(&answer, &served, Priority::Urgent, "blocked").unwrap();
        assert!(said.contains("650 -> urgent"), "{said}");
        let unmoved = json!({"id": "eb26059d", "priority": 200, "metadata": {}});
        let err =
            super::confirm_priority(&answer, &unmoved, Priority::Urgent, "blocked").unwrap_err();
        assert!(err.contains("reads priority standard"), "{err}");
    }

    /// 228c9a7d: the outcome a closed packet owes is its completed
    /// terminal's — 6b23d135's shape — and nothing else is written: an
    /// open packet, a close with no completed terminal, and a recorded
    /// outcome that disagrees are each refused by name; one that agrees
    /// is nothing to do.
    #[test]
    fn a_lost_outcome_is_re_derived_from_the_completed_terminal() {
        use serde_json::json;
        let spec: boss_jobs::WorkflowSpec = serde_json::from_value(json!({
            "kind": "ship-a-change", "version": 3, "status": "active",
            "label": "Ship a change", "category": "engineering",
            "subject_kinds": ["custom"], "owning_team": "platform",
            "created_at": "2026-09-24T00:00:00Z",
            "steps": [
                {"title": "review", "kind": "task", "ready_when": "true"},
                {"title": "merged", "kind": "outcome", "ready_when": "true",
                 "terminal": {"outcome": "merged"}},
                {"title": "disproved", "kind": "outcome", "ready_when": "true",
                 "terminal": {"outcome": "disproved"}},
            ],
        }))
        .unwrap();
        let car = json!({
            "id": "6b23d135-1bde-47cc-9bd5-5612c741b9f2", "status": "closed",
            "metadata": {"merged": "true", "disproved": "true"},
            "steps": [
                {"sort_order": 0, "status": "completed"},
                {"sort_order": 1, "status": "skipped"},
                {"sort_order": 2, "status": "completed"},
            ],
        });
        assert_eq!(
            super::owed_outcome(&car, &spec),
            Ok(Some("disproved".to_string()))
        );

        let mut repaired = car.clone();
        repaired["metadata"]["outcome"] = json!("disproved");
        assert_eq!(super::owed_outcome(&repaired, &spec), Ok(None));

        let mut other = car.clone();
        other["metadata"]["outcome"] = json!("merged");
        let e = super::owed_outcome(&other, &spec).unwrap_err();
        assert!(e.contains("not overwritten"), "{e}");

        let mut open = car.clone();
        open["status"] = json!("open");
        let e = super::owed_outcome(&open, &spec).unwrap_err();
        assert!(e.contains("6b23d135 is open"), "{e}");

        let mut catch_all = car.clone();
        catch_all["steps"][2]["status"] = json!("skipped");
        let e = super::owed_outcome(&catch_all, &spec).unwrap_err();
        assert!(e.contains("none is invented"), "{e}");
    }

    #[test]
    fn a_version_reads_bare_or_as_printed() {
        assert_eq!(super::parse_version("3").unwrap(), 3);
        assert_eq!(super::parse_version("v8").unwrap(), 8);
        assert!(super::parse_version("latest").is_err());
    }

    /// The preview names every step the move touches, and what it kept.
    #[test]
    fn a_rendered_move_names_each_step_and_what_it_kept() {
        let out = super::render_move(&serde_json::json!({
            "from": 1, "to": 3, "convertible": true, "obstacles": [],
            "reprojected": [
                {"step": "measure", "changed": ["`procedure`"]},
                {"step": "file", "changed": [], "kept": ["`procedure`"]},
            ],
            "inserted": [{"step": "draft-design"}],
        }));
        assert!(out.starts_with("v1 -> v3\n"), "{out}");
        assert!(out.contains("re-project  measure: `procedure`"), "{out}");
        assert!(out.contains("(kept as written: `procedure`)"), "{out}");
        assert!(out.contains("insert  draft-design"), "{out}");
    }

    /// A refusal names each obstacle by step.
    #[test]
    fn a_rendered_refusal_names_the_step() {
        let out = super::render_move(&serde_json::json!({
            "from": 2, "to": 7, "convertible": false,
            "obstacles": [{"step": "measure", "reason": "required field `x` added"}],
        }));
        assert!(
            out.contains("refused  measure: required field `x` added"),
            "{out}"
        );
    }

    /// A closed page with no `total` is refused, never read as zero
    /// closed jobs (backlog 10776b6c). Counted as 0, it set the read
    /// depth to 0, the loop never ran, and the verb said "no job
    /// matches … give the full uuid" for a packet it had not looked for.
    #[tokio::test]
    async fn a_closed_page_without_a_total_refuses_rather_than_matching_nothing() {
        let why = super::resolve_through(
            |status, _offset| async move {
                anyhow::Ok(Some(match status {
                    "open" => serde_json::json!({"data": [], "total": 0}),
                    _ => serde_json::json!({"data": [{"id": "abcdef12-0000-4000-8000-000000000000"}]}),
                }))
            },
            "abcdef12",
        )
        .await
        .expect_err("a page that cannot say how many closed jobs exist decides nothing")
        .to_string();
        assert!(why.contains("total"), "{why}");
        assert!(!why.contains("no job matches"), "{why}");
    }

    /// And with its total, the same page resolves the prefix.
    #[tokio::test]
    async fn a_closed_page_with_its_total_resolves_the_prefix() {
        let id = super::resolve_through(
            |status, _offset| async move {
                anyhow::Ok(Some(match status {
                    "open" => serde_json::json!({"data": [], "total": 0}),
                    _ => serde_json::json!({
                        "data": [{"id": "abcdef12-0000-4000-8000-000000000000"}],
                        "total": 1
                    }),
                }))
            },
            "abcdef12",
        )
        .await
        .expect("resolved");
        assert_eq!(id, "abcdef12-0000-4000-8000-000000000000");
    }

    /// A STATION THAT DID NOT ANSWER IS NOT AN EMPTY ONE (backlog
    /// 7b7e0529): a body with no rows array refuses rather than printing
    /// "(empty — the station holds nothing)".
    #[test]
    fn a_station_body_with_no_rows_refuses_rather_than_reading_empty() {
        let body = serde_json::json!({"error": "no such station", "total": 0});
        let why = super::station_table(&body, 120)
            .expect_err("an error envelope is not an empty queue")
            .to_string();
        assert!(why.contains("cannot be read as zero"), "{why}");
    }

    #[test]
    fn a_prefix_lookup_reads_the_whole_closed_set_when_it_fits_and_the_bound_when_not() {
        assert_eq!(super::closed_rows_to_read(0), 0);
        assert_eq!(super::closed_rows_to_read(1_200), 1_200);
        assert_eq!(super::closed_rows_to_read(25_008), 5_000);
    }

    use super::*;

    /// c5dc81a1: the input channel is RECORDED at filing, not guessed
    /// from the title's words later. A backlog item is refused without
    /// one, and the refusal names the vocabulary rather than leaving the
    /// filer to find it - the filer knows the origin and a heuristic
    /// never will.
    #[test]
    fn a_backlog_item_must_name_the_lane_it_came_in_through() {
        let said = resolve_channel("backlog-item", None, &None)
            .unwrap_err()
            .to_string();
        assert!(said.contains("--channel"), "{said}");
        // Every fileable lane is offered, from the one list.
        for lane in crate::channels::FILEABLE_LANES {
            assert!(
                said.contains(lane.label()),
                "{} missing from: {said}",
                lane.label()
            );
        }
        // `unclassified` is never an answer a filer may give.
        assert!(!said.contains("unclassified"), "{said}");

        // The flag records the lane.
        assert_eq!(
            resolve_channel("backlog-item", Some("discovery-while-working"), &None).unwrap(),
            Some("discovery-while-working".to_string())
        );
        // A metadata file that already carries it satisfies the
        // requirement - the same field, written through the other door.
        let md = Some(json!({"input_channel": "roadmap"}));
        assert_eq!(resolve_channel("backlog-item", None, &md).unwrap(), None);
        // A misspelled lane is refused, not filed as a lane nothing reads.
        let said = resolve_channel("backlog-item", Some("vibes"), &None)
            .unwrap_err()
            .to_string();
        assert!(said.contains("vibes"), "{said}");
        // Other kinds are unaffected: only work-originating packets have
        // an input lane to state.
        assert_eq!(resolve_channel("ops-request", None, &None).unwrap(), None);
    }

    #[test]
    fn the_envelope_defaults_land_and_explicit_values_win() {
        let e = envelope("backlog-item", "t", None, None, "actor:x", None);
        assert_eq!(e["tags"], json!([]));
        assert_eq!(e["subject"]["id"], "bosspipeline");
        assert_eq!(e["subject"]["subject_kind"], "custom");
        assert_eq!(e["owner_id"], "actor:x");
        assert_eq!(e["status"], "open");
        assert_eq!(e["priority"], "standard");
        assert_eq!(e["metadata"], json!({}));

        let e = envelope(
            "k",
            "t",
            Some("urgent"),
            Some("boss-dev-0"),
            "a",
            Some(json!({"x": 1})),
        );
        assert_eq!(e["priority"], "urgent");
        assert_eq!(e["subject"]["id"], "boss-dev-0");
        assert_eq!(e["metadata"]["x"], 1);

        // A decimal token is sent as its number, range left to the
        // server; anything else as typed (review 48d91cdd F1).
        assert_eq!(filed_priority(" 650 "), json!(650));
        assert_eq!(filed_priority("1001"), json!(1001));
        for typed in ["high", "-1", "+5", "6.5", "1e3", ""] {
            assert_eq!(filed_priority(typed), json!(typed), "{typed}");
        }
    }

    /// The create handler stamps `metadata.opened_at` — the precise
    /// filing instant behind the one-day `opened_on` — ONLY when its
    /// clock owns the date, i.e. when the body carries no `opened_on`
    /// (boss-jobs http/jobs.rs). This envelope sent `today`, so every
    /// packet filed by `boss job file` / `boss ops` defeated the stamp
    /// (backlog a7a07ffb: 9f9fa486, a7a07ffb and ops-request 25cb2f71
    /// all lacked it, and timing one meant reading its event stream).
    /// `boss gate` already leaves the date to the clock (gate.rs). A
    /// caller that MEANS a backdated packet passes `opened_on` itself.
    #[test]
    fn the_envelope_leaves_the_open_date_to_the_api_clock() {
        let e = envelope("backlog-item", "t", None, None, "actor:x", None);
        assert!(
            e.get("opened_on").is_none(),
            "`opened_on` must be left to the create handler's clock, \
             or the packet gets no `opened_at`: {e}"
        );
    }

    #[test]
    fn a_short_prefix_is_refused_an_eight_char_one_resolves() {
        let rows = vec![json!({"id": "abcdef12-3456-7890-aaaa-bbbbccccdddd",
                               "title": "x", "metadata": {}})];
        assert!(resolve(&rows, "abcdef1").is_err());
        assert!(resolve(&rows, "abcdef12").is_ok());
        // A full uuid never reaches resolve — it goes straight to the API.
        assert!(looks_like_uuid("abcdef12-3456-7890-aaaa-bbbbccccdddd"));
        assert!(!looks_like_uuid("abcdef12"));
        assert!(!looks_like_uuid("abcdef12-3456-7890-aaaa-bbbbccccddd?"));
    }

    #[test]
    fn ambiguity_is_refused_not_chosen() {
        let rows = vec![
            json!({"id": "abcdef12-aaaa-1111-2222-333344445555", "title": "one", "metadata": {}}),
            json!({"id": "abcdef12-bbbb-1111-2222-333344445555", "title": "two", "metadata": {}}),
        ];
        let e = resolve(&rows, "abcdef12").unwrap_err().to_string();
        assert!(e.contains("2 jobs match"), "{e}");
        // A refusal that does not LIST the matches sends the reader back
        // to the API to find out what it was ambiguous between — and
        // picking one silently is worse still. Both, by id and title.
        assert!(e.contains("abcdef12-aaaa-1111-2222-333344445555"), "{e}");
        assert!(e.contains("abcdef12-bbbb-1111-2222-333344445555"), "{e}");
        assert!(e.contains("one") && e.contains("two"), "{e}");

        // A branch is the other way a packet is referred to in practice,
        // and two cars can share one id prefix OR one branch name. The
        // listing must read from whichever key the row carries its id
        // under, so an assignment row is listed rather than shown as
        // `?` (envelope::job_id is the one definition).
        let by_branch = vec![
            json!({"job_id": "11111111-aaaa-1111-2222-333344445555",
                   "job_title": "car one", "metadata": {"branch": "feat/x"}}),
            json!({"job_id": "22222222-bbbb-1111-2222-333344445555",
                   "job_title": "car two", "metadata": {"branch": "feat/x"}}),
        ];
        let e = resolve(&by_branch, "feat/x").unwrap_err().to_string();
        assert!(e.contains("2 jobs match"), "{e}");
        assert!(e.contains("11111111-aaaa-1111-2222-333344445555"), "{e}");
        assert!(e.contains("22222222-bbbb-1111-2222-333344445555"), "{e}");
        assert!(e.contains("car one") && e.contains("car two"), "{e}");
    }

    #[test]
    fn patch_confirmation_reports_what_the_packet_now_holds() {
        // Every key took: the happy path reads as a receipt.
        let (out, ok) = confirm_patch(
            &json!({"a": "x", "b": 2}),
            &json!({"a": "x", "b": 2, "gone": null}),
        );
        assert!(ok, "{out}");
        assert!(out.contains("gone: removed"));

        // The silent-204 case this verb exists for: a key the API
        // ignored is a FAILURE, named per key.
        let (out, ok) = confirm_patch(&json!({"a": "x"}), &json!({"a": "y", "new": 1}));
        assert!(!ok);
        assert!(out.contains("! a: wrote"), "{out}");
        assert!(out.contains("! new:"), "{out}");

        // Sent null but the key survived: also a failure.
        let (out, ok) = confirm_patch(&json!({"stuck": 1}), &json!({"stuck": null}));
        assert!(!ok);
        assert!(out.contains("still holds"), "{out}");
    }

    /// `GET /api/jobs/d44f6152-…` trimmed to three steps. Captured with
    /// `boss-api` on 2026-09-11.
    fn packet() -> Value {
        json!({
          "id": "d44f6152-47e8-467b-b2ee-f5c99b741b98",
          "kind": "backlog-item",
          "workflow_version": 5,
          "subject": { "subject_kind": "custom", "id": "bosspipeline" },
          "title": "There is no read verb for a packet or a queue",
          "owner_id": "emp-david",
          "status": "open",
          "priority": "standard",
          "opened_on": "2026-09-11",
          "metadata": { "channel": "monitoring", "claim": "a claim\nwith a second line" },
          "steps": [
            { "kind": "trigger", "title": "Filed to the backlog", "spec_slug": "filed",
              "assignee_id": null, "status": "completed", "metadata": {} },
            { "kind": "task", "title": "Measure the claim, choose a route",
              "spec_slug": "triage", "assignee_id": "claude@algedonic.dev",
              "status": "ready", "metadata": { "authority_role": "platform-admin" } },
            { "kind": "task", "title": "Re-measure the claim", "spec_slug": "measure",
              "assignee_id": null, "status": "pending",
              "metadata": { "authority_role": "platform-admin" } }
          ]
        })
    }

    #[test]
    fn packet_read_qualifies_legacy_ops_terminals_from_the_execute_record() {
        let mut job = packet();
        job["kind"] = json!("ops-request");
        job["workflow_version"] = json!(17);
        job["status"] = json!("closed");
        job["metadata"]["outcome"] = json!("answered");
        job["steps"] = json!([
            {"spec_slug": "execute", "status": "completed", "kind": "task"},
            {"spec_slug": "answered", "status": "completed", "kind": "outcome"}
        ]);

        for (record, result) in [
            (
                json!({"disposition": "answered", "exit_code": "1"}),
                "failed (exit 1)",
            ),
            (
                json!({"disposition": "refused"}),
                "refused before invocation",
            ),
            (
                json!({"disposition": "answered", "exit_code": 75}),
                "not yet (exit 75)",
            ),
            (
                json!({"disposition": "answered"}),
                "indeterminate (the verb was invoked and no exit was recorded)",
            ),
            (
                json!({"disposition": "answered", "exit_code": "bad\nrecord"}),
                r#"indeterminate (the recorded exit is not an exit status, recorded exit "bad\nrecord")"#,
            ),
            (
                json!({"disposition": "answered", "exit_code": "124", "output": "[ops-runner: command killed at 60s timeout]"}),
                "failed (exit 124, wrapper timed out)",
            ),
            (
                json!({"disposition": "answered", "exit_code": 0, "effect": "read-back"}),
                "exit 0, effect shown",
            ),
            (
                json!({"disposition": "answered", "exit_code": 0, "effect_unproven": "missing"}),
                "exit 0, effect not shown",
            ),
            (
                json!({"disposition": "answered", "exit_code": 0, "effect_unread": "no read-back"}),
                "exit 0, effect unread",
            ),
            (json!({"disposition": "answered", "exit_code": 0}), "exit 0"),
        ] {
            job["steps"][0]["metadata"] = record;
            let out = render_packet(&job, 140);
            assert!(
                out.lines()
                    .any(|line| line == format!("Execution result  {result}")),
                "{out}"
            );
            assert!(out.lines().any(|line| {
                line.split_whitespace().collect::<Vec<_>>().starts_with(&[
                    "completed",
                    "answered",
                    "outcome",
                ])
            }));
        }

        job["steps"][0]["status"] = json!("active");
        assert!(!render_packet(&job, 140).contains("Execution result"));
        job["steps"][0]["status"] = json!("completed");
        job["kind"] = json!("backlog-item");
        assert!(!render_packet(&job, 140).contains("Execution result"));
    }

    #[test]
    fn packet_read_shows_effective_company_outcome_for_backlog_only() {
        let mut job = packet();
        for metadata in [
            json!({}),
            json!({ "company_outcome": "" }),
            json!({ "company_outcome": null }),
            json!({ "company_outcome": 7 }),
        ] {
            job["metadata"] = metadata;
            let out = render_packet(&job, 120);
            assert!(
                out.lines().any(|line| line == "company outcome upkeep"),
                "{out}"
            );
        }

        job["metadata"]["company_outcome"] = json!("public-front-door");
        let out = render_packet(&job, 120);
        assert!(
            out.lines()
                .any(|line| line == "company outcome public-front-door"),
            "{out}"
        );

        job["metadata"]["company_outcome"] = json!("legacy\nvalue");
        let out = render_packet(&job, 120);
        assert!(
            out.lines()
                .any(|line| line == r"company outcome legacy\nvalue"),
            "{out}"
        );

        job["kind"] = json!("ship-a-change");
        assert!(!render_packet(&job, 120).contains("company outcome "));
    }

    /// Readers first (design 67f17da0 D3; repair of review c60157e0,
    /// 2026-12-09): the packet's header line prints its priority served as
    /// a word or as a number the same way, through the one reader. Read as
    /// a string, a number printed `priority -`.
    #[test]
    fn the_header_prints_a_served_priority_number_as_its_word() {
        for (served, printed) in [
            (json!("standard"), "priority standard"),
            (json!(800), "priority urgent"),
            (json!(650), "priority 650"),
            (json!(null), "priority -"),
        ] {
            let mut job = packet();
            job["priority"] = served.clone();
            let out = render_packet(&job, 120);
            assert!(
                out.contains(&format!("{printed}   opened")),
                "{served}: {out}"
            );
        }
    }

    #[test]
    fn the_render_answers_what_kind_which_step_is_ready_and_who_owns_it() {
        let out = render_packet(&packet(), 120);

        // WHAT KIND OF PACKET: the kind AND the protocol version it is
        // pinned to. Without the version a reader cannot resolve a step
        // slug against the Workflow row the packet is actually running.
        assert!(out.contains("backlog-item v5"), "{out}");
        assert!(out.contains("status open"), "{out}");
        assert!(out.contains("owner emp-david"), "{out}");
        assert!(out.contains("custom/bosspipeline"), "{out}");

        // WHICH STEP IS READY: marked, and the slug is the handle —
        // `title` is prose that gets reworded between versions.
        let now: Vec<&str> = out
            .lines()
            .filter(|l| l.trim_start().starts_with('*'))
            .collect();
        assert_eq!(now.len(), 1, "exactly one step is where it is: {out}");
        assert!(now[0].contains("triage"), "{out}");

        // WHO OWNS IT: the holder, and who is ALLOWED to complete it.
        assert!(now[0].contains("claude@algedonic.dev"), "{out}");
        assert!(now[0].contains("platform-admin"), "{out}");

        // Every step appears with its slug and kind, not just the ready
        // one — a reader asks "what comes next" as often as "what now".
        for slug in ["filed", "triage", "measure"] {
            assert!(out.contains(slug), "missing step {slug}: {out}");
        }
        assert!(out.contains("trigger"), "a step's kind rides too: {out}");
        assert!(out.contains("steps (3)"), "{out}");

        // Narrow terminals: every table row fits, so the step list stays
        // one packet-step per line rather than wrapping into a mess. The
        // TITLE line is content and is left whole — truncating what the
        // packet is about to make a column line up is the wrong trade.
        let narrow = render_packet(&packet(), 64);
        for line in narrow.lines().filter(|l| l.starts_with("  ")) {
            assert!(line.chars().count() <= 64, "{line:?} in:\n{narrow}");
        }
    }

    #[test]
    fn the_render_lists_metadata_keys_and_says_where_the_full_copy_is() {
        let out = render_packet(&packet(), 120);
        assert!(out.contains("metadata (2 key(s))"), "{out}");
        assert!(out.contains("channel"), "{out}");
        assert!(
            out.contains("a claim with a second line"),
            "a folded value, not a dropped second line: {out}"
        );
        // A reduction that does not say where the full copy is throws
        // away the only copy (CLAUDE.md §Diagnosis).
        assert!(out.contains("--json"), "{out}");
    }

    #[test]
    fn packet_read_distinguishes_evidence_terminal_from_legacy_delivery() {
        let mut run = packet();
        run["kind"] = json!("agent-run");
        run["status"] = json!("closed");
        run["metadata"] = json!({
            "packet": "e06ae1eb-da3f-43fd-9cdf-d213fcaa30d0",
            "step": "build",
            "claim_receipt": {
                "id": "c8817773-8af1-43a1-b102-00e521ddf055",
                "job_id": "e06ae1eb-da3f-43fd-9cdf-d213fcaa30d0",
                "spec_slug": "build"
            },
            "report": "No edits, push, preflight, car, gate, or live changes."
        });
        run["steps"] = json!([
            { "kind": "task", "spec_slug": "building", "status": "completed",
              "metadata": { "result": "delivered" } },
            { "kind": "outcome", "spec_slug": "landed", "status": "completed" }
        ]);
        let unresolved = "Legacy delivered result lacks a matching receipt on this packet";
        let out = render_packet(&run, 120);
        assert!(out.contains(unresolved), "{out}");
        assert!(out.contains("landed"), "{out}");
        assert!(
            !out.contains("Recorded terminal: evidence-recorded"),
            "{out}"
        );

        run["steps"][0]["metadata"]["delivered"] = json!({
            "car": "e06ae1eb-da3f-43fd-9cdf-d213fcaa30d0",
            "step": "c8817773-8af1-43a1-b102-00e521ddf055"
        });
        assert!(!render_packet(&run, 120).contains(unresolved));
        run["steps"][0]["metadata"]["delivered"]["packet"] = json!("another-job");
        assert!(render_packet(&run, 120).contains(unresolved));
        run["steps"][0]["metadata"]["delivered"]
            .as_object_mut()
            .unwrap()
            .remove("packet");
        run["steps"][0]["metadata"]["delivered"]["step"] = json!("another-step");
        assert!(render_packet(&run, 120).contains(unresolved));

        run["steps"][0]["metadata"] = json!({"result": "evidence-only"});
        run["steps"][1]["spec_slug"] = json!("evidence-recorded");
        let unresolved = "Evidence-recorded terminal lacks a matching receipt";
        assert!(render_packet(&run, 120).contains(unresolved));

        let report = run["metadata"]["report"].as_str().unwrap();
        run["steps"][1]["metadata"] = json!({"evidence_receipt": {
            "schema": 1,
            "run": run["id"],
            "parent_job": run["metadata"]["packet"],
            "parent_step": run["metadata"]["claim_receipt"]["id"],
            "reason": "Captured evidence for the next station run.",
            "report_sha256": boss_jobs::execution_inputs::sha256_hex(report.as_bytes())
        }});
        assert!(render_packet(&run, 120).contains("Recorded terminal: evidence-recorded"));

        let bound = run.clone();
        run["metadata"]["report"] =
            json!("No edits, push, preflight, car, gate, or live changes. ");
        assert!(render_packet(&run, 120).contains(unresolved));
        run = bound.clone();
        run["steps"][1]["metadata"]["evidence_receipt"]["parent_step"] =
            json!("0a3dc0aa-cc59-4f57-9a6b-667c376bee89");
        assert!(render_packet(&run, 120).contains(unresolved));
        run = bound.clone();
        run["metadata"]["claim_receipt"]["spec_slug"] = json!("triage");
        assert!(render_packet(&run, 120).contains(unresolved));
        run = bound.clone();
        run["steps"][1]["metadata"]["evidence_receipt"]["reason"] = json!("é".repeat(4096));
        assert!(render_packet(&run, 120).contains(unresolved));
        run = bound;
        run["metadata"]["handed_to_gate"] = json!({"gate_run": "a-gate"});
        assert!(
            render_packet(&run, 120)
                .contains("Evidence-recorded terminal conflicts with delivery evidence")
        );
        run["steps"][1]["status"] = json!("ready");
        assert!(!render_packet(&run, 120).contains("Recorded terminal: evidence-recorded"));
    }

    #[test]
    fn packet_read_names_an_unbound_legacy_rule_receipt() {
        let mut run = packet();
        run["kind"] = json!("agent-run");
        run["status"] = json!("closed");
        run["metadata"] = json!({
            "packet": "ad82090a-995d-420c-869b-84ef5ae4150c",
            "step": "triage"
        });
        run["steps"] = json!([
            { "kind": "task", "spec_slug": "building", "status": "completed",
              "metadata": { "result": "delivered", "delivered": {
                "car": "ad82090a-995d-420c-869b-84ef5ae4150c",
                "step": "eb98bac2-18f4-4e5a-ad32-d936559ae167",
                "by_rule": "agent-run-delivers-when-its-step-is-done"
              } } },
            { "kind": "outcome", "spec_slug": "landed", "status": "completed" }
        ]);

        let present =
            "Legacy rule-written delivery receipt is present with no verified step binding";
        let missing = "Legacy delivered result lacks a matching receipt on this packet";
        let out = render_packet(&run, 120);
        assert!(out.contains(present), "{out}");
        assert!(out.contains("landed"), "{out}");
        assert!(!out.contains(missing), "{out}");

        let delivery = &mut run["steps"][0]["metadata"]["delivered"];
        delivery.as_object_mut().unwrap().remove("step");
        assert!(render_packet(&run, 120).contains(present));

        run["steps"][0]["metadata"]["delivered"]["packet"] = json!("another-job");
        assert!(render_packet(&run, 120).contains(missing));
    }

    #[test]
    fn a_gate_run_renders_its_verdict_and_names_what_failed() {
        let red = json!({
          "id": "326f1532-d981-41dc-a080-0fcf6033e0b0",
          "kind": "gate-run", "workflow_version": 3, "status": "closed",
          "title": "Gate fix/x", "metadata": { "branch": "fix/x" },
          "steps": [{
            "spec_slug": "record-verdict", "kind": "gate-verdict",
            "title": "Record the receipt", "status": "completed",
            "metadata": { "receipt": "{\"verdict\":\"red\",\"mode\":\"full\",\"head\":\"abc1234\",\"checks\":[{\"name\":\"test\",\"result\":\"fail\",\"seconds\":90}],\"fails\":[\"test: one case panicked\"]}" }
          }]
        });
        let out = render_packet(&red, 120);
        assert!(out.contains("receipt"), "{out}");
        assert!(out.contains("red"), "{out}");
        assert!(out.contains("head abc1234"), "{out}");
        // A verdict someone must go re-derive is not a verdict.
        assert!(out.contains("test: one case panicked"), "{out}");
        // A packet with no receipt renders no receipt line at all.
        assert!(!render_packet(&packet(), 120).contains("receipt"));
    }

    #[test]
    fn the_station_table_names_the_stations_own_facts_and_one_row_per_packet() {
        // `GET /api/stations/q.platform-admin.task/queue`, trimmed to two
        // rows. Captured with `boss-api` on 2026-09-11: the rows are
        // packet envelopes keyed `id`, and they carry NO steps.
        let body = json!({
          "station": "q.platform-admin.task", "kind": "constraint",
          "discipline": ["priority", "age"], "lens": null, "total": 61,
          "data": [
            { "id": "ac356440-2aab-4d0d-af09-93a6f6488ba6",
              "kind": "rotate-a-credential", "status": "open", "priority": "urgent",
              "opened_on": "2026-09-03", "owner_id": "emp-david",
              "title": "Maiden rotation: the broker's first self-managed token (v2)",
              "metadata": {} },
            { "id": "290a5269-c026-4ea7-bd11-1410521aa391",
              "kind": "backlog-item", "status": "open", "priority": "urgent",
              "opened_on": "2026-09-10", "owner_id": "emp-david",
              "title": "ESTATE ALARM: disk_tight:w-1 persisted", "metadata": {} }
          ]
        });
        let out = station_table(&body, 120).expect("a station body with rows");

        // The station's own facts, which are the reason to ask a station
        // rather than list jobs: depth and discipline.
        assert!(out.contains("q.platform-admin.task"), "{out}");
        assert!(out.contains("constraint"), "{out}");
        assert!(out.contains("priority, age"), "{out}");

        // A LIMIT IS NOT A FILTER: the page shows 2 of 61 and must say
        // so, or the reader answers a smaller question without knowing.
        assert!(out.contains("61"), "the station's real depth: {out}");
        assert!(out.contains('2'), "and how many this page holds: {out}");

        // One line per packet, keyed `id` — the spelling that made a
        // filed design-doc read as NOT VISIBLE on its own station.
        assert!(out.contains("ac356440"), "{out}");
        assert!(out.contains("290a5269"), "{out}");
        assert!(out.contains("rotate-a-credential"), "{out}");
        assert!(out.lines().all(|l| l.chars().count() <= 120), "{out}");

        // An EMPTY queue says it is empty. A table with no rows under a
        // header reads identically to a failed read, which is the whole
        // defect class this verb exists for.
        let empty = json!({"station": "loading-dock", "kind": "equipment",
                           "discipline": ["priority"], "total": 0, "data": []});
        let empty = station_table(&empty, 120).expect("an empty queue is an answer");
        assert!(empty.contains("empty"), "{empty}");
    }

    /// Readers first (design 67f17da0 D3, 2026-12-08): a station row
    /// served with its priority as the NUMBER prints as with the word —
    /// a string read printed `?` for every row once the wire served one.
    #[test]
    fn a_station_row_prints_a_served_priority_number_as_its_word() {
        let body = |p: Value| {
            json!({"station": "s", "kind": "constraint", "discipline": ["priority"],
                   "total": 1, "data": [{"id": "ac356440-2aab-4d0d-af09-93a6f6488ba6",
                   "kind": "backlog-item", "priority": p, "opened_on": "2026-09-03",
                   "title": "A row"}]})
        };
        let word = station_table(&body(json!("urgent")), 120).unwrap();
        assert_eq!(station_table(&body(json!(800)), 120).unwrap(), word);
        assert!(word.contains("urgent"), "{word}");
        let between = station_table(&body(json!(650)), 120).unwrap();
        assert!(between.contains(" 650 "), "{between}");
    }

    #[test]
    fn list_lines_cut_to_width_and_carry_the_short_id() {
        let row = json!({"id": "abcdef12-3456-7890-aaaa-bbbbccccdddd",
                         "kind": "backlog-item", "status": "open",
                         "title": "a very long title that will not fit in a narrow terminal at all"});
        let line = list_line(&row, 40);
        assert!(line.starts_with("abcdef12  backlog-item  open"), "{line}");
        assert_eq!(line.chars().count(), 40, "{line}");
        assert!(line.ends_with("..."));
        // Wide enough: untouched.
        assert!(!list_line(&row, 200).ends_with("..."));
    }

    #[test]
    fn two_where_values_compose_one_containment_object() {
        // `--where branch=feat/x --where merged=true` is ONE `metadata=`
        // document, url-encoded, so the server's `@>` reads both at once.
        let path = list_query(
            Some("ship-a-change"),
            "open",
            50,
            &["branch=feat/x".to_string(), "merged=true".to_string()],
            &[],
        )
        .unwrap();
        assert!(path.starts_with("/api/jobs?status=open&limit=50"), "{path}");
        assert!(path.contains("&kind=ship-a-change"), "{path}");
        // RFC 3986: `{` `"` `:` `/` `,` `}` are all percent-encoded, so a
        // value carrying `&` or `+` can never split the query.
        assert!(
            path.contains(
                "&metadata=%7B%22branch%22%3A%22feat%2Fx%22%2C%22merged%22%3A%22true%22%7D"
            ),
            "{path}"
        );
        assert!(!path.contains("metadata_has"), "{path}");
        // Nothing asked: nothing sent. The old query, byte for byte.
        assert_eq!(
            list_query(None, "open", 50, &[], &[]).unwrap(),
            "/api/jobs?status=open&limit=50"
        );
    }

    #[test]
    fn list_query_encodes_the_unassigned_ready_step_as_one_value() {
        let path = list_query(Some("approval"), "open", 10, &[], &[]).unwrap();
        assert_eq!(
            with_unassigned_ready_step(path, "decide&other=+"),
            "/api/jobs?status=open&limit=10&kind=approval&unassigned_ready_step=decide%26other%3D%2B"
        );
    }

    #[test]
    fn filtered_list_requires_the_unassigned_ready_step_and_total_receipts() {
        let matches = json!({"data": [], "total": 0, "unassigned_ready_step": "decide"});
        assert_eq!(list_total(Some(&matches), Some("decide")).unwrap(), Some(0));
        for unread in [
            json!({"data": [], "total": 0}),
            json!({"data": [], "total": 0, "unassigned_ready_step": "other"}),
            json!({"data": [], "unassigned_ready_step": "decide"}),
        ] {
            assert!(
                list_total(Some(&unread), Some("decide")).is_err(),
                "{unread}"
            );
        }
        assert_eq!(list_total(None, None).unwrap(), None);
    }

    #[test]
    fn a_where_value_keeps_everything_after_the_first_equals() {
        let doc = where_object(&["note=a=b".to_string()]).unwrap();
        assert_eq!(doc, json!({"note": "a=b"}));
        // A key or value the JSON must escape composes valid wire text,
        // so the server's parser reads back exactly what was typed.
        let doc = where_object(&[r#"say "hi"=back\slash"#.to_string()]).unwrap();
        assert_eq!(doc, json!({"say \"hi\"": "back\\slash"}));
        // The same key twice cannot both hold in one flat object; one
        // would win silently. Refused instead — in the SERVER's words:
        // the wire text this door would send, repeats and all, is judged
        // by `boss_jobs::metadata_containment::parse`, so the sentence is
        // the 400's byte for byte behind the flag's name. Until
        // 2026-09-14 this side had its own "names k twice" sentence for
        // the same fact (backlog a452b11a).
        let e = where_object(&["k=1".to_string(), "k=2".to_string()]).unwrap_err();
        let server = boss_jobs::metadata_containment::parse(r#"{"k":"1","k":"2"}"#).unwrap_err();
        assert_eq!(e.to_string(), format!("--where {server}"));
        assert!(e.to_string().ends_with("key \"k\" repeated"), "{e}");
        // No `=` at all is not a filter; it is refused with the shape.
        let e = where_object(&["branch".to_string()]).unwrap_err();
        assert!(e.to_string().contains("key=value"), "{e}");
        let e = where_object(&["=v".to_string()]).unwrap_err();
        assert!(e.to_string().contains("key=value"), "{e}");
    }

    #[test]
    fn a_where_document_is_judged_by_the_servers_containment_rule() {
        // What `--where` composes passes the server's rule for
        // `metadata=` — the ONE definition both doors call
        // (`boss_jobs::metadata_containment`), so a document the terminal
        // sends is one the server takes. Until 2026-09-14 the two sides
        // each decided the shape alone, related by a comment (backlog
        // 88a3b072).
        let doc = where_object(&["branch=feat/x".to_string(), "merged=true".to_string()]).unwrap();
        assert_eq!(
            boss_jobs::metadata_containment::check(&doc).map(Value::Object),
            Ok(doc)
        );
        // Should this door ever build something wider than flat strings,
        // it is refused HERE, before the round trip, with the terminal's
        // flag in front of byte for byte what the 400 would carry.
        for bad in [json!({"a": {"b": "c"}}), json!({"n": 1}), json!(["a"])] {
            let said = where_containment(&bad.to_string()).unwrap_err().to_string();
            assert!(
                said.starts_with("--where must be"),
                "the terminal names ITS parameter in front of the rule: {bad}: {said}"
            );
            assert!(
                said.contains(boss_jobs::metadata_containment::RULE),
                "{bad}: {said}"
            );
            let server = boss_jobs::metadata_containment::check(&bad).unwrap_err();
            assert_eq!(said, format!("--where {server}"), "{bad}");
        }
    }

    #[test]
    fn has_is_one_identifier_validated_like_the_server() {
        let path = list_query(None, "open", 50, &[], &["proof_probe".to_string()]).unwrap();
        assert!(path.ends_with("&metadata_has=proof_probe"), "{path}");
        // The server's own rule sentence — read from the ONE definition
        // both doors call (`boss_jobs::metadata_key`), not retyped here,
        // so the terminal refuses BEFORE the round trip and says the
        // same thing the 400 would. Until 2026-09-14 this string and the
        // check behind it were a second copy (backlog b46e9d8e).
        for bad in ["steps.0", "9lives", "a-b", ""] {
            let e = list_query(None, "open", 50, &[], &[bad.to_string()]).unwrap_err();
            let said = e.to_string();
            assert!(
                said.starts_with("--has must be"),
                "the terminal names ITS parameter in front of the rule: {bad:?}: {said}"
            );
            assert!(
                said.contains(boss_jobs::metadata_key::RULE),
                "{bad:?}: {said}"
            );
            assert!(
                said.contains("dotted paths are not walked"),
                "{bad:?}: {said}"
            );
            // The whole tail after the parameter's name is the shared
            // check's own word — byte for byte what the 400 carries.
            let server = boss_jobs::metadata_key::check(bad).unwrap_err();
            assert_eq!(said, format!("--has {server}"), "{bad:?}");
        }
        // The API takes ONE `metadata_has`; two is refused with a sentence
        // rather than one of them silently dropped.
        let e = list_query(None, "open", 50, &[], &["a".to_string(), "b".to_string()]).unwrap_err();
        assert!(e.to_string().contains("one"), "{e}");
        assert!(e.to_string().contains("\"a\""), "{e}");
        assert!(e.to_string().contains("\"b\""), "{e}");
    }

    #[test]
    fn the_list_footer_says_when_the_page_is_smaller_than_the_answer() {
        // A LIMIT IS NOT A FILTER: 50 rows of 184 must say so.
        assert_eq!(list_footer(50, Some(184)), "boss job: showing 50 of 184");
        // The whole answer fits: the old line, unchanged.
        assert_eq!(list_footer(3, Some(3)), "boss job: 3 row(s)");
        // A body with no `total` cannot claim more than it shows.
        assert_eq!(list_footer(3, None), "boss job: 3 row(s)");
    }

    // ------------------------------------------------------------------
    // `boss job file` against the REAL admission (backlog 443eedc9).
    //
    // Measured 2026-09-27: two cars landed within hours, each right on
    // its own gate — the CLI stamped `opened_by` from BOSS_ACTOR, and
    // admission (958edca6) began stamping it from the signed caller and
    // refusing a create whose value names anyone else. On the live
    // stack the login door rewrites `claude@algedonic.dev` to
    // `agent-claude` before admission reads it, so the CLI's value
    // named "someone else" and EVERY backlog-item filing answered 422.
    // Neither car's tests could see the other half. This drives the
    // verb's own create path through the jobs router, its admission
    // and the login door as the binary mounts it, in memory — so the
    // two can never contradict again without a red here (CLAUDE.md §9a).
    // ------------------------------------------------------------------
    // `pub(crate)` so `boss job early` drives its filing through this
    // same router rather than a second copy of it (backlog 66304b06).
    /// `--decider` lands as `metadata.decider` (backlog 65396fb4): said
    /// once it is merged, said twice and disagreeing it is refused, and a
    /// blank names no one.
    #[test]
    fn decider_is_merged_once_and_refused_blank_or_contradicted() {
        use super::with_decider;
        use serde_json::json;
        assert_eq!(with_decider(None, None).unwrap(), None);
        assert_eq!(
            with_decider(None, Some(" emp-alice ")).unwrap(),
            Some(json!({"decider": "emp-alice"}))
        );
        assert_eq!(
            with_decider(Some(json!({"question": "q"})), Some("agent-codex")).unwrap(),
            Some(json!({"question": "q", "decider": "agent-codex"}))
        );
        assert_eq!(
            with_decider(Some(json!({"decider": "emp-alice"})), Some("emp-alice")).unwrap(),
            Some(json!({"decider": "emp-alice"}))
        );
        let err = with_decider(Some(json!({"decider": "emp-bob"})), Some("emp-alice"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("say it once"), "{err}");
        let err = with_decider(None, Some("  ")).unwrap_err().to_string();
        assert!(err.contains("names no one"), "{err}");
        let err = with_decider(Some(json!([1])), Some("emp-alice"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("JSON object"), "{err}");
    }

    pub(crate) mod filing_meets_admission {
        use std::sync::Arc;

        use boss_jobs::registry::seedable_platform_workflows;
        use boss_jobs::{
            InMemoryJobs, InMemoryWorkflows, JobFilter, JobsRepository, WorkflowRegistry,
        };
        use boss_policy_client::{FakePolicyClient, PolicyClient};
        use serde_json::json;

        use super::super::{Filing, Origin, file_on};

        /// The login the CLI signs with (BOSS_ACTOR on the pod) and the
        /// actor the agents registry maps it to — the two spellings the
        /// live refusal named.
        pub(crate) const LOGIN: &str = "claude@algedonic.dev";
        pub(crate) const AGENT: &str = "agent-claude";

        pub(crate) async fn serve() -> (String, Arc<InMemoryJobs>) {
            let jobs = Arc::new(InMemoryJobs::new());
            let policy: Arc<dyn PolicyClient> = Arc::new(
                // The SHIPPED platform grants (`default_rules`), not a
                // hand-picked few: the human-road test below must fail if
                // the platform-admin a person signs in as cannot take a
                // step of it (backlog b7b02024, re-review D1).
                FakePolicyClient::builder().with_default_rules().build(),
            );
            let bus = boss_testing::RecordingEventBus::new();
            let bus_dyn: Arc<dyn boss_core::port::EventBus> = bus.clone();
            let publisher = boss_core::publisher::DomainPublisher::new(bus_dyn, "jobs");
            let kinds = Arc::new(InMemoryWorkflows::for_fixture());
            for spec in seedable_platform_workflows() {
                kinds.seed(spec).expect("seed platform kind");
            }
            // One agents registry, served three ways as boss_jobs_api.rs
            // serves it: the login door, the release door's actor rows, and
            // `GET /api/agents`, which `boss review` reads to tell a car's
            // builder from its reviewer (backlog 8e97a4ec).
            let agents =
                Arc::new(boss_jobs::agents::InMemoryAgents::new().with_agent(AGENT, [LOGIN]));
            let state = boss_jobs::http::JobsApiState {
                kind_registry: Some(kinds as Arc<dyn WorkflowRegistry>),
                agents: Some(agents.clone()),
                ..boss_jobs::http::JobsApiState::minimal(
                    jobs.clone(),
                    bus,
                    publisher.clone(),
                    policy,
                    Arc::new(boss_clock_client::WallClockClient),
                )
            };
            let registry =
                boss_jobs::agents::http::router(boss_jobs::agents::http::AgentsApiState {
                    registry: agents.clone(),
                    classes: None,
                    departments: None,
                    pools: None,
                    stations: None,
                });
            let door = Arc::new(boss_jobs::agents::LoginDoor::new(agents, publisher));
            let app = boss_jobs::http::router(state).merge(registry).layer(
                axum::middleware::from_fn_with_state(door, boss_jobs::agents::resolve_login),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move {
                axum::serve(listener, app).await.unwrap();
            });
            (format!("http://{addr}"), jobs)
        }

        pub(crate) fn wire(base: String) -> crate::steps::Wire {
            crate::steps::Wire::at(
                base,
                Some(crate::identity::Caller {
                    id: LOGIN.into(),
                    source: crate::identity::Source::Env,
                }),
            )
            .unwrap()
        }

        fn filing(metadata: Option<serde_json::Value>) -> Filing<'static> {
            Filing {
                kind: "backlog-item",
                title: "A backlog item filed through the verb",
                priority: None,
                subject_id: None,
                channel: Some("roadmap"),
                metadata,
            }
        }

        fn no_origin() -> Origin {
            Origin {
                source: None,
                area: Some("cli".into()),
                defect_class: None,
                not_duplicate: Default::default(),
            }
        }

        async fn stored(jobs: &InMemoryJobs) -> Vec<boss_core::job::Job> {
            jobs.list_jobs(&JobFilter::default(), 10, 0)
                .await
                .unwrap()
                .0
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn the_verb_files_and_admission_records_the_signer_as_filer() {
            let (base, jobs) = serve().await;
            let report = file_on(&wire(base), filing(None), no_origin())
                .await
                .expect("admitted");
            assert!(report.contains("boss job: filed"), "{report}");
            let rows = stored(&jobs).await;
            assert_eq!(rows.len(), 1, "one packet landed");
            let md = &rows[0].metadata;
            // Admission's spelling — the actor the login resolved to.
            assert_eq!(md["opened_by"], AGENT, "{md}");
            assert_eq!(md["input_channel"], "roadmap", "{md}");
            assert_eq!(md["area"], "cli", "{md}");
            assert!(
                report.contains(AGENT),
                "the report names the filer: {report}"
            );
        }

        /// AN APPROVAL NAMES WHO DECIDES (backlog 65396fb4), through the
        /// real router and the shipped approval row: filed with no
        /// decider it is refused naming the field and nothing lands;
        /// filed with `--decider` its decide step opens put to them, read
        /// back off the stored step; and the filer cannot ask itself.
        #[tokio::test(flavor = "multi_thread")]
        async fn an_approval_is_filed_with_its_decider_and_refused_without_one() {
            let (base, jobs) = serve().await;
            let approval = |md: Option<serde_json::Value>| Filing {
                kind: "approval",
                title: "Withdraw the car?",
                priority: None,
                subject_id: None,
                channel: None,
                metadata: md,
            };
            let err = file_on(&wire(base.clone()), approval(None), no_origin())
                .await
                .expect_err("an approval asking no one is refused");
            let err = format!("{err:#}");
            assert!(err.contains("422"), "{err}");
            assert!(err.contains("metadata.decider"), "{err}");
            assert!(stored(&jobs).await.is_empty(), "nothing landed: {err}");

            let md = super::super::with_decider(None, Some(AGENT)).unwrap();
            let err = file_on(&wire(base.clone()), approval(md), no_origin())
                .await
                .expect_err("the filer cannot be the decider");
            assert!(format!("{err:#}").contains("filer"), "{err:#}");
            assert!(stored(&jobs).await.is_empty(), "nothing landed");

            let md = super::super::with_decider(None, Some("emp-david")).unwrap();
            let report = file_on(&wire(base), approval(md), no_origin())
                .await
                .expect("an approval naming its decider files");
            assert!(report.contains("boss job: filed"), "{report}");
            let rows = stored(&jobs).await;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].metadata["decider"], "emp-david");
            let steps = jobs.list_steps(&rows[0].id).await.unwrap();
            let decide = steps
                .iter()
                .find(|s| s.spec_slug.as_deref() == Some("decide"))
                .expect("a decide step");
            assert_eq!(decide.assignee_id.as_deref(), Some("emp-david"));
        }

        /// Review 48d91cdd F1 (2026-12-18): `boss job file --priority 650`
        /// sent the token as the JSON string "650", which the create's
        /// typed reader refuses (a quoted number is no priority), so the
        /// number the help offers answered 422. Through the real router, a
        /// decimal token files as that number.
        #[tokio::test(flavor = "multi_thread")]
        async fn a_number_filed_through_the_verb_is_stored_as_that_number() {
            let (base, jobs) = serve().await;
            let at = |priority| Filing {
                priority: Some(priority),
                ..filing(None)
            };
            let report = file_on(&wire(base.clone()), at("650"), no_origin())
                .await
                .expect("a number 0..=1000 files");
            assert!(report.contains("boss job: filed"), "{report}");
            let numbers: Vec<u16> = stored(&jobs)
                .await
                .iter()
                .map(|j| j.priority.number())
                .collect();
            assert_eq!(numbers, vec![650]);
        }

        /// SUPERSEDED AREAS REFUSE NEW ITEMS (backlog f4b0ad41 rule 1),
        /// through the real router: `boss job file --area it-map` is
        /// refused, nothing lands, and the refusal names reconstruction
        /// step 2 — the same 422 any other caller of `POST /api/jobs`
        /// meets, because the rule lives in admission
        /// (`boss_jobs::superseded_area`), not in this verb. An area the
        /// list does not name still files.
        #[tokio::test(flavor = "multi_thread")]
        async fn a_backlog_item_about_a_superseded_area_is_refused_naming_its_step() {
            let (base, jobs) = serve().await;
            let in_area = |area: &str| Origin {
                source: None,
                area: Some(area.into()),
                defect_class: None,
                not_duplicate: Default::default(),
            };
            let err = file_on(&wire(base.clone()), filing(None), in_area("it-map"))
                .await
                .expect_err("an item about the v1 map is refused");
            let err = format!("{err:#}");
            assert!(err.contains("422"), "{err}");
            assert!(err.contains("reconstruction step 2"), "{err}");
            assert!(err.contains("converge the visuals"), "{err}");
            assert!(stored(&jobs).await.is_empty(), "nothing landed: {err}");

            let err = file_on(&wire(base.clone()), filing(None), in_area("systemd-timers"))
                .await
                .expect_err("an item about systemd timers is refused");
            assert!(
                format!("{err:#}").contains("reconstruction step 6"),
                "{err:#}"
            );
            assert!(stored(&jobs).await.is_empty(), "nothing landed");

            let report = file_on(&wire(base), filing(None), in_area("station-tree"))
                .await
                .expect("an area the list does not name files");
            assert!(report.contains("boss job: filed"), "{report}");
            assert_eq!(stored(&jobs).await.len(), 1);
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn a_bundle_review_records_each_member_at_the_reviewed_head() {
            use crate::review_verdict::{ReviewJudgment, ReviewSourceRepo, record_judgment_in};
            use clap::Parser;

            const BUILDER: &str = "b0b0b0b0-0000-4000-8000-000000000000";
            const PRIMARY: &str = "aaaaaaaa-0000-4000-8000-000000000001";
            const MEMBER: &str = "aaaaaaaa-0000-4000-8000-000000000002";
            const FOREIGN: &str = "aaaaaaaa-0000-4000-8000-000000000003";
            let source = ReviewSourceRepo::new();
            let (base, jobs) = serve().await;
            a_held_car_at_the_dock_with_answers(
                &jobs,
                BUILDER,
                LOGIN,
                &source.head,
                Some((PRIMARY, MEMBER)),
            )
            .await;
            let wire = crate::steps::Wire::at(
                base,
                Some(crate::identity::Caller {
                    id: HUMAN.into(),
                    source: crate::identity::Source::Env,
                }),
            )
            .unwrap();
            let run = a_review_run_filed_by(&wire).await;
            for (case, declarations, refusal) in [
                (
                    "too few verdicts",
                    vec![format!("{PRIMARY}=release")],
                    "supply exactly one member verdict for each of the 2 declared items".into(),
                ),
                (
                    "duplicate member",
                    vec![format!("{PRIMARY}=release"), format!("{PRIMARY}=release")],
                    format!("duplicate member verdict for item {PRIMARY}"),
                ),
                (
                    "undeclared member in place of a declared member",
                    vec![format!("{PRIMARY}=release"), format!("{FOREIGN}=release")],
                    format!("missing member verdict for declared item {MEMBER}"),
                ),
                (
                    "undeclared member alongside all declared members",
                    vec![
                        format!("{PRIMARY}=release"),
                        format!("{MEMBER}=release"),
                        format!("{FOREIGN}=release"),
                    ],
                    "supply exactly one member verdict for each of the 2 declared items".into(),
                ),
                (
                    "inconsistent overall verdict",
                    vec![format!("{PRIMARY}=release"), format!("{MEMBER}=changes")],
                    "overall verdict must be release only when every member verdict is release"
                        .into(),
                ),
            ] {
                let issue = record_judgment_in(
                    source.path(),
                    &wire,
                    "feat/held",
                    ReviewJudgment {
                        verdict: "release",
                        findings: "I reviewed both members against the head.",
                        findings_items: None,
                        member_verdicts: &declarations,
                    },
                    Some(&run),
                    |r| source.forge(r),
                )
                .await
                .expect_err("incomplete or inconsistent declarations are refused");
                assert_eq!(format!("{issue:#}"), refusal, "{case}");
                assert!(
                    wire.packet(&run).await.unwrap()["metadata"]["review"].is_null(),
                    "{case} left a review record"
                );
            }
            // Parse the full CLI without stacking Clap's command tree on
            // top of the running HTTP fixture's async frame.
            let (car, verdict, member_verdict) = tokio::task::spawn_blocking(|| {
                let parsed = crate::Cli::try_parse_from([
                    "boss",
                    "review",
                    "feat/held",
                    "--verdict",
                    "changes",
                    "--member-verdict",
                    &format!("{MEMBER}=changes"),
                    "--member-verdict",
                    &format!("{PRIMARY}=release"),
                ])
                .expect("the ordinary review CLI accepts a repeated member declaration");
                let crate::Commands::Steps(crate::steps::Cmd::Review {
                    car,
                    verdict,
                    member_verdict,
                    ..
                }) = parsed.command
                else {
                    panic!("expected a review command");
                };
                (car, verdict, member_verdict)
            })
            .await
            .expect("the CLI parser task finishes");
            record_judgment_in(
                source.path(),
                &wire,
                &car,
                ReviewJudgment {
                    verdict: &verdict,
                    findings: "The additional answer needs a correction.",
                    findings_items: None,
                    member_verdicts: &member_verdict,
                },
                Some(&run),
                |r| source.forge(r),
            )
            .await
            .expect("both judgments are recorded through the review door");
            let record = &wire.packet(&run).await.unwrap()["metadata"]["review"];
            assert_eq!(record["reviewed_sha"], source.head);
            assert_eq!(record["verdict"], "changes");
            assert_eq!(record["findings_items"][0]["id"], "F1");
            assert_eq!(record["findings_items"][0]["severity"], "blocking");
            assert_eq!(
                record["findings_items"][0]["claim"],
                "The additional answer needs a correction."
            );
            assert_eq!(
                record["member_verdicts"],
                json!([
                    {"item": PRIMARY, "verdict": "release"},
                    {"item": MEMBER, "verdict": "changes"}
                ]),
            );
            assert!(!crate::train::parked_ready(
                &wire.packet(CAR).await.unwrap()
            ));
        }

        /// THE OPERATOR'S ROAD, WITH NO AGENT RUNNING (backlog b7b02024,
        /// DR rule 62dac114, re-review D1). A car held for its review
        /// carries `hold_sha`, so only a release naming an agent-run
        /// whose verdict is RELEASE at its head lets it board. Every
        /// agent-run on the live stack was opened by an agent; this walks
        /// the three commands `boss release --help` names, as the HUMAN
        /// `emp-david`, through the real jobs router, its admission and
        /// the login door: `boss job file --kind agent-run`, then `boss
        /// review`, then `boss release --review`. It fails if any link
        /// refuses a human — admission of an agent-run filed by one, a
        /// verdict recorded on a run no agent opened, a release by a
        /// person — and it ends at the dock: the conductor's own `dock()`
        /// and `vouches` board the car.
        #[tokio::test(flavor = "multi_thread")]
        async fn the_live_review_and_release_doors_read_hand_filed_blockers() {
            use crate::review_verdict::{
                Releaser, ReviewJudgment, ReviewSourceRepo, record_in, record_judgment_in, release,
            };
            const BUILDER: &str = "b0b0b0b0-0000-4000-8000-000000000000";
            let source = ReviewSourceRepo::new();
            let forge = |r: &str| source.forge(r);
            let (base, jobs) = serve().await;
            a_held_car_at_the_dock(&jobs, BUILDER, LOGIN, &source.head).await;
            let reviewer = crate::steps::Wire::at(
                base,
                Some(crate::identity::Caller {
                    id: HUMAN.into(),
                    source: crate::identity::Source::Env,
                }),
            )
            .unwrap();

            let old_release = a_review_run_filed_by(&reviewer).await;
            record_in(
                source.path(),
                &reviewer,
                "feat/held",
                "release",
                "",
                Some(&old_release),
                forge,
            )
            .await
            .unwrap();
            let changes = a_review_run_filed_by(&reviewer).await;
            record_in(
                source.path(),
                &reviewer,
                "feat/held",
                "changes",
                "The write needs validation",
                Some(&changes),
                forge,
            )
            .await
            .unwrap();
            let record = reviewer.packet(&changes).await.unwrap();
            assert!(
                record.pointer("/metadata/packet").is_none(),
                "hand-filed run: {record}"
            );
            let why = release(
                &reviewer,
                "feat/held",
                &old_release,
                &Releaser::default(),
                forge,
            )
            .await
            .unwrap_err();
            let why = format!("{why:#}");
            assert!(
                why.contains(&changes) && why.contains("F1") && why.contains("unresolved"),
                "{why}"
            );

            let rereview = a_review_run_filed_by(&reviewer).await;
            let why = record_in(
                source.path(),
                &reviewer,
                "feat/held",
                "release",
                "",
                Some(&rereview),
                forge,
            )
            .await
            .unwrap_err();
            let why = format!("{why:#}");
            assert!(
                why.contains(&changes) && why.contains("F1") && why.contains("unresolved"),
                "{why}"
            );
            assert!(
                reviewer
                    .packet(&rereview)
                    .await
                    .unwrap()
                    .pointer("/metadata/review")
                    .is_none()
            );
            let prior = format!(
                "[[prior]]\nreview_run = '{changes}'\nid = 'F1'\nstatus = 'resolved'\nnote = 'The write now validates input'\n"
            );
            record_judgment_in(
                source.path(),
                &reviewer,
                "feat/held",
                ReviewJudgment {
                    verdict: "release",
                    findings: "SAFE TO RELEASE WITHOUT DAVID: yes.",
                    findings_items: Some(&prior),
                    member_verdicts: &[],
                },
                Some(&rereview),
                forge,
            )
            .await
            .unwrap();
            release(
                &reviewer,
                "feat/held",
                &rereview,
                &Releaser::default(),
                forge,
            )
            .await
            .unwrap();
            assert!(crate::train::parked_ready(
                &reviewer.packet(CAR).await.unwrap()
            ));
            let unrelated = boss_jobs::car_release::review_history_path(&changes);
            let why = reviewer
                .call(reqwest::Method::GET, &unrelated, None)
                .await
                .expect_err("review history is served only for cars");
            assert!(format!("{why:#}").contains("404 Not Found"), "{why:#}");
        }

        /// THE HISTORY, THE BRIEF AND THE DOOR NAME ONE SET (backlog
        /// 66646900), walked through the real router at a repaired head. A
        /// CHANGES recorded at an earlier head with items and no marker, as
        /// car 163d34d8's 8c91885d was: the history lists its F1 and the
        /// brief asks for it, a RELEASE leaving it out is refused naming
        /// it, and the answer the brief asked for is recorded and releases
        /// the car. A prose CHANGES beside it is left out with its reason.
        #[tokio::test(flavor = "multi_thread")]
        async fn the_review_history_the_brief_and_the_door_name_one_set_of_blockers() {
            use crate::review_verdict::{
                Releaser, ReviewJudgment, ReviewSourceRepo, record_judgment_in, release,
            };
            const BUILDER: &str = "b0b0b0b0-0000-4000-8000-000000000000";
            let source = ReviewSourceRepo::new();
            let forge = |r: &str| source.forge(r);
            let (base, jobs) = serve().await;
            a_held_car_at_the_dock(&jobs, BUILDER, LOGIN, &source.head).await;
            let reviewer = crate::steps::Wire::at(
                base,
                Some(crate::identity::Caller {
                    id: HUMAN.into(),
                    source: crate::identity::Source::Env,
                }),
            )
            .unwrap();
            let earlier = |findings: serde_json::Value| {
                let mut review = json!({"car": CAR, "branch": "feat/held",
                    "reviewed_sha": "a".repeat(40), "verdict": "changes",
                    "findings": "The write is unchecked", "at": "2026-12-10T07:22:43Z"});
                if !findings.is_null() {
                    review["findings_items"] = findings;
                }
                Some(json!({ "review": review }))
            };
            let structured = a_run_filed_with(
                &reviewer,
                earlier(json!([
                    {"id": "F1", "severity": "blocking", "claim": "The write is unchecked",
                     "reproduce": "Send an empty body"},
                    {"id": "F2", "severity": "advisory", "claim": "Rename the field",
                     "reproduce": "Read it"}])),
            )
            .await;
            let prose = a_run_filed_with(&reviewer, earlier(json!(null))).await;

            let path = boss_jobs::car_release::review_history_path(CAR);
            let read = || async {
                let body = reviewer
                    .call(reqwest::Method::GET, &path, None)
                    .await
                    .unwrap()
                    .unwrap();
                body["findings"].clone()
            };
            let findings = read().await;
            assert_eq!(
                findings["blockers"],
                json!([{"review_run": structured, "id": "F1", "status": "open",
                        "claim": "The write is unchecked"}])
            );
            assert_eq!(findings["left_out"][0]["review_run"], json!(prose));
            assert_eq!(findings["left_out"].as_array().unwrap().len(), 1);

            let car = reviewer.packet(CAR).await.unwrap();
            let brief = crate::dispatch::read_applicable_findings(&car, &|path: String| {
                let reviewer = &reviewer;
                async move { reviewer.call(reqwest::Method::GET, &path, None).await }
            })
            .await
            .unwrap()
            .unwrap();
            for want in [
                format!("review_run = '{structured}'"),
                "id = 'F1'".into(),
                format!("Nothing to answer from review run {prose}: recorded in prose"),
            ] {
                assert!(brief.contains(&want), "{want}: {brief}");
            }
            assert!(!brief.contains("Rename the field"), "{brief}");

            let rereview = a_review_run_filed_by(&reviewer).await;
            let verdict = |items: Option<String>| {
                let (reviewer, rereview, source) = (&reviewer, &rereview, &source);
                async move {
                    record_judgment_in(
                        source.path(),
                        reviewer,
                        "feat/held",
                        ReviewJudgment {
                            verdict: "release",
                            findings: "SAFE TO RELEASE WITHOUT DAVID: yes.",
                            findings_items: items.as_deref(),
                            member_verdicts: &[],
                        },
                        Some(rereview),
                        forge,
                    )
                    .await
                }
            };
            let why = format!("{:#}", verdict(None).await.unwrap_err());
            assert!(
                why.contains(&structured) && why.contains("F1") && why.contains("unresolved"),
                "{why}"
            );
            verdict(Some(format!(
                "[[prior]]\nreview_run = '{structured}'\nid = 'F1'\nstatus = 'resolved'\nnote = 'The write now validates input'\n"
            )))
            .await
            .unwrap();
            assert_eq!(read().await["blockers"][0]["status"], json!("resolved"));
            release(
                &reviewer,
                "feat/held",
                &rereview,
                &Releaser::default(),
                forge,
            )
            .await
            .unwrap();
            assert!(crate::train::parked_ready(
                &reviewer.packet(CAR).await.unwrap()
            ));
        }

        /// A VERDICT THE CAR'S HISTORY WOULD NOT READ IS REFUSED BEFORE ANY
        /// WRITE (review eb532274 F2). The history counts a run opened on
        /// this car's `review` step, or a hand-filed run whose review names
        /// this car. A CHANGES recorded on any other run — opened on another
        /// car, or on this car's `landed-review` — printed success while no
        /// later judgment ever read its blocker, so a release with no answer
        /// was granted. A hand-filed run already holding another car's
        /// review is refused too: overwriting it would take that run out of
        /// the other car's history, and its blockers with it.
        #[tokio::test(flavor = "multi_thread")]
        async fn a_verdict_the_cars_history_would_not_read_is_refused_before_any_write() {
            use crate::review_verdict::{ReviewJudgment, ReviewSourceRepo, record_judgment_in};
            const BUILDER: &str = "b0b0b0b0-0000-4000-8000-000000000000";
            const OTHER: &str = "0ther000-0000-4000-8000-000000000000";
            let source = ReviewSourceRepo::new();
            let forge = |r: &str| source.forge(r);
            let (base, jobs) = serve().await;
            a_held_car_at_the_dock(&jobs, BUILDER, LOGIN, &source.head).await;
            let reviewer = crate::steps::Wire::at(
                base,
                Some(crate::identity::Caller {
                    id: HUMAN.into(),
                    source: crate::identity::Source::Env,
                }),
            )
            .unwrap();
            let items = "[[finding]]\nid = 'F1'\nseverity = 'blocking'\nclaim = 'The write is unchecked'\nreproduce = 'Send an empty body'\n";
            for (metadata, wants) in [
                (
                    json!({"packet": OTHER, "step": "review"}),
                    vec!["0ther000", "`review`"],
                ),
                (
                    json!({"packet": CAR, "step": "landed-review"}),
                    vec!["c0ffee00", "`landed-review`"],
                ),
                (
                    json!({"review": {"car": OTHER, "verdict": "changes"}}),
                    vec!["0ther000", "already records a review"],
                ),
            ] {
                let run = a_run_filed_with(&reviewer, Some(metadata.clone())).await;
                let why = record_judgment_in(
                    source.path(),
                    &reviewer,
                    "feat/held",
                    ReviewJudgment {
                        verdict: "changes",
                        findings: "The write needs validation",
                        findings_items: Some(items),
                        member_verdicts: &[],
                    },
                    Some(&run),
                    forge,
                )
                .await
                .expect_err("a verdict no history reads");
                let why = format!("{why:#}");
                assert!(why.contains("REFUSED"), "{metadata}: {why}");
                for want in wants {
                    assert!(why.contains(want), "{want} for {metadata}: {why}");
                }
                assert_eq!(
                    reviewer.packet(&run).await.unwrap()["metadata"]["review"],
                    metadata.get("review").cloned().unwrap_or(json!(null)),
                    "nothing written onto {run}"
                );
            }
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn a_human_alone_releases_a_review_held_car_through_the_three_verbs() {
            const BUILDER: &str = "b0b0b0b0-0000-4000-8000-000000000000";
            let source = crate::review_verdict::ReviewSourceRepo::new();
            let forge = |r: &str| source.forge(r);
            let (base, jobs) = serve().await;
            a_held_car_at_the_dock(&jobs, BUILDER, LOGIN, &source.head).await;
            let wire = crate::steps::Wire::at(
                base,
                Some(crate::identity::Caller {
                    id: HUMAN.into(),
                    source: crate::identity::Source::Env,
                }),
            )
            .unwrap();

            // 1. `boss job file --kind agent-run --title '…'`
            let run = a_review_run_filed_by(&wire).await;
            // 2. `BOSS_AGENT_RUN=<run> boss review feat/held --verdict release`
            crate::review_verdict::record_in(
                source.path(),
                &wire,
                "feat/held",
                "release",
                "",
                Some(&run),
                forge,
            )
            .await
            .expect("a human records a verdict on the run they opened");
            let record = wire.packet(&run).await.expect("the run");
            assert!(
                record["metadata"]["review"]
                    .get("member_verdicts")
                    .is_none()
            );
            // 3. `boss release feat/held --review <run>`
            crate::review_verdict::release(
                &wire,
                "feat/held",
                &run,
                &crate::review_verdict::Releaser::default(),
                forge,
            )
            .await
            .expect("a human releases on that verdict");

            // The dock: the conductor's own two readers board the car.
            let after = wire.packet(CAR).await.expect("the car");
            assert!(crate::train::parked_ready(&after), "unheld: {after}");
            let never = || -> crate::mutating_verb::Judgement {
                panic!("a car with a release is not judged")
            };
            let unasked = |_: &str, _: &str| -> Result<String, String> {
                panic!("a release at the head it reviewed proves nothing further")
            };
            assert_eq!(
                crate::mutating_verb::dock(&after, &source.head, never, unasked),
                crate::mutating_verb::Dock::Check {
                    review: run.clone(),
                    reviewed: source.head.clone(),
                    carry: None,
                }
            );
            let run_packet = wire.packet(&run).await.expect("the run");
            assert_eq!(
                crate::review_verdict::vouches(&run_packet, &after, &source.head),
                Ok(()),
                "the dock's check passes a run a human opened: {run_packet}"
            );
        }

        /// WHICH MODEL REVIEWED IT RIDES THE RELEASE (backlog ad82090a).
        /// A review run whose report observed a model other than the one
        /// it declared — every Claude review on 2026-10-09 — is released
        /// as before, and the release record on the car says every model
        /// it knows, so the dock, the yard and an audit read it off the
        /// record instead of off a stderr line at report time. Whether
        /// they match is the launcher's record's to say (backlog
        /// e6b05dd6), and this run has none.
        /// Recorded, not refused: refusing on it is a trust change that
        /// is David's to make (the item's finish ledger, D1).
        #[tokio::test(flavor = "multi_thread")]
        async fn a_release_records_the_reviewers_declared_and_observed_model() {
            const BUILDER: &str = "b0b0b0b0-0000-4000-8000-000000000000";
            let source = crate::review_verdict::ReviewSourceRepo::new();
            let forge = |r: &str| source.forge(r);
            let (base, jobs) = serve().await;
            a_held_car_at_the_dock(&jobs, BUILDER, LOGIN, &source.head).await;
            let wire = crate::steps::Wire::at(
                base,
                Some(crate::identity::Caller {
                    id: HUMAN.into(),
                    source: crate::identity::Source::Env,
                }),
            )
            .unwrap();
            let run = a_review_run_filed_by(&wire).await;
            wire.patch_job_metadata(
                &run,
                serde_json::json!({"model": "opus-5[1m]", "model_observed": {
                    "declared": "opus-5[1m]", "observed": "opus-5-5"}}),
            )
            .await
            .expect("the run's report, as --report writes it");
            crate::review_verdict::record_in(
                source.path(),
                &wire,
                "feat/held",
                "release",
                "",
                Some(&run),
                forge,
            )
            .await
            .expect("the verdict");
            crate::review_verdict::release(
                &wire,
                "feat/held",
                &run,
                &crate::review_verdict::Releaser::default(),
                forge,
            )
            .await
            .expect("a model that differs is recorded, not refused");

            let after = wire.packet(CAR).await.expect("the car");
            assert!(crate::train::parked_ready(&after), "unheld: {after}");
            let rec = crate::review_verdict::release_on(&after)
                .expect("a release")
                .record;
            // Only a launcher's record decides the match (backlog
            // e6b05dd6); this run has none, so the release says so and
            // keeps the run's own observation beside it.
            assert_eq!(rec["reviewer_model"]["declared"], "opus-5[1m]", "{rec}");
            assert_eq!(rec["reviewer_model"]["observed"], "opus-5-5", "{rec}");
            assert_eq!(
                rec["reviewer_model"]["matches"],
                serde_json::Value::Null,
                "{rec}"
            );
            let says = rec["reviewer_model"]["says"].as_str().unwrap_or_default();
            assert!(
                says.starts_with("declared opus-5[1m], launched unknown (")
                    && says.ends_with("; observed opus-5-5"),
                "{rec}"
            );
        }

        /// WHEN DAVID GATED THE HEAD HIMSELF (backlog b7b02024 car 3,
        /// design b08725c2 row A). Gated by hand with no run exported,
        /// the car names no builder run and the road above is untouched.
        /// Gated INSIDE a run of his own, the car's `agent_run` is that
        /// run, and a release from a shell still carrying it is refused
        /// like any builder's — but the refusal names the road, and the
        /// road is the three verbs above with step 3 run from a shell
        /// without that run: no dead end on the operator's path. Since
        /// backlog 8e97a4ec the REVIEW is another actor's: the car he
        /// built (`built_by`) is not his to review from any run, so an
        /// agent reviews it and he releases it on that review.
        #[tokio::test(flavor = "multi_thread")]
        async fn a_human_who_gated_the_car_in_his_own_run_releases_it_from_outside_that_run() {
            const HIS_GATING_RUN: &str = "da71d000-0000-4000-8000-000000000000";
            let source = crate::review_verdict::ReviewSourceRepo::new();
            let forge = |r: &str| source.forge(r);
            let (base, jobs) = serve().await;
            a_held_car_at_the_dock(&jobs, HIS_GATING_RUN, HUMAN, &source.head).await;
            let wire = crate::steps::Wire::at(
                base.clone(),
                Some(crate::identity::Caller {
                    id: HUMAN.into(),
                    source: crate::identity::Source::Env,
                }),
            )
            .unwrap();
            let his = a_review_run_filed_by(&wire).await;
            let why = crate::review_verdict::record_in(
                source.path(),
                &wire,
                "feat/held",
                "release",
                "",
                Some(&his),
                forge,
            )
            .await
            .expect_err("the builder's own review, from a run other than the gating one");
            assert!(format!("{why:#}").contains("8e97a4ec"), "{why:#}");
            // The agent's wire: `wire` here is his, and shadows the helper.
            let agent = crate::steps::Wire::at(
                base,
                Some(crate::identity::Caller {
                    id: LOGIN.into(),
                    source: crate::identity::Source::Env,
                }),
            )
            .unwrap();
            let run = a_review_run_filed_by(&agent).await;
            crate::review_verdict::record_in(
                source.path(),
                &agent,
                "feat/held",
                "release",
                "",
                Some(&run),
                forge,
            )
            .await
            .expect("another actor reviews the car he built");

            // Step 3 from the shell that still exports his gating run.
            let refused = crate::review_verdict::release(
                &wire,
                "feat/held",
                &run,
                &crate::review_verdict::Releaser {
                    run: Some(HIS_GATING_RUN.into()),
                    ..Default::default()
                },
                forge,
            )
            .await
            .expect_err("the gating run does not release its car")
            .to_string();
            for want in [
                HIS_GATING_RUN,
                "c0ffee00",
                "env -u BOSS_AGENT_RUN boss release feat/held",
            ] {
                assert!(refused.contains(want), "{want} in {refused}");
            }
            let held = wire.packet(CAR).await.expect("the car");
            assert!(!crate::train::parked_ready(&held), "still held: {held}");

            // The road the refusal named: the same release, outside it.
            crate::review_verdict::release(
                &wire,
                "feat/held",
                &run,
                &crate::review_verdict::Releaser::default(),
                forge,
            )
            .await
            .expect("released from a shell that is not the gating run");
            let after = wire.packet(CAR).await.expect("the car");
            assert!(crate::train::parked_ready(&after), "unheld: {after}");
        }

        /// A BUILDER'S SECOND RUN REVIEWS NOTHING, AT EITHER DOOR (backlog
        /// 8e97a4ec, review 5775e4cd). The car is signed by the agent's
        /// login; the agent files a review run of its own by hand (no
        /// dispatch, so the review claim door never saw it) naming its
        /// registered id, the spelling the registry ties to that login.
        /// `boss review` refuses before it records anything, and a verdict
        /// merged onto the run by hand is refused at the release door, so
        /// the car stays held.
        #[tokio::test(flavor = "multi_thread")]
        async fn a_builders_own_review_run_is_refused_at_boss_review_and_at_the_release_door() {
            const BUILDER: &str = "b0b0b0b0-0000-4000-8000-000000000000";
            let source = crate::review_verdict::ReviewSourceRepo::new();
            let forge = |r: &str| source.forge(r);
            let (base, jobs) = serve().await;
            a_held_car_at_the_dock(&jobs, BUILDER, LOGIN, &source.head).await;
            let agent = wire(base.clone());
            let run = a_run_filed_with(&agent, Some(json!({"agent": AGENT}))).await;

            let why = crate::review_verdict::record_in(
                source.path(),
                &agent,
                "feat/held",
                "release",
                "",
                Some(&run),
                forge,
            )
            .await
            .expect_err("the builder's own review is refused before it is recorded");
            let why = format!("{why:#}");
            for want in ["boss review: REFUSED", "8e97a4ec", AGENT, LOGIN] {
                assert!(why.contains(want), "{want} in {why}");
            }
            let unrecorded = agent.packet(&run).await.expect("the run");
            assert!(
                unrecorded.pointer("/metadata/review").is_none(),
                "nothing recorded: {unrecorded}"
            );

            // The verdict merged by hand, as `boss review` would write it.
            agent
                .patch_job_metadata(
                    &run,
                    json!({"review": {"car": CAR, "branch": "feat/held",
                                      "reviewed_sha": source.head, "verdict": "release",
                                      "findings": "", "at": "2026-11-21T00:00:00Z"}}),
                )
                .await
                .expect("a hand-merged verdict");
            let david = crate::steps::Wire::at(
                base,
                Some(crate::identity::Caller {
                    id: HUMAN.into(),
                    source: crate::identity::Source::Env,
                }),
            )
            .unwrap();
            let why = crate::review_verdict::release(
                &david,
                "feat/held",
                &run,
                &crate::review_verdict::Releaser::default(),
                forge,
            )
            .await
            .expect_err("the release door refuses the builder's review");
            assert!(format!("{why:#}").contains("8e97a4ec"), "{why:#}");
            let held = david.packet(CAR).await.expect("the car");
            assert!(!crate::train::parked_ready(&held), "still held: {held}");
        }

        /// THE EARLIER EDITOR RECORDS THE VERDICT, THE LATEST DOES NOT
        /// (backlog 72756166, decision 197882a9). Car 465dff41's shape,
        /// measured 2026-12-09: signed by claude@ (`built_by`), its last
        /// green a repair run of agent-claude-b. The claim door admitted
        /// claude@ to its review and `boss review` then refused claude@ as
        /// `built_by`. Now `boss review` and the release door read the
        /// latest editor the claim door reads: claude@'s verdict records
        /// and releases the car; agent-claude-b's is refused naming the
        /// rule, at `boss review` and, merged by hand, at the release door.
        #[tokio::test(flavor = "multi_thread")]
        async fn a_repaired_cars_earlier_editor_reviews_it_and_its_latest_editor_does_not() {
            const REPAIR: &str = "4e9a1000-0000-4000-8000-000000000000";
            const LATEST: &str = "agent-claude-b";
            const ITS_REVIEW: &str = "4e9a2000-0000-4000-8000-000000000000";
            let source = crate::review_verdict::ReviewSourceRepo::new();
            let forge = |r: &str| source.forge(r);
            let (base, jobs) = serve().await;
            a_held_car_at_the_dock(&jobs, REPAIR, LOGIN, &source.head).await;
            a_run_in_the_record(&jobs, REPAIR, LATEST).await;
            a_run_in_the_record(&jobs, ITS_REVIEW, LATEST).await;
            let agent = wire(base.clone());

            let why = crate::review_verdict::record_in(
                source.path(),
                &agent,
                "feat/held",
                "release",
                "",
                Some(ITS_REVIEW),
                forge,
            )
            .await
            .expect_err("the latest editor's review is refused before it is recorded");
            let why = format!("{why:#}");
            for want in ["boss review: REFUSED", "197882a9", LATEST] {
                assert!(why.contains(want), "{want} in {why}");
            }
            agent
                .patch_job_metadata(
                    ITS_REVIEW,
                    json!({"review": {"car": CAR, "branch": "feat/held",
                                      "reviewed_sha": source.head, "verdict": "release",
                                      "findings": "", "at": "2026-12-09T20:00:00Z"}}),
                )
                .await
                .expect("a hand-merged verdict");
            let david = crate::steps::Wire::at(
                base,
                Some(crate::identity::Caller {
                    id: HUMAN.into(),
                    source: crate::identity::Source::Env,
                }),
            )
            .unwrap();
            let why = crate::review_verdict::release(
                &david,
                "feat/held",
                ITS_REVIEW,
                &crate::review_verdict::Releaser::default(),
                forge,
            )
            .await
            .expect_err("the release door refuses the latest editor's review");
            assert!(format!("{why:#}").contains("197882a9"), "{why:#}");

            // The earlier editor, claude@, reviews and releases it.
            let run = a_run_filed_with(&agent, Some(json!({"agent": AGENT}))).await;
            crate::review_verdict::record_in(
                source.path(),
                &agent,
                "feat/held",
                "release",
                "",
                Some(&run),
                forge,
            )
            .await
            .expect("an earlier editor records the verdict");
            crate::review_verdict::release(
                &david,
                "feat/held",
                &run,
                &crate::review_verdict::Releaser::default(),
                forge,
            )
            .await
            .expect("an earlier editor's review releases the car");
            let after = david.packet(CAR).await.expect("the car");
            assert!(crate::train::parked_ready(&after), "unheld: {after}");
        }

        /// An agent-run standing in the record as `agent`'s, as a dispatch
        /// or a repair leaves it.
        async fn a_run_in_the_record(jobs: &InMemoryJobs, id: &str, agent: &str) {
            let mut run = boss_core::job::Job::new(
                "agent-run",
                boss_core::job::Subject::new("custom", "bosspipeline"),
                "a run",
                HUMAN,
                boss_core::job::Priority::Standard,
                chrono::NaiveDate::from_ymd_opt(2026, 12, 9).expect("a date"),
            );
            run.id = serde_json::from_value(json!(id)).expect("a run id");
            run.status = boss_core::job::JobStatus::Open;
            run.metadata = json!({"agent": agent});
            let stamp = boss_core::publisher::EventStamp::new(
                "jobs",
                boss_core::actor::ActorId::Automation("test".into()),
            );
            let _admitted = jobs
                .create_job_with_steps_at(
                    &run,
                    &[],
                    stamp.timestamp,
                    &[stamp.event(
                        boss_jobs::events::JOB_CREATED,
                        serde_json::to_value(&run).expect("a run birth"),
                    )],
                    &[],
                )
                .await
                .expect("the run stands in the record");
        }

        const HUMAN: &str = "emp-david";
        const CAR: &str = "c0ffee00-0000-4000-8000-00000000ca25";
        /// `boss job file --kind agent-run`, as the wire's signer: the
        /// review run of the human road, its full id read off the report.
        async fn a_review_run_filed_by(wire: &crate::steps::Wire) -> String {
            a_run_filed_with(wire, None).await
        }

        /// The same filing, carrying `metadata`.
        async fn a_run_filed_with(
            wire: &crate::steps::Wire,
            metadata: Option<serde_json::Value>,
        ) -> String {
            let report = file_on(
                wire,
                Filing {
                    kind: "agent-run",
                    title: "Review of feat/held by emp-david",
                    priority: None,
                    subject_id: None,
                    channel: None,
                    metadata,
                },
                Origin {
                    source: None,
                    area: None,
                    defect_class: None,
                    not_duplicate: Default::default(),
                },
            )
            .await
            .expect("admission takes an agent-run a human files");
            report
                .split_whitespace()
                .skip_while(|w| *w != "filed")
                .nth(1)
                .expect("the report names the run")
                .to_string()
        }

        /// The car at the dock: gated green by the run `builder`, signed
        /// by `built_by` as `boss car open` records it, its review held
        /// for a finding at HEAD.
        async fn a_held_car_at_the_dock(
            jobs: &InMemoryJobs,
            builder: &str,
            built_by: &str,
            head: &str,
        ) {
            a_held_car_at_the_dock_with_answers(jobs, builder, built_by, head, None).await;
        }

        async fn a_held_car_at_the_dock_with_answers(
            jobs: &InMemoryJobs,
            builder: &str,
            built_by: &str,
            head: &str,
            answers: Option<(&str, &str)>,
        ) {
            let mut car = boss_core::job::Job::new(
                "ship-a-change",
                boss_core::job::Subject::new("custom", "bosspipeline"),
                "a held car",
                HUMAN,
                boss_core::job::Priority::Standard,
                chrono::NaiveDate::from_ymd_opt(2026, 9, 29).expect("a date"),
            );
            car.id = serde_json::from_value(json!(CAR)).expect("a car id");
            car.status = boss_core::job::JobStatus::Open;
            car.metadata = json!({"branch": "feat/held", "agent_run": builder,
                                  boss_jobs::car::BUILT_BY: built_by});
            if let Some((primary, additional)) = answers {
                car.metadata[boss_jobs::car::BACKLOG_ITEM] = json!(primary);
                car.metadata[boss_jobs::car::ALSO_ANSWERS] = json!([additional]);
            }
            let step = |slug: &str, status: &str, md: serde_json::Value| {
                serde_json::from_value::<boss_core::job::Step>(json!({
                    "id": uuid::Uuid::new_v4().to_string(), "job_id": CAR,
                    "title": if slug == "review" { boss_jobs::car::REVIEW } else { slug },
                    "spec_slug": slug, "status": status, "metadata": md,
                }))
                .expect("a step")
            };
            let steps = [
                step("gate", "completed", json!({})),
                step(
                    "review",
                    "ready",
                    json!({"hold": "touches an ops verb", boss_jobs::car::HOLD_SHA: head}),
                ),
            ];
            let stamp = boss_core::publisher::EventStamp::new(
                "jobs",
                boss_core::actor::ActorId::Automation("test".into()),
            );
            let step_events: Vec<_> = steps
                .iter()
                .map(|s| {
                    stamp.event(
                        boss_jobs::events::STEP_CREATED,
                        boss_jobs::events::step_state_payload(s),
                    )
                })
                .collect();
            let _admitted = jobs
                .create_job_with_steps_at(
                    &car,
                    &steps,
                    stamp.timestamp,
                    &[stamp.event(
                        boss_jobs::events::JOB_CREATED,
                        serde_json::to_value(&car).expect("a car birth"),
                    )],
                    &step_events,
                )
                .await
                .expect("the car stands at the dock");
        }

        /// The road the human-alone test walks is the road `boss release --help`
        /// tells the operator to walk — the three verbs, in order, and the
        /// test that pins them. A help line that drifts from the chain is
        /// a dead end found at exactly the wrong moment.
        #[test]
        fn release_help_names_the_three_verbs_the_human_road_walks() {
            let help = include_str!("steps.rs");
            let at = |needle: &str| {
                help.find(needle)
                    .unwrap_or_else(|| panic!("boss release --help names {needle:?}"))
            };
            let file = at("1. boss job file --kind agent-run --title 'Review of <car> by <you>'");
            let review = at("2. BOSS_AGENT_RUN=<that id> boss review <car> --verdict release");
            let release = at("3. boss release <car> --review <that id>");
            assert!(file < review && review < release, "in order");
            assert!(
                help[release..].contains("`died`"),
                "the side effect is named"
            );
            at("a_human_alone_releases_a_review_held_car_through_the_three_verbs");
        }

        /// ONE ITEM PER DEFECT CLASS (backlog f4b0ad41, rule 2), through
        /// the real router: a review follow-up naming the class of an
        /// OPEN item lands on that item's log and files nothing; once
        /// that item closes, the next follow-up of the class files anew;
        /// and a follow-up lane naming no class is refused before the
        /// POST.
        #[tokio::test(flavor = "multi_thread")]
        async fn a_follow_up_of_an_open_defect_class_joins_its_item_instead_of_filing() {
            const CLASS: &str = "probe-reads-unconverged-as-failed";
            let (base, jobs) = serve().await;
            let class_origin = |source: Option<String>| Origin {
                source,
                area: Some("prove".into()),
                defect_class: Some(CLASS.into()),
                not_duplicate: Default::default(),
            };
            let report = file_on(&wire(base.clone()), filing(None), class_origin(None))
                .await
                .expect("the first of its class files");
            assert!(report.contains("boss job: filed"), "{report}");
            let first = stored(&jobs).await;
            assert_eq!(first.len(), 1);
            let item = first[0].id.to_string();
            assert_eq!(first[0].metadata["defect_class"], CLASS);

            let follow_up = Filing {
                kind: "backlog-item",
                title: "A probe run before the merge records FAILED, again",
                priority: Some("critical"),
                subject_id: None,
                channel: Some("review-finding"),
                metadata: Some(json!({"description": "seen on car 24e68a38"})),
            };
            let report = file_on(
                &wire(base.clone()),
                follow_up,
                class_origin(Some(format!("packet:{item}"))),
            )
            .await
            .expect("the follow-up is appended");
            assert!(
                report.contains("NOT filed") && report.contains(&item),
                "{report}"
            );
            assert!(report.contains("asked critical"), "{report}");
            let rows = stored(&jobs).await;
            assert_eq!(rows.len(), 1, "no second item: {report}");
            let md = &rows[0].metadata;
            assert_eq!(md["follow_ups"], 1, "{md}");
            let entry = &md["follow_up_log"][0];
            assert_eq!(
                entry["title"],
                "A probe run before the merge records FAILED, again"
            );
            assert_eq!(entry["metadata"]["description"], "seen on car 24e68a38");
            assert_eq!(entry["metadata"]["input_channel"], "review-finding");
            assert_eq!(entry["metadata"]["source"]["id"], item.as_str());

            // A closed item is history: the next follow-up files anew.
            let mut closed = rows[0].clone();
            closed.status = boss_core::job::JobStatus::Closed;
            jobs.update_job(&closed).await.unwrap();
            let report = file_on(&wire(base.clone()), filing(None), class_origin(None))
                .await
                .expect("files once the class's item is closed");
            assert!(report.contains("boss job: filed"), "{report}");
            assert_eq!(stored(&jobs).await.len(), 2);

            // A follow-up lane naming no class is refused before the POST.
            let err = file_on(
                &wire(base),
                Filing {
                    channel: Some("review-finding"),
                    ..filing(None)
                },
                Origin {
                    source: Some(format!("packet:{item}")),
                    area: None,
                    defect_class: None,
                    not_duplicate: Default::default(),
                },
            )
            .await
            .expect_err("a follow-up names its class");
            assert!(format!("{err:#}").contains("--defect-class"), "{err:#}");
            assert_eq!(stored(&jobs).await.len(), 2, "nothing landed");
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn agent_filing_requires_class_and_area_in_four_defect_lanes() {
            let (base, jobs) = serve().await;
            let agent = wire(base.clone());
            let source = file_on(&agent, filing(None), no_origin()).await.unwrap();
            let source = source.split_whitespace().nth(3).unwrap().to_string();
            let canonical_agent = crate::steps::Wire::at(
                base.clone(),
                Some(crate::identity::Caller {
                    id: AGENT.into(),
                    source: crate::identity::Source::Env,
                }),
            )
            .unwrap();
            for (index, lane) in [
                "review-finding",
                "discovery-while-working",
                "pipeline-failure",
                "telemetry/monitoring",
            ]
            .into_iter()
            .enumerate()
            {
                let caller = if index % 2 == 0 {
                    &agent
                } else {
                    &canonical_agent
                };
                // One title per lane: the four land in one area, and a
                // title said again there is a near-duplicate (eaa23544).
                let title = format!("A backlog item filed through the verb in lane {index}");
                let item = |area: Option<serde_json::Value>| Filing {
                    title: &title,
                    channel: area.is_none().then_some(lane),
                    metadata: area.map(|area| json!({"area": area, "input_channel": lane})),
                    ..filing(None)
                };
                let class = format!("missing-fixture-evidence-{index}");
                let origin = |class: Option<String>| Origin {
                    source: Some(format!("packet:{source}")),
                    area: None,
                    defect_class: class,
                    not_duplicate: Default::default(),
                };
                let refusal = file_on(caller, item(None), origin(None)).await.unwrap_err();
                assert!(
                    format!("{refusal:#}").contains("--defect-class"),
                    "{refusal:#}"
                );
                for area in [
                    None,
                    Some(json!("")),
                    Some(json!(false)),
                    Some(json!("Long title")),
                ] {
                    let refusal = file_on(caller, item(area), origin(Some(class.clone())))
                        .await
                        .unwrap_err();
                    assert!(format!("{refusal:#}").contains("--area"), "{refusal:#}");
                }
                file_on(
                    caller,
                    item(Some(json!("infra/gate"))),
                    origin(Some(class.clone())),
                )
                .await
                .unwrap();
                let rows = stored(&jobs).await;
                assert_eq!(rows.len(), index + 2);
                assert!(rows.iter().any(|row| row.metadata["area"] == "infra/gate"
                    && row.metadata["defect_class"] == class
                    && row.metadata["opened_by"] == AGENT));
            }
        }

        /// A NEAR-DUPLICATE IS REFUSED, NAMING THE OPEN ITEM (backlog
        /// eaa23544): a filing in an inflow lane whose title reads like an
        /// open item of its area — under a class no open item names — is
        /// refused with nothing written, until `--not-duplicate-of <id>
        /// --why` answers it, and then the answer is recorded.
        #[tokio::test(flavor = "multi_thread")]
        async fn a_near_duplicate_in_its_area_is_refused_naming_the_open_item() {
            let (base, jobs) = serve().await;
            let agent = wire(base);
            let said = |title: &'static str, lane: &'static str| Filing {
                title,
                channel: Some(lane),
                ..filing(None)
            };
            let origin = |area: &str, class: &str, waiver: crate::near_duplicate::Waiver| Origin {
                source: None,
                area: Some(area.into()),
                defect_class: Some(class.into()),
                not_duplicate: waiver,
            };
            const SAID: &str = "The probe reads an unconverged car as failed";
            const AGAIN: &str = "Probe reads unconverged car as failed again";
            const LANE: &str = "telemetry/monitoring";
            let first = file_on(
                &agent,
                said(SAID, LANE),
                origin(
                    "prove",
                    "probe-reads-unconverged-as-failed",
                    Default::default(),
                ),
            )
            .await
            .expect("the first files");
            let held = first.split_whitespace().nth(3).unwrap().to_string();

            // Said again under another class: refused, naming the item.
            let refusal = file_on(
                &agent,
                said(AGAIN, LANE),
                origin("prove", "probe-judges-unconverged-red", Default::default()),
            )
            .await
            .expect_err("a near-duplicate is refused");
            let refusal = format!("{refusal:#}");
            assert!(
                refusal.contains(&held)
                    && refusal.contains("NOT filed")
                    && refusal.contains("--defect-class probe-reads-unconverged-as-failed")
                    && refusal.contains("--not-duplicate-of"),
                "{refusal}"
            );
            assert_eq!(stored(&jobs).await.len(), 1, "nothing landed");

            // Answered: it files, and the answer is on the record.
            let waiver = crate::near_duplicate::Waiver {
                ids: vec![held[..8].to_string()],
                why: Some("a different probe on another host".into()),
            };
            let report = file_on(
                &agent,
                said(AGAIN, LANE),
                origin("prove", "probe-judges-unconverged-red", waiver),
            )
            .await
            .expect("an answered near-duplicate files");
            let filed = report.split_whitespace().nth(3).unwrap().to_string();
            let rows = stored(&jobs).await;
            let row = rows.iter().find(|r| r.id.to_string() == filed).unwrap();
            assert_eq!(
                row.metadata["not_duplicate_of"],
                json!({"items": [held], "why": "a different probe on another host"})
            );

            // Another area, or a lane the check does not read, files.
            file_on(
                &agent,
                said(SAID, LANE),
                origin(
                    "jobs",
                    "probe-reads-unconverged-as-failed-jobs",
                    Default::default(),
                ),
            )
            .await
            .expect("another area is not this area's duplicate");
            file_on(
                &agent,
                said(SAID, "roadmap"),
                origin(
                    "prove",
                    "probe-reads-unconverged-roadmap",
                    Default::default(),
                ),
            )
            .await
            .expect("a roadmap filing is not checked");
            assert_eq!(stored(&jobs).await.len(), 4);
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn human_and_automation_filing_keep_the_existing_telemetry_contract() {
            let (base, jobs) = serve().await;
            for actor in [HUMAN, crate::identity::CONDUCTOR] {
                let caller = crate::steps::Wire::at(
                    base.clone(),
                    Some(crate::identity::Caller {
                        id: actor.into(),
                        source: crate::identity::Source::Env,
                    }),
                )
                .unwrap();
                file_on(
                    &caller,
                    Filing {
                        channel: Some("telemetry/monitoring"),
                        ..filing(None)
                    },
                    Origin {
                        source: None,
                        area: None,
                        defect_class: None,
                        not_duplicate: Default::default(),
                    },
                )
                .await
                .unwrap();
            }
            assert_eq!(stored(&jobs).await.len(), 2);
        }

        /// THE ITEM CLOSED AFTER IT WAS CHOSEN (review f9707c00 of car
        /// ee9d6bca, P2): selection read it OPEN, then it closed before
        /// the append. The follow-up must not be buried on the closed
        /// item and reported as joined.
        #[tokio::test(flavor = "multi_thread")]
        async fn a_follow_up_is_not_buried_on_an_item_that_closed_after_it_was_chosen() {
            const CLASS: &str = "review-closed-class";
            let (base, jobs) = serve().await;
            let origin = || Origin {
                source: None,
                area: Some("prove".into()),
                defect_class: Some(CLASS.into()),
                not_duplicate: Default::default(),
            };
            file_on(&wire(base.clone()), filing(None), origin())
                .await
                .expect("the first of its class files");
            let w = wire(base.clone());
            let get = |path: String| {
                let w = &w;
                async move { w.call(reqwest::Method::GET, &path, None).await }
            };
            let chosen = crate::defect_class::open_item(get, CLASS)
                .await
                .unwrap()
                .expect("selection reads the item open");
            // It closes between the selection and the append.
            let mut closed = stored(&jobs).await[0].clone();
            closed.status = boss_core::job::JobStatus::Closed;
            jobs.update_job(&closed).await.unwrap();
            let entry =
                || crate::defect_class::entry("again", None, None, &json!({"description": "d"}));
            let answer = crate::defect_class::append(&w, &chosen, CLASS, entry())
                .await
                .unwrap();
            assert!(
                matches!(&answer, crate::defect_class::Appended::Gone(why) if why.contains("closed")),
                "joined a closed item: {answer:?}"
            );
            let md = &stored(&jobs).await[0].metadata;
            assert!(md.get("follow_ups").is_none(), "written anyway: {md}");
            // The filing chooses again, finds no open item of the class,
            // and files a new one — the follow-up stays actionable.
            let report = file_on(&wire(base), filing(None), origin())
                .await
                .expect("files anew");
            assert!(report.contains("boss job: filed"), "{report}");
            assert_eq!(stored(&jobs).await.len(), 2);
        }

        /// The same gap one step later: the item was read OPEN afresh and
        /// closed — or was reclassed, or took another follow-up — before
        /// the write. The write is bound to what it was judged on, so the
        /// door refuses it with nothing written; a second read before the
        /// write would only narrow this window (review f9707c00).
        #[tokio::test(flavor = "multi_thread")]
        async fn the_append_lands_only_on_the_item_as_it_was_judged() {
            const CLASS: &str = "review-closed-class";
            let (base, jobs) = serve().await;
            let origin = || Origin {
                source: None,
                area: Some("prove".into()),
                defect_class: Some(CLASS.into()),
                not_duplicate: Default::default(),
            };
            let w = wire(base.clone());
            let entry =
                |t: &str| crate::defect_class::entry(t, None, None, &json!({"description": "d"}));
            let gone = |a: &crate::defect_class::Appended| {
                matches!(a, crate::defect_class::Appended::Gone(_))
            };
            file_on(&w, filing(None), origin()).await.expect("files");
            let id = stored(&jobs).await[0].id.to_string();
            let read = w.packet(&id).await.unwrap();

            // Another follow-up lands between the read and the write: the
            // stale count is refused, so neither is lost.
            let first = crate::defect_class::write(&w, &id, CLASS, &read, entry("one"))
                .await
                .unwrap();
            assert!(!gone(&first), "{first:?}");
            let stale = crate::defect_class::write(&w, &id, CLASS, &read, entry("two"))
                .await
                .unwrap();
            assert!(gone(&stale), "a stale count landed: {stale:?}");
            assert_eq!(stored(&jobs).await[0].metadata["follow_ups"], 1);

            // Reclassed after the read.
            let read = w.packet(&id).await.unwrap();
            let mut moved = stored(&jobs).await[0].clone();
            moved.metadata["defect_class"] = json!("another-class");
            jobs.update_job(&moved).await.unwrap();
            let answer = crate::defect_class::write(&w, &id, CLASS, &read, entry("three"))
                .await
                .unwrap();
            assert!(gone(&answer), "joined a reclassed item: {answer:?}");

            // Closed after the read.
            moved.metadata["defect_class"] = json!(CLASS);
            jobs.update_job(&moved).await.unwrap();
            let read = w.packet(&id).await.unwrap();
            let mut closed = stored(&jobs).await[0].clone();
            closed.status = boss_core::job::JobStatus::Closed;
            jobs.update_job(&closed).await.unwrap();
            let answer = crate::defect_class::write(&w, &id, CLASS, &read, entry("four"))
                .await
                .unwrap();
            assert!(gone(&answer), "joined a closed item: {answer:?}");
            let md = &stored(&jobs).await[0].metadata;
            assert_eq!(md["follow_ups"], 1, "written anyway: {md}");
            assert_eq!(md["follow_up_log"].as_array().unwrap().len(), 1, "{md}");
        }

        /// The CLI no longer judges the filer; admission does, once. A
        /// metadata file naming someone else still never lands.
        #[tokio::test(flavor = "multi_thread")]
        async fn a_metadata_file_naming_another_filer_is_refused_by_admission() {
            let (base, jobs) = serve().await;
            let err = file_on(
                &wire(base),
                filing(Some(json!({"opened_by": "emp-david"}))),
                no_origin(),
            )
            .await
            .expect_err("another filer");
            let said = format!("{err:#}");
            assert!(
                said.contains("422") && said.contains("emp-david") && said.contains(AGENT),
                "{said}"
            );
            assert!(stored(&jobs).await.is_empty(), "nothing landed");
        }

        // --------------------------------------------------------------
        // `boss job patch` keeps a large value WHOLE as verified
        // evidence (backlog 4f8783fb, design 6ab85352 car 2). Through
        // the real jobs router and its packet budget, and the real
        // files router.
        // --------------------------------------------------------------

        async fn filed(base: &str, jobs: &InMemoryJobs) -> String {
            file_on(&wire(base.to_string()), filing(None), no_origin())
                .await
                .expect("admitted");
            stored(jobs).await[0].id.to_string()
        }

        fn signed() -> crate::identity::Signature {
            crate::identity::Signature::As(LOGIN.into())
        }

        /// An original over the packet budget (737,280 bytes) on its own.
        fn over_budget() -> serde_json::Value {
            json!("é — the full original receipt\r\n".repeat(26_000))
        }

        /// The CAUSE first: inline, the budget refuses this patch, short
        /// note and all — the specimen's shape on 6cd6c935. Through the
        /// verb, the original is held whole and the note lands with it.
        #[tokio::test(flavor = "multi_thread")]
        async fn a_patch_the_budget_refuses_inline_lands_with_its_original_by_reference() {
            let (base, jobs) = serve().await;
            let id = filed(&base, &jobs).await;
            let content = crate::attach::tests::store().await;
            let http = crate::sor_client::machine_client().unwrap();
            let original = over_budget();
            assert!(serde_json::to_vec(&original).unwrap().len() > 737_280);
            let sent = json!({"note": "a short evidence note", "receipt": original});

            let inline = crate::sor_client::api_at_signed(
                &http,
                &base,
                reqwest::Method::PATCH,
                &format!("/api/jobs/{id}/metadata"),
                Some(sent.clone()),
                signed(),
            )
            .await
            .expect_err("inline, the packet budget refuses it");
            assert!(format!("{inline:#}").contains("413"), "{inline:#}");

            let report = super::super::patch_at(&http, &base, &content, signed(), &id, &sent)
                .await
                .expect("patched by reference");
            assert!(report.contains("held whole as file"), "{report}");
            assert!(report.contains("patched — confirmed"), "{report}");

            let row = &stored(&jobs).await[0];
            assert_eq!(row.metadata["note"], json!("a short evidence note"));
            let held = &row.metadata["receipt"];
            let reference = boss_core::evidence::EvidenceRef::from_value(held)
                .expect("a reference")
                .unwrap();
            let store = crate::evidence_store::FileStore::new(&http, &content, signed(), &id);
            // The original, byte for byte, from the store.
            assert_eq!(
                boss_core::evidence::resolve(&store, held).await.unwrap(),
                sent["receipt"]
            );
            assert!(report.contains(&reference.file_id.to_string()), "{report}");
        }

        /// The files a packet's references name, as the store lists them.
        async fn files_of(content: &str, id: &str) -> Vec<serde_json::Value> {
            crate::sor_client::machine_client()
                .unwrap()
                .get(format!(
                    "{content}/api/files?target_kind=job&target_id={id}"
                ))
                .header("x-boss-user", crate::identity::header(LOGIN))
                .send()
                .await
                .unwrap()
                .json::<Vec<serde_json::Value>>()
                .await
                .unwrap()
        }

        /// Car 3 built the pin and left this writer owing the call
        /// (backlog 4f8783fb): the bytes the patched reference names are
        /// pinned to this packet under this key once the patch has
        /// committed, so the store refuses their detach.
        #[tokio::test(flavor = "multi_thread")]
        async fn a_patched_reference_pins_its_original_to_the_packet_and_key() {
            let (base, jobs) = serve().await;
            let id = filed(&base, &jobs).await;
            let content = crate::attach::tests::store().await;
            let http = crate::sor_client::machine_client().unwrap();
            let sent = json!({"receipt": copied_receipt()});

            let report = super::super::patch_at(&http, &base, &content, signed(), &id, &sent)
                .await
                .expect("patched and pinned");
            let reference = boss_core::evidence::EvidenceRef::from_value(
                &metadata_of(&jobs, &id).await["receipt"],
            )
            .expect("a reference")
            .unwrap();
            let file = reference.file_id.to_string();
            assert!(
                report.contains(&format!("pinned as evidence of packet {id}")),
                "{report}"
            );
            let row = files_of(&content, &id)
                .await
                .into_iter()
                .find(|r| r["id"] == json!(file))
                .expect("the original, attached");
            assert_eq!(row["pin"]["packet"], json!(id), "{row}");
            assert_eq!(row["pin"]["key"], json!("receipt"), "{row}");
            let detach = http
                .delete(format!("{content}/api/files/{file}"))
                .header("x-boss-user", crate::identity::header(LOGIN))
                .send()
                .await
                .unwrap();
            assert_eq!(detach.status(), reqwest::StatusCode::CONFLICT);

            // A re-run of the same patch reuses the original and its pin.
            let again = super::super::patch_at(&http, &base, &content, signed(), &id, &sent)
                .await
                .expect("the same patch again");
            assert!(again.contains(&file), "{again}");
            assert_eq!(files_of(&content, &id).await.len(), 1, "no twin");
        }

        /// Review 2748d351 B2: a PATCH commits references under two keys,
        /// and a concurrent writer replaces one of them before the
        /// read-back. The reference the packet still holds is pinned; the
        /// one it no longer carries is not, and the refusal names both.
        #[tokio::test(flavor = "multi_thread")]
        async fn a_concurrent_writer_leaves_the_confirmed_reference_pinned_and_says_so() {
            let id = "0b8e5a52-4a39-4d6e-9c55-7a1a2f6f0c21";
            let held = Arc::new(std::sync::Mutex::new(json!({})));
            let (on_patch, on_get) = (held.clone(), held.clone());
            let router = axum::Router::new()
                .route(
                    &format!("/api/jobs/{id}/metadata"),
                    axum::routing::patch(move |axum::Json(body): axum::Json<serde_json::Value>| {
                        let held = on_patch.clone();
                        async move {
                            let mut held = held.lock().unwrap();
                            for (k, v) in body.as_object().unwrap() {
                                held[k] = v.clone();
                            }
                            // The concurrent writer, landing between this
                            // patch's commit and its read-back.
                            held["second"] = json!("a concurrent writer's value");
                            axum::http::StatusCode::NO_CONTENT
                        }
                    }),
                )
                .route(
                    &format!("/api/jobs/{id}"),
                    axum::routing::get(move || {
                        let held = on_get.clone();
                        async move {
                            let metadata = held.lock().unwrap().clone();
                            axum::Json(json!({"id": id, "metadata": metadata}))
                        }
                    }),
                );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            let content = crate::attach::tests::store().await;
            let http = crate::sor_client::machine_client().unwrap();
            let sent = json!({
                "first": json!("the first original, held by reference\r\n".repeat(2_500)),
                "second": json!("the second original, replaced before the read-back\r\n".repeat(2_500)),
            });

            let err = super::super::patch_at(&http, &base, &content, signed(), id, &sent)
                .await
                .expect_err("the packet does not hold all that was sent");
            let said = format!("{err:#}");
            let first =
                boss_core::evidence::EvidenceRef::from_value(&held.lock().unwrap()["first"])
                    .expect("the confirmed reference")
                    .unwrap()
                    .file_id
                    .to_string();
            let rows = files_of(&content, id).await;
            assert_eq!(rows.len(), 2, "both originals were stored: {rows:?}");
            for row in &rows {
                if row["id"] == json!(first) {
                    assert_eq!(row["pin"]["packet"], json!(id), "{row}");
                    assert_eq!(row["pin"]["key"], json!("first"), "{row}");
                } else {
                    assert!(
                        row["pin"].is_null(),
                        "a reference the packet no longer carries is never pinned: {row}"
                    );
                }
            }
            let second = rows.iter().find(|r| r["id"] != json!(first)).unwrap()["id"]
                .as_str()
                .unwrap()
                .to_string();
            for want in [
                "silent no-op".to_string(),
                format!("first: file {first} pinned as evidence of packet {id}"),
                format!("file {second} under key \"second\" is NOT pinned"),
                "no longer carries".to_string(),
            ] {
                assert!(said.contains(&want), "{want:?} missing from: {said}");
            }
        }

        /// The pin runs AFTER the patch committed, so a refused pin cannot
        /// say nothing landed: it names the packet patched, each file left
        /// unpinned under its key, and the re-run that pins it.
        #[tokio::test(flavor = "multi_thread")]
        async fn a_refused_pin_names_the_patch_that_landed_and_the_file_left_unpinned() {
            let (base, jobs) = serve().await;
            let id = filed(&base, &jobs).await;
            let content = crate::attach::tests::store_refusing_pins().await;
            let http = crate::sor_client::machine_client().unwrap();
            let sent = json!({"note": "lands", "receipt": copied_receipt()});

            let err = super::super::patch_at(&http, &base, &content, signed(), &id, &sent)
                .await
                .expect_err("the pin door is dark");
            let said = format!("{err:#}");
            let md = metadata_of(&jobs, &id).await;
            assert_eq!(md["note"], json!("lands"), "the patch committed");
            let reference = boss_core::evidence::EvidenceRef::from_value(&md["receipt"])
                .expect("a reference")
                .unwrap();
            for want in [
                format!("{id} patched"),
                format!(
                    "file {} under key \"receipt\" is NOT pinned",
                    reference.file_id
                ),
                "503".to_string(),
                "re-run the same patch".to_string(),
            ] {
                assert!(said.contains(&want), "{want:?} missing from: {said}");
            }
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn a_store_that_cannot_hold_the_original_patches_nothing() {
            let (base, jobs) = serve().await;
            let id = filed(&base, &jobs).await;
            let http = crate::sor_client::machine_client().unwrap();
            let before = stored(&jobs).await[0].metadata.clone();
            // Nothing listens here: the upload cannot land.
            let sent = json!({"note": "kept back too", "receipt": over_budget()});
            let err =
                super::super::patch_at(&http, &base, "http://127.0.0.1:9", signed(), &id, &sent)
                    .await
                    .expect_err("no original stored, no patch");
            let said = format!("{err:#}");
            assert!(said.contains("was not patched"), "{said}");
            assert!(said.contains("\"receipt\""), "{said}");
            assert_eq!(stored(&jobs).await[0].metadata, before, "nothing landed");
        }

        /// A patch of ordinary values needs no file store at all.
        #[tokio::test(flavor = "multi_thread")]
        async fn a_small_patch_lands_inline_without_the_store() {
            let (base, jobs) = serve().await;
            let id = filed(&base, &jobs).await;
            let http = crate::sor_client::machine_client().unwrap();
            let sent = json!({"note": "x".repeat(60_000)});
            let report =
                super::super::patch_at(&http, &base, "http://127.0.0.1:9", signed(), &id, &sent)
                    .await
                    .expect("patched inline");
            assert!(!report.contains("held whole"), "{report}");
            assert_eq!(stored(&jobs).await[0].metadata["note"], sent["note"]);
        }

        // --------------------------------------------------------------
        // Review run 17c64e1a of car b49db10f: what the store will not
        // hold twice, and what a refusal after an upload owes its reader.
        // --------------------------------------------------------------

        /// File one more packet beside those already filed, and name it.
        async fn filed_another(base: &str, jobs: &InMemoryJobs) -> String {
            let before: Vec<_> = stored(jobs).await.iter().map(|j| j.id).collect();
            file_on(&wire(base.to_string()), filing(None), no_origin())
                .await
                .expect("admitted");
            stored(jobs)
                .await
                .into_iter()
                .find(|j| !before.contains(&j.id))
                .expect("a new packet")
                .id
                .to_string()
        }

        async fn metadata_of(jobs: &InMemoryJobs, id: &str) -> serde_json::Value {
            stored(jobs)
                .await
                .into_iter()
                .find(|j| j.id.to_string() == id)
                .expect("the packet")
                .metadata
        }

        /// Over the 64 KiB line, well under the packet budget.
        fn copied_receipt() -> serde_json::Value {
            json!("the same receipt copied onto a second packet\r\n".repeat(2_500))
        }

        /// B1. The file store holds ONE attachment per stored object, so
        /// a value already held for packet A cannot also be attached to
        /// packet B (409). Before this car B took it inline; it still
        /// does when it fits, and the verb says so, naming the key.
        #[tokio::test(flavor = "multi_thread")]
        async fn a_value_already_held_for_another_packet_lands_inline_and_says_so() {
            let (base, jobs) = serve().await;
            let a = filed_another(&base, &jobs).await;
            let b = filed_another(&base, &jobs).await;
            let content = crate::attach::tests::store().await;
            let http = crate::sor_client::machine_client().unwrap();
            let value = copied_receipt();
            assert!(serde_json::to_vec(&value).unwrap().len() > 64 * 1024);
            let sent = json!({"receipt": value});

            super::super::patch_at(&http, &base, &content, signed(), &a, &sent)
                .await
                .expect("A holds it by reference");
            assert!(
                boss_core::evidence::EvidenceRef::from_value(
                    &metadata_of(&jobs, &a).await["receipt"]
                )
                .is_some(),
                "A carries a reference"
            );

            let report = super::super::patch_at(&http, &base, &content, signed(), &b, &sent)
                .await
                .expect("B takes the same bytes inline");
            assert_eq!(
                metadata_of(&jobs, &b).await["receipt"],
                sent["receipt"],
                "the original, inline on B"
            );
            assert!(report.contains("\"receipt\""), "{report}");
            assert!(report.contains("kept inline"), "{report}");
            assert!(report.contains("another attachment"), "{report}");
            assert!(report.contains("patched — confirmed"), "{report}");
        }

        /// B1, when it does not fit: refused loudly, naming the key, the
        /// limit, and what to do next; B unchanged.
        #[tokio::test(flavor = "multi_thread")]
        async fn a_value_held_for_another_packet_that_cannot_fit_inline_is_refused_by_name() {
            let (base, jobs) = serve().await;
            let a = filed_another(&base, &jobs).await;
            let b = filed_another(&base, &jobs).await;
            let content = crate::attach::tests::store().await;
            let http = crate::sor_client::machine_client().unwrap();
            let sent = json!({"receipt": over_budget()});
            super::super::patch_at(&http, &base, &content, signed(), &a, &sent)
                .await
                .expect("A holds it by reference");
            let before = metadata_of(&jobs, &b).await;

            let err = super::super::patch_at(&http, &base, &content, signed(), &b, &sent)
                .await
                .expect_err("too large for B inline, and not attachable to B");
            let said = format!("{err:#}");
            assert!(said.contains("\"receipt\""), "{said}");
            assert!(said.contains("one attachment per stored object"), "{said}");
            assert!(said.contains("413"), "the budget's own refusal: {said}");
            assert!(said.contains("Next:"), "{said}");
            assert_eq!(metadata_of(&jobs, &b).await, before, "nothing landed");
        }

        /// B2. The second of two large values is refused after the first
        /// was attached: the error names the first's file id, and the
        /// packet is not patched.
        #[tokio::test(flavor = "multi_thread")]
        async fn a_later_key_refused_names_the_originals_already_attached() {
            let (base, jobs) = serve().await;
            let id = filed_another(&base, &jobs).await;
            let content = crate::attach::tests::store().await;
            let http = crate::sor_client::machine_client().unwrap();
            let before = metadata_of(&jobs, &id).await;
            // k2 is over the store's part limit, so its upload is refused
            // after k1's has landed (keys go in order).
            let sent = json!({"k1": copied_receipt(), "k2": "x".repeat(2_200_000)});

            let err = super::super::patch_at(&http, &base, &content, signed(), &id, &sent)
                .await
                .expect_err("k2 cannot be stored");
            let said = format!("{err:#}");
            let listed: serde_json::Value = http
                .get(format!(
                    "{content}/api/files?target_kind=job&target_id={id}"
                ))
                .header("x-boss-user", crate::identity::header(LOGIN))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            let files = listed.as_array().expect("a listing");
            assert_eq!(files.len(), 1, "k1's original is attached: {listed}");
            let k1 = files[0]["id"].as_str().unwrap();
            assert!(said.contains("\"k2\""), "{said}");
            assert!(said.contains(k1), "names k1's file: {said}");
            assert!(said.contains("\"k1\""), "{said}");
            assert!(!said.contains("nothing was sent"), "{said}");
            assert!(said.contains("not patched"), "{said}");
            assert!(said.contains("re-run"), "{said}");
            assert_eq!(metadata_of(&jobs, &id).await, before, "nothing landed");
        }
    }
}
