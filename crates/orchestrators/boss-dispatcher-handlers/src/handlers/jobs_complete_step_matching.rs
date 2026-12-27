//! `jobs.complete_step_matching` — a closing Job completes a step on
//! every open packet whose RECORDED step metadata matches a value the
//! closing Job carries.
//!
//! The gap this closes (backlog c34583cb, decided by design b64c4377):
//! the tenant workflow `publish-the-landing-page` has a `live` step that
//! is TRUE when the newest closed `maintenance-cluster-converge` packet
//! records a `site.hash` equal to the packet's own `publish.site_hash`.
//! No handler could express that. `jobs.complete_linked_step` follows a
//! DECLARED job edge, and the converge packet cannot know which site
//! packet it will make live — the edge points the wrong way, from a
//! packet that does not exist yet. `jobs.complete_step` only completes
//! zero-duration markers. So the site packet waited at `live` for a
//! person to read the converge's record and copy it over: the
//! "retyped, not copied" step the correctness protocol refuses.
//!
//! ## Why this is a handler and not landing-page code
//!
//! Every noun is a rule arg. The handler knows "search the open packets
//! of `kind`; on each one whose `match_step` is completed and recorded
//! `match_field` equal to the value at `event_path`, complete `step`
//! once" — a shape, not a policy. Which kind, which steps, which field
//! and which path are the rule row's business, and the rule that uses
//! it is TENANT-declared (the tenant contract's `seeds/rules.toml`, a
//! separate car). Point it at a different pair of packets and it
//! answers a different obligation: any "the newest X that records
//! value V makes every Y that asked for V true".
//!
//! Rule shape (a tenant's, not one this tree ships):
//! ```toml
//! [[rule]]
//! on_event = "jobs.job.closed"
//! when = "kind = \"maintenance-cluster-converge\" AND outcome = \"converged\""
//! [[rule.do]]
//! handler = "jobs.complete_step_matching"
//! args = { kind = "\"publish-the-landing-page\"", step = "\"live\"", match_step = "\"publish\"", match_field = "\"site_hash\"", event_path = "\"steps.run.site.hash\"", done_metadata = '"{\"converge\": \"{event.id}\", \"site_hash\": \"{value}\"}"', evidence_key = "\"made_live_by\"" }
//! ```
//!
//! ## Where the value comes from — `event_path`
//!
//! A dotted path, read FIRST against the triggering event's payload
//! (`id`, `kind`, `outcome`, `closed_on`, `title`, `subject_id` on a
//! `jobs.job.closed` marker) and, when the payload has no such key,
//! against the closed Job itself, fetched through `GET /api/jobs/{id}`.
//! The close marker deliberately carries no step metadata — it names
//! the packet, and every site that emits it (three, in jobs-api) sends
//! the same seven keys — so a path into the packet's steps has to be
//! fetched. `steps.<slug>.<field…>` finds the step by `spec_slug` and
//! walks `<field…>` inside its `metadata`; any other path walks the
//! Job's JSON as returned (`metadata.<key>`, `title`, …). At every
//! object level the LONGEST key that matches is taken first, so a
//! metadata key spelled with a dot (`"site.hash"`) is found as readily
//! as a nested object (`site: { hash }`) — the converge's record is a
//! tenant's to shape, and the handler must not force one spelling.
//!
//! The comparison is a STRING one on both sides: a string is itself, a
//! number or bool is its JSON text, anything else (an object, an
//! array, null, absent) is "no value". A packet records a hash as a
//! string; a rule that pointed at an object would match nothing and
//! say so.
//!
//! ## An event that is not a closing packet (backlog f4cfb793)
//!
//! `ledger.period.locked` names a PERIOD, not a packet: its payload is
//! `{period_id, locked_by, actor_id, checksum, locked_at}` with no `id`.
//! The handler used to require a payload `id` and return, before any
//! log line, when there was none — so a rule on the lock selected every
//! lock and completed nothing, in silence. Now a payload with no string
//! `id` is evidenced by the event's OWN id (`triggering_event_id`, the
//! envelope id the runner hands every handler), and `event_path` is read
//! from the payload ONLY: an event id is not a Job, so nothing is
//! fetched. A delivery with neither id is refused with a warning naming
//! the rule and topic. A payload that carries an `id` reads exactly as
//! it did, which is every rule written before this one.
//!
//! ## Matching the packet itself — no `match_step` (design b35456ac)
//!
//! `match_step` is optional. Absent, `match_field` is read off the
//! candidate packet's OWN metadata rather than a completed step's. A
//! packet a rule FILED carries its edge there — `jobs.spawn` writes
//! `metadata.<field>` args onto the Job, never onto a step — so the
//! machine-filed `rerail-a-car` repair names its car as `metadata.car`,
//! and the car's close completes the repair naming it as `overtaken`
//! (rule `rerail-a-car-is-overtaken-when-its-car-closes`). Every rule
//! written before names a `match_step` and reads exactly as it did.
//!
//! ## A path the CANDIDATE names — `{candidate.<path>}` (backlog 96e171bf)
//!
//! publish-a-blog-post's `live` step closes on the converge's record of
//! the post's OWN page: `steps.run.site.pages./blog-<slug>.html` equal
//! to the packet's `publish.site_hash` (design f89a241f D3). The slug is
//! each candidate's, so no one value per event can answer it. A
//! `{candidate.<path>}` placeholder in `event_path` is filled from the
//! candidate packet (`steps.<slug>.<field…>` or the Job's JSON, as
//! below) before the path is read, once per candidate:
//! `event_path = "steps.run.site.pages./blog-{candidate.steps.draft.slug}.html"`.
//! A candidate whose placeholder finds nothing, or whose filled path
//! finds no value (the converge did not observe that page, or recorded
//! WHY in place of a hash), is not matched — the common not-yet case,
//! so a debug line, not the warning a fixed path that finds nothing
//! earns. The closing packet is fetched at most once per delivery, and
//! only when some candidate's recorded value is there to compare. The
//! same placeholder fills `done_metadata` strings, so the post's `url`
//! names its own slug; a key whose placeholder finds nothing is not
//! written. A path with no placeholder reads exactly as before.
//!
//! ## What is written
//!
//! `done_metadata` is the same shape `jobs.complete_linked_step` takes:
//! a JSON object on the rule row, filled into keys the step does NOT
//! already carry (a value a person wrote is their record), with string
//! values substituting `{event.<key>}` from the marker's top-level
//! scalars, `{value}` for the matched value and `{candidate.<path>}`
//! from the packet being completed. The triggering Job's id
//! (or, for a non-packet event, the event's id) lands under
//! `evidence_key` (default `matched_from`) as a plain
//! string — the evidence is WHICH packet made this one true, and a
//! reader follows the id. Richer provenance is the template's to
//! carry, in the step kind's own vocabulary, because only the tenant
//! knows what its `live` step requires at done.
//!
//! ## Idempotence
//!
//! JetStream is at-least-once and the close marker is emitted from
//! three sites, so this WILL run more than once for one close. A
//! candidate whose `step` is already `completed` is a no-op, logged at
//! info — and a redelivery finds exactly that, because the first
//! delivery completed it. A candidate whose `step` is still `pending`
//! is skipped too: its `ready_when` has not opened it, and completing
//! a step nothing routed to would fabricate work. Only `ready`/`active`
//! is completed. No candidate at all is the common case for most
//! closes and is a debug line, not a warning; a rule whose `event_path`
//! finds NO value on an event it selected for is a warning, because
//! that is the rule and the event disagreeing about what the event
//! carries.

use super::common::{
    api_client, complete_step as common_complete_step, get_row, open_jobs_of_kind,
};
use super::jobs_complete_linked_step::{is_open, is_unset, step_by_slug, template_arg};
use async_trait::async_trait;
use boss_dispatcher::rules::expr::Value;
use boss_dispatcher::rules::handler::{
    Handler, HandlerError, InvocationContext, MISSING_TRIGGERING_EVENT_ID, arg, arg_string,
};
use serde_json::json;
use std::sync::Arc;

/// Default metadata key the triggering Job's id lands under on the
/// completed step. Overridable per rule via the `evidence_key` arg.
const DEFAULT_EVIDENCE_KEY: &str = "matched_from";

pub struct JobsCompleteStepMatching {
    client: boss_core::machine_token::Client,
    jobs_base: String,
}

impl JobsCompleteStepMatching {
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

    /// The value at `event_path`: the payload first, then the closed Job
    /// (fetched only when the payload does not answer, only when the
    /// trigger IS a Job — an event id is never fetched as one — and at
    /// most once per delivery: `closing` holds it for the next read).
    async fn event_value(
        &self,
        path: &str,
        trigger: &Trigger<'_>,
        closing: &mut Option<serde_json::Value>,
        ctx: &InvocationContext,
    ) -> Result<Option<String>, HandlerError> {
        let segments: Vec<&str> = path.split('.').filter(|s| !s.is_empty()).collect();
        if segments.is_empty() {
            return Ok(None);
        }
        if let Some(v) = walk(&ctx.event_payload, &segments).and_then(scalar_text) {
            return Ok(Some(v));
        }
        let Trigger::Packet(job_id) = trigger else {
            return Ok(None);
        };
        if closing.is_none() {
            let job = get_row(
                &self.client,
                &format!("{}/api/jobs/{job_id}", self.base()),
                &ctx.rule_name,
            )
            .await?;
            *closing = Some(job);
        }
        Ok(closing
            .as_ref()
            .and_then(|job| value_on_job(job, &segments)))
    }

    /// Complete `step` on `job_id`: the template's vocabulary (keys the
    /// step as read holds unset, only) plus the triggering id under
    /// `evidence_key` — through the step merge door, then the status
    /// alone (`common::complete_step`, backlog e39a9d2a). The step's
    /// other keys are not re-sent: the merge door keeps them, where the
    /// PUT this used to be replaced them with the copy it had read.
    async fn complete_step(
        &self,
        job_id: &str,
        step: &serde_json::Value,
        template: Option<&serde_json::Map<String, serde_json::Value>>,
        facts: &Facts<'_>,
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
            .map(|t| render(&existing, t, facts))
            .unwrap_or_default();
        fields.insert(evidence_key.to_string(), json!(facts.triggering_id));
        common_complete_step(&self.client, self.base(), job_id, step_id, fields, rule).await
    }
}

/// What a template may name: the marker's scalars as `{event.<key>}`,
/// the matched value as `{value}` and the packet being completed as
/// `{candidate.<path>}`.
struct Facts<'a> {
    triggering_id: &'a str,
    payload: &'a serde_json::Value,
    value: &'a str,
    candidate: &'a serde_json::Value,
}

/// The placeholder that names the candidate packet (backlog 96e171bf).
const CANDIDATE_OPEN: &str = "{candidate.";

/// PURE: `template` with every `{candidate.<path>}` replaced by the
/// value at `<path>` on `job` (read as `value_on_job` reads), or `None`
/// when a placeholder finds no value or is never closed — a path
/// half-filled names nothing, and must not be read as if it did.
fn fill_candidate(template: &str, job: &serde_json::Value) -> Option<String> {
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find(CANDIDATE_OPEN) {
        out.push_str(&rest[..start]);
        let after = &rest[start + CANDIDATE_OPEN.len()..];
        let end = after.find('}')?;
        let segments: Vec<&str> = after[..end].split('.').filter(|s| !s.is_empty()).collect();
        out.push_str(&value_on_job(job, &segments)?);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

/// What made this delivery happen, and so what the evidence names and
/// whether `event_path` may fall back to fetching a Job.
#[derive(Debug, PartialEq)]
enum Trigger<'a> {
    /// A closing packet: the payload's `id` is the Job, fetchable.
    Packet(&'a str),
    /// Any other event (`ledger.period.locked`, backlog f4cfb793): its
    /// envelope id, and the payload is the whole record.
    Event(&'a str),
}

/// PURE: the payload's string `id` first — every rule written before
/// f4cfb793 reads exactly as it did — else the event's own id. `None`
/// when neither names anything: the runner hands `unknown` for an
/// envelope with no id, and that is no identity to write as evidence.
fn trigger<'a>(payload: &'a serde_json::Value, event_id: &'a str) -> Option<Trigger<'a>> {
    if let Some(id) = payload.get("id").and_then(|v| v.as_str()) {
        return Some(Trigger::Packet(id));
    }
    match event_id {
        "" | MISSING_TRIGGERING_EVENT_ID => None,
        id => Some(Trigger::Event(id)),
    }
}

/// The string a JSON scalar compares as; `None` for anything that is
/// not one (an object, an array, null). Shared with
/// `jobs.retract_matching`, which compares a packet's metadata to an
/// event's value the same way (backlog ac0a0abd).
pub(crate) fn scalar_text(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Walk `segments` into `root`, longest matching key first at every
/// object level, so `["site", "hash"]` finds both `{"site": {"hash":
/// …}}` and `{"site.hash": …}`.
fn walk<'a>(root: &'a serde_json::Value, segments: &[&str]) -> Option<&'a serde_json::Value> {
    if segments.is_empty() {
        return Some(root);
    }
    let obj = root.as_object()?;
    (1..=segments.len()).rev().find_map(|take| {
        obj.get(&segments[..take].join("."))
            .and_then(|next| walk(next, &segments[take..]))
    })
}

/// PURE: `segments` read against a fetched Job. `steps.<slug>.<field…>`
/// is the step's metadata; anything else is the Job's own JSON.
fn value_on_job(job: &serde_json::Value, segments: &[&str]) -> Option<String> {
    let found = match segments {
        ["steps", slug, rest @ ..] if !rest.is_empty() => {
            walk(step_by_slug(job, slug)?.get("metadata")?, rest)
        }
        _ => walk(job, segments),
    };
    found.and_then(scalar_text)
}

/// The template's keys the step as read (`existing`) holds unset —
/// metadata a person already wrote is their record, not this
/// obligation's to overwrite — with string values substituting the
/// facts. Only those keys: they ride the step merge door.
fn render(
    existing: &serde_json::Map<String, serde_json::Value>,
    template: &serde_json::Map<String, serde_json::Value>,
    facts: &Facts<'_>,
) -> serde_json::Map<String, serde_json::Value> {
    let event_scalars: Vec<(String, String)> = facts
        .payload
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| scalar_text(v).map(|s| (format!("{{event.{k}}}"), s)))
        .collect();
    template
        .iter()
        .filter(|(k, _)| is_unset(existing.get(*k)))
        .filter_map(|(k, v)| {
            let v = match v {
                serde_json::Value::String(s) => {
                    let s = event_scalars
                        .iter()
                        .fold(s.replace("{value}", facts.value), |acc, (from, to)| {
                            acc.replace(from, to)
                        });
                    // A key whose candidate placeholder finds nothing is
                    // not written: a half-filled value is a wrong record,
                    // and a required field left unset is refused loudly
                    // at completion rather than recorded wrong.
                    serde_json::Value::String(fill_candidate(&s, facts.candidate)?)
                }
                other => other.clone(),
            };
            Some((k.clone(), v))
        })
        .collect()
}

#[async_trait]
impl Handler for JobsCompleteStepMatching {
    fn name(&self) -> &'static str {
        "jobs.complete_step_matching"
    }

    async fn invoke(
        &self,
        args: &[(String, Value)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let kind = arg_string(args, "kind")?;
        let step_slug = arg_string(args, "step")?;
        // Optional since design b35456ac: absent, `match_field` is read
        // off the candidate packet's OWN metadata (see the module doc).
        let match_step = match arg(args, "match_step") {
            None => None,
            Some(_) => Some(arg_string(args, "match_step")?),
        };
        let match_field = arg_string(args, "match_field")?;
        let event_path = arg_string(args, "event_path")?;
        let evidence_key = match arg(args, "evidence_key") {
            Some(Value::String(s)) if !s.is_empty() => s.as_str(),
            _ => DEFAULT_EVIDENCE_KEY,
        };
        let template = template_arg(args, "done_metadata", &ctx.rule_name);

        // A `jobs.job.closed` payload carries the closing Job's id; any
        // other event is evidenced by its own id (backlog f4cfb793). One
        // with neither cannot be evidenced, and a redelivery would find
        // the same absence, so it is a no-op rather than an error that
        // retries forever — but a LOGGED one: until f4cfb793 this return
        // came before every log line, and a rule on `ledger.period.locked`
        // selected every lock and completed nothing in silence.
        let Some(fired_by) = trigger(&ctx.event_payload, &ctx.triggering_event_id) else {
            tracing::warn!(
                rule = %ctx.rule_name,
                topic = %ctx.triggering_topic,
                "event carries no payload id and no event id to record as evidence — completing nothing"
            );
            return Ok(());
        };
        let (Trigger::Packet(triggering_id) | Trigger::Event(triggering_id)) = fired_by;

        // A path with no `{candidate.…}` is one value for every packet:
        // read it once, and a rule that selected an event carrying
        // nothing there is told so. A path the candidate fills is read
        // per packet below (backlog 96e171bf).
        let per_candidate = event_path.contains(CANDIDATE_OPEN);
        let mut closing: Option<serde_json::Value> = None;
        let fixed = if per_candidate {
            None
        } else {
            let Some(value) = self
                .event_value(event_path, &fired_by, &mut closing, ctx)
                .await?
            else {
                // The rule selected this event and the event carries
                // nothing at the path the rule named: the two disagree
                // about what the event records, which is rule authoring
                // worth a line nobody has to go re-derive. Not an error
                // — a redelivery would find the same absence.
                tracing::warn!(
                    rule = %ctx.rule_name,
                    trigger = %triggering_id,
                    event_path = %event_path,
                    "no value at event_path — completing nothing"
                );
                return Ok(());
            };
            Some(value)
        };

        let candidates = open_jobs_of_kind(&self.client, self.base(), kind, &ctx.rule_name).await?;
        let mut matched = 0usize;
        for job in &candidates {
            let recorded = match match_step {
                Some(slug) => step_by_slug(job, slug)
                    .filter(|s| s.get("status").and_then(|v| v.as_str()) == Some("completed"))
                    .and_then(|s| s.get("metadata")),
                None => job.get("metadata"),
            }
            .and_then(|m| m.get(match_field))
            .and_then(scalar_text);
            let Some(recorded) = recorded else {
                continue;
            };
            let value = match &fixed {
                Some(v) => v.clone(),
                None => {
                    let found = match fill_candidate(event_path, job) {
                        Some(path) => {
                            self.event_value(&path, &fired_by, &mut closing, ctx)
                                .await?
                        }
                        None => None,
                    };
                    let Some(v) = found else {
                        // The not-yet case: this packet's page was not
                        // observed by this converge, or was recorded as a
                        // reason rather than a hash.
                        tracing::debug!(
                            rule = %ctx.rule_name,
                            packet = %job.get("id").and_then(|v| v.as_str()).unwrap_or(""),
                            event_path = %event_path,
                            "no value at this packet's event_path — skipping"
                        );
                        continue;
                    };
                    v
                }
            };
            if recorded != value {
                continue;
            }
            let facts = Facts {
                triggering_id,
                payload: &ctx.event_payload,
                value: &value,
                candidate: job,
            };
            matched += 1;
            let job_id = job.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let Some(step) = step_by_slug(job, step_slug) else {
                tracing::warn!(
                    rule = %ctx.rule_name,
                    packet = %job_id,
                    "matched but has no step `{step_slug}` — completing nothing on it"
                );
                continue;
            };
            let status = step.get("status").and_then(|v| v.as_str()).unwrap_or("");
            if status == "completed" {
                // A redelivery, or a person got there first. Either way
                // the record is already true.
                tracing::info!(
                    rule = %ctx.rule_name,
                    packet = %job_id,
                    trigger = %triggering_id,
                    "`{step_slug}` already completed — no-op"
                );
                continue;
            }
            if !is_open(step) {
                // `pending`: the packet's own `ready_when` has not opened
                // it. A step nothing routed to is not this obligation's
                // to complete.
                tracing::debug!(
                    rule = %ctx.rule_name,
                    packet = %job_id,
                    "`{step_slug}` is {status}, not open — skipping"
                );
                continue;
            }
            self.complete_step(
                job_id,
                step,
                template.as_ref(),
                &facts,
                evidence_key,
                &ctx.rule_name,
            )
            .await?;
        }
        if matched == 0 {
            tracing::debug!(
                rule = %ctx.rule_name,
                trigger = %triggering_id,
                "no open {kind} packet records {}.{match_field} equal to the value at {event_path}",
                match_step.unwrap_or("metadata")
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::response::IntoResponse;
    use axum::{Json, Router, extract::Path, extract::Query, routing::get};
    use std::collections::HashMap;
    use std::sync::Mutex;

    const CONVERGE: &str = "11111111-1111-1111-1111-111111111111";
    const SITE_A: &str = "22222222-2222-2222-2222-222222222222";
    const SITE_B: &str = "33333333-3333-3333-3333-333333333333";
    const LIVE_A: &str = "44444444-4444-4444-4444-444444444444";
    const LIVE_B: &str = "55555555-5555-5555-5555-555555555555";

    fn ctx(payload: serde_json::Value) -> InvocationContext {
        InvocationContext {
            event_timestamp: None,
            rule_name: "site-goes-live-on-converge".into(),
            triggering_event_id: "evt-close-1".into(),
            triggering_topic: "jobs.job.closed".into(),
            event_payload: payload,
        }
    }

    /// The args a tenant rule row would evaluate to.
    fn args() -> Vec<(String, Value)> {
        vec![
            ("kind".to_string(), Value::String("publish-the-landing-page".into())),
            ("step".to_string(), Value::String("live".into())),
            ("match_step".to_string(), Value::String("publish".into())),
            ("match_field".to_string(), Value::String("site_hash".into())),
            (
                "event_path".to_string(),
                Value::String("steps.run.site.hash".into()),
            ),
            (
                "done_metadata".to_string(),
                Value::String(
                    r#"{"converge": "{event.id}", "site_hash": "{value}", "note": "made live by {event.kind} {event.outcome}"}"#.into(),
                ),
            ),
            ("evidence_key".to_string(), Value::String("made_live_by".into())),
        ]
    }

    /// The close marker in the shape all three emit sites produce:
    /// every key present, and NO step metadata.
    fn close_marker() -> serde_json::Value {
        json!({
            "id": CONVERGE,
            "closed_on": "2026-09-17",
            "kind": "maintenance-cluster-converge",
            "outcome": "converged",
            "title": "Converge the cluster",
            "subject_id": "cluster",
            "parent_step_id": null,
        })
    }

    /// The closed converge packet, its `run` step recording the site
    /// hash it made live — nested, the way a runner writes an object.
    fn converge(run_metadata: serde_json::Value) -> serde_json::Value {
        json!({
            "id": CONVERGE,
            "kind": "maintenance-cluster-converge",
            "title": "Converge the cluster",
            "status": "closed",
            "metadata": { "outcome": "converged" },
            "steps": [
                { "id": "c-run", "spec_slug": "run", "status": "completed",
                  "metadata": run_metadata },
            ],
        })
    }

    /// An open site packet whose `publish` step recorded `site_hash`
    /// and whose `live` step is in `live_status`.
    fn site(id: &str, live_id: &str, site_hash: &str, live_status: &str) -> serde_json::Value {
        json!({
            "id": id,
            "kind": "publish-the-landing-page",
            "title": format!("Publish {site_hash}"),
            "status": "open",
            "metadata": {},
            "steps": [
                { "id": format!("{id}-publish"), "spec_slug": "publish", "status": "completed",
                  "metadata": { "site_hash": site_hash } },
                { "id": live_id, "spec_slug": "live", "status": live_status,
                  "metadata": { "authority_role": "platform-admin" } },
            ],
        })
    }

    type Puts = Arc<Mutex<Vec<(String, String, serde_json::Value)>>>;

    /// Stand-in for jobs-api: `GET /api/jobs?kind=&status=` filters the
    /// stored Jobs and answers the `{data, total}` page the real list
    /// does (steps inline, as the real list enriches them); `GET
    /// /api/jobs/{id}` serves one; every step PUT is recorded as
    /// `(job, step, body)` and applied, so a second delivery reads
    /// what the first wrote.
    async fn mock_jobs(jobs: Vec<serde_json::Value>) -> (String, Puts) {
        let puts: Puts = Arc::new(Mutex::new(Vec::new()));
        let by_id: Arc<Mutex<HashMap<String, serde_json::Value>>> = Arc::new(Mutex::new(
            jobs.into_iter()
                .map(|j| (j["id"].as_str().unwrap_or_default().to_string(), j))
                .collect(),
        ));
        let list_jobs = by_id.clone();
        let get_jobs = by_id.clone();
        let put_jobs = by_id.clone();
        let merge_jobs = by_id.clone();
        let put_log = puts.clone();
        let merge_log = puts.clone();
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
                        let puts = put_log.clone();
                        let by_id = put_jobs.clone();
                        async move {
                            // The decided end state (e39a9d2a).
                            if let Some(refused) =
                                super::super::listing_stub::end_state_step_put(&id, &step_id, &body)
                            {
                                return refused;
                            }
                            puts.lock()
                                .unwrap()
                                .push((id.clone(), step_id.clone(), body.clone()));
                            if let Some(job) = by_id.lock().unwrap().get_mut(&id) {
                                apply_step_write(job, &step_id, |step| {
                                    if let Some(status) = body.get("status") {
                                        step["status"] = status.clone();
                                    }
                                });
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
                        let puts = merge_log.clone();
                        let by_id = merge_jobs.clone();
                        async move {
                            puts.lock().unwrap().push((
                                id.clone(),
                                format!("{step_id}/metadata"),
                                body.clone(),
                            ));
                            if let Some(job) = by_id.lock().unwrap().get_mut(&id) {
                                apply_step_write(job, &step_id, |step| {
                                    if let (Some(stored), Some(sent)) =
                                        (step["metadata"].as_object_mut(), body.as_object())
                                    {
                                        for (k, v) in sent {
                                            stored.insert(k.clone(), v.clone());
                                        }
                                    }
                                });
                            }
                            Json(json!({ "ok": true }))
                        }
                    },
                ),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}"), puts)
    }

    /// The mock's step write: apply `write` to the stored step — the
    /// PUT's status, or the merge door's keys — so a second delivery
    /// reads what the first wrote.
    fn apply_step_write(
        job: &mut serde_json::Value,
        step_id: &str,
        write: impl Fn(&mut serde_json::Value),
    ) {
        let Some(steps) = job.get_mut("steps").and_then(|s| s.as_array_mut()) else {
            return;
        };
        for step in steps.iter_mut() {
            if step.get("id").and_then(|v| v.as_str()) == Some(step_id) {
                write(step);
            }
        }
    }

    /// The obligation: the converge that made `abc123` live completes
    /// `live` on the ONE site packet that published `abc123` — not on
    /// the one that published `def456` — with the template rendered
    /// from the marker and the matched value, the converge's id under
    /// the evidence key, and the step's existing metadata kept (the
    /// PUT replaces top-level metadata wholesale).
    #[tokio::test]
    async fn a_matching_recorded_value_completes_exactly_one_step() {
        let (base, puts) = mock_jobs(vec![
            converge(json!({ "site": { "hash": "abc123" } })),
            site(SITE_A, LIVE_A, "abc123", "ready"),
            site(SITE_B, LIVE_B, "def456", "ready"),
        ])
        .await;
        let h = JobsCompleteStepMatching::with_client(crate::handlers::common::api_client(), base);
        h.invoke(&args(), &ctx(close_marker())).await.expect("runs");

        let calls = puts.lock().unwrap().clone();
        assert_eq!(
            calls.len(),
            2,
            "exactly one step completed — the merge, then the flip: {calls:?}"
        );
        let (job, step, body) = &calls[0];
        assert_eq!(
            job, SITE_A,
            "the packet that published the hash the converge made live"
        );
        assert_eq!(step, &format!("{LIVE_A}/metadata"));
        assert_eq!(body["made_live_by"], CONVERGE, "the evidence is the id");
        assert_eq!(body["converge"], CONVERGE, "{{event.id}} rendered");
        assert_eq!(body["site_hash"], "abc123", "{{value}} rendered");
        assert_eq!(
            body["note"], "made live by maintenance-cluster-converge converged",
            "every marker scalar is a substitution"
        );
        assert!(
            body.get("authority_role").is_none(),
            "the step's own keys are not re-sent: the merge door keeps them (e39a9d2a)"
        );
        assert_eq!((calls[1].0.as_str(), calls[1].1.as_str()), (SITE_A, LIVE_A));
        assert_eq!(
            calls[1].2,
            json!({ "status": "completed" }),
            "the flip alone"
        );
    }

    /// A metadata key spelled WITH the dot (`"site.hash"`) is the same
    /// record as the nested object — the converge's shape is the
    /// tenant's, and the path must read both.
    #[tokio::test]
    async fn a_dotted_metadata_key_matches_as_readily_as_a_nested_one() {
        let (base, puts) = mock_jobs(vec![
            converge(json!({ "site.hash": "abc123" })),
            site(SITE_A, LIVE_A, "abc123", "active"),
        ])
        .await;
        let h = JobsCompleteStepMatching::with_client(crate::handlers::common::api_client(), base);
        h.invoke(&args(), &ctx(close_marker())).await.expect("runs");
        let calls = puts.lock().unwrap().clone();
        assert_eq!(calls.len(), 2, "the merge, then the flip: {calls:?}");
        assert_eq!(calls[1].1, LIVE_A, "an active step is open too");
    }

    /// A value no open packet recorded completes nothing.
    #[tokio::test]
    async fn a_value_nothing_recorded_completes_nothing() {
        let (base, puts) = mock_jobs(vec![
            converge(json!({ "site": { "hash": "zzz999" } })),
            site(SITE_A, LIVE_A, "abc123", "ready"),
            site(SITE_B, LIVE_B, "def456", "ready"),
        ])
        .await;
        let h = JobsCompleteStepMatching::with_client(crate::handlers::common::api_client(), base);
        h.invoke(&args(), &ctx(close_marker())).await.expect("runs");
        assert!(
            puts.lock().unwrap().is_empty(),
            "no packet published zzz999"
        );
    }

    /// A redelivery (three emit sites, at-least-once) finds the step it
    /// completed and writes nothing — and so does a first delivery on a
    /// packet a person already made live.
    #[tokio::test]
    async fn an_already_completed_step_is_a_noop() {
        let (base, puts) = mock_jobs(vec![
            converge(json!({ "site": { "hash": "abc123" } })),
            site(SITE_A, LIVE_A, "abc123", "ready"),
        ])
        .await;
        let h = JobsCompleteStepMatching::with_client(crate::handlers::common::api_client(), base);
        h.invoke(&args(), &ctx(close_marker())).await.expect("runs");
        h.invoke(&args(), &ctx(close_marker()))
            .await
            .expect("redelivery runs");
        assert_eq!(
            puts.lock().unwrap().len(),
            2,
            "the second delivery found `live` completed and wrote nothing"
        );

        let (base, puts) = mock_jobs(vec![
            converge(json!({ "site": { "hash": "abc123" } })),
            site(SITE_A, LIVE_A, "abc123", "completed"),
        ])
        .await;
        let h = JobsCompleteStepMatching::with_client(crate::handlers::common::api_client(), base);
        h.invoke(&args(), &ctx(close_marker())).await.expect("runs");
        assert!(
            puts.lock().unwrap().is_empty(),
            "already completed by a person"
        );
    }

    /// A `pending` step is one the packet's own `ready_when` has not
    /// opened; completing it would fabricate work nothing routed to.
    #[tokio::test]
    async fn a_pending_step_is_not_completed() {
        let (base, puts) = mock_jobs(vec![
            converge(json!({ "site": { "hash": "abc123" } })),
            site(SITE_A, LIVE_A, "abc123", "pending"),
        ])
        .await;
        let h = JobsCompleteStepMatching::with_client(crate::handlers::common::api_client(), base);
        h.invoke(&args(), &ctx(close_marker())).await.expect("runs");
        assert!(puts.lock().unwrap().is_empty());
    }

    /// A converge that recorded no hash (the path finds nothing on the
    /// marker OR on the fetched packet) completes nothing, and does not
    /// fail — a redelivery would find the same absence.
    #[tokio::test]
    async fn a_missing_event_value_completes_nothing() {
        let (base, puts) = mock_jobs(vec![
            converge(json!({ "exit_code": 0 })),
            site(SITE_A, LIVE_A, "abc123", "ready"),
        ])
        .await;
        let h = JobsCompleteStepMatching::with_client(crate::handlers::common::api_client(), base);
        h.invoke(&args(), &ctx(close_marker())).await.expect("runs");
        assert!(puts.lock().unwrap().is_empty());
    }

    /// A path the marker itself answers never fetches the packet: the
    /// mock holds no converge here, and the match still completes.
    #[tokio::test]
    async fn a_path_the_marker_answers_needs_no_fetch() {
        let (base, puts) = mock_jobs(vec![site(SITE_A, LIVE_A, CONVERGE, "ready")]).await;
        let mut a = args();
        a.retain(|(k, _)| k != "event_path");
        a.push(("event_path".to_string(), Value::String("id".into())));
        let h = JobsCompleteStepMatching::with_client(crate::handlers::common::api_client(), base);
        h.invoke(&a, &ctx(close_marker())).await.expect("runs");
        assert_eq!(puts.lock().unwrap().len(), 2, "the merge, then the flip");
    }

    /// NO `match_step`: the value is the candidate packet's OWN metadata
    /// (design b35456ac). A `rerail-a-car` repair records the car it was
    /// filed for as `metadata.car`, and no step of it names the car, so
    /// the car's close completes the repair naming it — and only that one.
    #[tokio::test]
    async fn without_a_match_step_the_packets_own_metadata_is_matched() {
        let repair = |id: &str, step_id: &str, car: &str| {
            json!({
                "id": id,
                "kind": "rerail-a-car",
                "status": "open",
                "metadata": { "car": car },
                "steps": [
                    { "id": format!("{id}-filed"), "spec_slug": "filed", "status": "completed",
                      "metadata": {} },
                    { "id": step_id, "spec_slug": "rerail", "status": "active",
                      "metadata": { "authority_role": "platform-admin" } },
                ],
            })
        };
        let (base, puts) = mock_jobs(vec![
            repair(SITE_A, LIVE_A, CONVERGE),
            repair(SITE_B, LIVE_B, "someone-elses-car"),
        ])
        .await;
        let a = vec![
            ("kind".to_string(), Value::String("rerail-a-car".into())),
            ("step".to_string(), Value::String("rerail".into())),
            ("match_field".to_string(), Value::String("car".into())),
            ("event_path".to_string(), Value::String("id".into())),
            (
                "done_metadata".to_string(),
                Value::String(r#"{"result": "overtaken"}"#.into()),
            ),
        ];
        let h = JobsCompleteStepMatching::with_client(crate::handlers::common::api_client(), base);
        h.invoke(&a, &ctx(close_marker())).await.expect("runs");
        let calls = puts.lock().unwrap().clone();
        assert_eq!(calls.len(), 2, "the merge, then the flip: {calls:?}");
        assert_eq!(calls[0].0, SITE_A, "the repair naming the closed car");
        assert_eq!(calls[0].2["result"], "overtaken");
        assert_eq!(calls[0].2[DEFAULT_EVIDENCE_KEY], CONVERGE);
        assert_eq!((calls[1].0.as_str(), calls[1].1.as_str()), (SITE_A, LIVE_A));
    }

    // ── A path the CANDIDATE names (backlog 96e171bf) ──────────────
    //
    // publish-a-blog-post's `live` step closes on the converge's record
    // of the POST: `pages["/blog-<slug>.html"]` equal to the packet's
    // own `publish.site_hash` (design f89a241f D3). The path into the
    // converge differs per packet, so `event_path` names the candidate's
    // own slug as `{candidate.steps.draft.slug}`, filled per packet.

    const POST_A: &str = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb";
    const POST_B: &str = "cccccccc-cccc-cccc-cccc-cccccccccccc";
    const POST_C: &str = "dddddddd-dddd-dddd-dddd-dddddddddddd";
    const POST_LIVE_A: &str = "eeeeeeee-eeee-eeee-eeee-eeeeeeeeeeee";
    const POST_LIVE_B: &str = "ffffffff-ffff-ffff-ffff-ffffffffffff";
    const POST_LIVE_C: &str = "12121212-1212-1212-1212-121212121212";

    /// The args the tenant's blog rule (BLOG_RULE_FIXTURE) evaluates to.
    fn blog_args() -> Vec<(String, Value)> {
        vec![
            ("kind".to_string(), Value::String("publish-a-blog-post".into())),
            ("step".to_string(), Value::String("live".into())),
            ("match_step".to_string(), Value::String("publish".into())),
            ("match_field".to_string(), Value::String("site_hash".into())),
            (
                "event_path".to_string(),
                Value::String("steps.run.site.pages./blog-{candidate.steps.draft.slug}.html".into()),
            ),
            (
                "done_metadata".to_string(),
                Value::String(
                    r#"{"url": "https://www.algedonic.dev/blog-{candidate.steps.draft.slug}.html"}"#
                        .into(),
                ),
            ),
            ("evidence_key".to_string(), Value::String("converge".into())),
        ]
    }

    /// An open blog-post packet: `draft` recorded the slug, `publish`
    /// the sha256 of site/blog-<slug>.html at the merge.
    fn post(id: &str, live_id: &str, slug: &str, site_hash: &str, live: &str) -> serde_json::Value {
        json!({
            "id": id,
            "kind": "publish-a-blog-post",
            "status": "open",
            "metadata": {},
            "steps": [
                { "id": format!("{id}-draft"), "spec_slug": "draft", "status": "completed",
                  "metadata": { "slug": slug } },
                { "id": format!("{id}-publish"), "spec_slug": "publish", "status": "completed",
                  "metadata": { "site_hash": site_hash } },
                { "id": live_id, "spec_slug": "live", "status": live,
                  "metadata": {} },
            ],
        })
    }

    /// The converge whose run step recorded `/` and each staged page.
    fn converge_with_pages(pages: serde_json::Value) -> serde_json::Value {
        converge(json!({ "site": { "hash": "h-index", "pages": pages } }))
    }

    /// The obligation: the post whose page the converge served with
    /// the hash it published goes live — and the post whose page was
    /// served with ANOTHER hash, and the post whose page the converge
    /// never observed, do not.
    #[tokio::test]
    async fn a_blog_post_goes_live_only_on_its_own_pages_matching_hash() {
        let (base, puts) = mock_jobs(vec![
            converge_with_pages(json!({
                "/index.html": "h-index",
                "/blog-hello.html": "h-hello",
                "/blog-edited.html": "h-older-text",
            })),
            post(POST_A, POST_LIVE_A, "hello", "h-hello", "ready"),
            post(POST_B, POST_LIVE_B, "edited", "h-edited", "ready"),
            post(POST_C, POST_LIVE_C, "unserved", "h-unserved", "ready"),
        ])
        .await;
        let h = JobsCompleteStepMatching::with_client(crate::handlers::common::api_client(), base);
        h.invoke(&blog_args(), &ctx(close_marker()))
            .await
            .expect("runs");

        let calls = puts.lock().unwrap().clone();
        assert_eq!(
            calls.len(),
            2,
            "one post, the merge then the flip: {calls:?}"
        );
        let (job, step, body) = &calls[0];
        assert_eq!(job, POST_A, "the post whose own page carries its hash");
        assert_eq!(step, &format!("{POST_LIVE_A}/metadata"));
        assert_eq!(
            body["converge"], CONVERGE,
            "the evidence is the converge's id"
        );
        assert_eq!(
            body["url"], "https://www.algedonic.dev/blog-hello.html",
            "the template names the candidate's own slug"
        );
        assert_eq!(
            (calls[1].0.as_str(), calls[1].1.as_str()),
            (POST_A, POST_LIVE_A)
        );
    }

    /// A page the converge could not read is recorded as WHY, not a
    /// hash (cluster-deploy-lib.sh site_page) — an object, which is
    /// "no value", so nothing goes live on it. And a post the landing
    /// page's hash happens to equal is not made live by `/`.
    #[tokio::test]
    async fn a_page_recorded_as_a_reason_or_only_the_index_completes_nothing() {
        let (base, puts) = mock_jobs(vec![
            converge_with_pages(json!({
                "/index.html": "h-index",
                "/blog-hello.html": { "http_status": 404 },
            })),
            post(POST_A, POST_LIVE_A, "hello", "h-hello", "ready"),
            post(POST_B, POST_LIVE_B, "index", "h-other", "ready"),
            post(POST_C, POST_LIVE_C, "nope", "h-index", "ready"),
        ])
        .await;
        let h = JobsCompleteStepMatching::with_client(crate::handlers::common::api_client(), base);
        h.invoke(&blog_args(), &ctx(close_marker()))
            .await
            .expect("runs");
        assert!(
            puts.lock().unwrap().is_empty(),
            "{:?}",
            puts.lock().unwrap()
        );
    }

    #[test]
    fn a_candidate_placeholder_fills_from_the_candidate_or_names_nothing() {
        let p = post(POST_A, POST_LIVE_A, "hello", "h", "ready");
        assert_eq!(
            fill_candidate(
                "steps.run.site.pages./blog-{candidate.steps.draft.slug}.html",
                &p
            )
            .as_deref(),
            Some("steps.run.site.pages./blog-hello.html")
        );
        assert_eq!(
            fill_candidate("steps.run.site.hash", &p).as_deref(),
            Some("steps.run.site.hash"),
            "a path with no placeholder is itself"
        );
        assert_eq!(
            fill_candidate("x.{candidate.steps.draft.missing}", &p),
            None,
            "a placeholder the candidate cannot answer names no path"
        );
        assert_eq!(
            fill_candidate("x.{candidate.steps.draft.slug", &p),
            None,
            "an unclosed placeholder names no path"
        );
    }

    /// The rule row the tenant's `seeds/rules.toml` carries beside the
    /// landing page's — the shape this tree does not ship as a live
    /// rule (a tenant workflow's rule is the tenant's). It validates
    /// and evaluates to `blog_args()`.
    const BLOG_RULE_FIXTURE: &str = r#"
[[rule]]
name = "blog-post-goes-live-on-converge"
why = "a converge whose record of /blog-<slug>.html carries the hash a post published makes that post live"
version = 1
on_event = "jobs.job.closed"
when = "kind = \"maintenance-cluster-converge\""
[[rule.do]]
handler = "jobs.complete_step_matching"
args = { kind = "\"publish-a-blog-post\"", step = "\"live\"", match_step = "\"publish\"", match_field = "\"site_hash\"", event_path = "\"steps.run.site.pages./blog-{candidate.steps.draft.slug}.html\"", done_metadata = '"{\"url\": \"https://www.algedonic.dev/blog-{candidate.steps.draft.slug}.html\"}"', evidence_key = "\"converge\"" }
"#;

    #[test]
    fn the_blog_rule_validates_and_evaluates_to_the_args_the_handler_reads() {
        use boss_dispatcher::rules::authoring::validate;
        use boss_dispatcher::rules::expr::NoHelpers;
        use boss_dispatcher::rules::registry::{Registry, match_event, parse_raw};

        let raw = parse_raw(BLOG_RULE_FIXTURE).expect("the fixture is a rule file");
        validate(&raw.rules[0]).expect("validates as _validate would");
        let reg = Registry::from_raw(raw).expect("loads as the dispatcher would");
        let outcome = match_event(&reg, "jobs.job.closed", &close_marker(), &NoHelpers);
        assert!(outcome.skipped.is_empty(), "{:?}", outcome.skipped);
        let inv = &outcome.matched[0].invocations[0];
        for (k, v) in &blog_args() {
            assert_eq!(arg(&inv.args, k), Some(v), "arg {k}");
        }
    }

    // ── A non-packet event (backlog f4cfb793) ──────────────────────
    //
    // `ledger.period.locked` names a period, not a packet: its payload
    // is `{period_id, locked_by, actor_id, checksum, locked_at}` with no
    // `id` (boss-ledger `periods.rs`). Until this car the handler
    // returned before its first log line on such an event, so a rule on
    // it selected every lock and completed nothing, in silence.

    const PERIOD: &str = "66666666-6666-6666-6666-666666666666";
    const CLOSE_A: &str = "77777777-7777-7777-7777-777777777777";
    const CLOSE_B: &str = "88888888-8888-8888-8888-888888888888";
    const LOCK_A: &str = "99999999-9999-9999-9999-999999999999";
    const LOCK_B: &str = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
    /// The envelope id the runner hands every handler as
    /// `triggering_event_id` — the only identity a lock event has.
    const LOCK_EVENT: &str = "d610597e-ae6a-4062-8563-ae0d3a182969";

    /// The lock event's payload in the shape the ledger emits it (plus
    /// the `_actor`/`_partition` stamp keys the live row carries).
    fn lock_marker() -> serde_json::Value {
        json!({
            "_actor": "emp-david",
            "_partition": "real",
            "period_id": PERIOD,
            "locked_by": "emp-david",
            "actor_id": "emp-david",
            "checksum": "sha256:d26b",
            "locked_at": "2026-10-09T17:28:52Z",
        })
    }

    fn lock_ctx(event_id: &str) -> InvocationContext {
        InvocationContext {
            event_timestamp: None,
            rule_name: "a-period-lock-completes-its-close".into(),
            triggering_event_id: event_id.into(),
            triggering_topic: "ledger.period.locked".into(),
            event_payload: lock_marker(),
        }
    }

    /// The args 621f57f7's tenant rule would evaluate to.
    fn lock_args() -> Vec<(String, Value)> {
        vec![
            ("kind".to_string(), Value::String("close-a-period".into())),
            ("step".to_string(), Value::String("lock".into())),
            ("match_step".to_string(), Value::String("period".into())),
            ("match_field".to_string(), Value::String("period_id".into())),
            ("event_path".to_string(), Value::String("period_id".into())),
            (
                "done_metadata".to_string(),
                Value::String(
                    r#"{"checksum": "{event.checksum}", "locked_at": "{event.locked_at}"}"#.into(),
                ),
            ),
            (
                "evidence_key".to_string(),
                Value::String("lock_event".into()),
            ),
        ]
    }

    /// An open close-a-period packet whose `period` step recorded
    /// `period_id` and whose `lock` step is in `lock_status`.
    fn close_a_period(
        id: &str,
        lock_id: &str,
        period_id: &str,
        lock_status: &str,
    ) -> serde_json::Value {
        json!({
            "id": id,
            "kind": "close-a-period",
            "status": "open",
            "metadata": {},
            "steps": [
                { "id": format!("{id}-period"), "spec_slug": "period", "status": "completed",
                  "metadata": { "period_id": period_id } },
                { "id": lock_id, "spec_slug": "lock", "status": lock_status,
                  "metadata": {} },
            ],
        })
    }

    /// The obligation f4cfb793 exists for: the lock of PERIOD completes
    /// `lock` on the ONE close that recorded PERIOD — the value read
    /// from the payload, the evidence the event's own id, and the
    /// template filled from the payload's scalars.
    #[tokio::test]
    async fn a_non_packet_event_completes_from_its_payload_under_its_event_id() {
        let (base, puts) = mock_jobs(vec![
            close_a_period(CLOSE_A, LOCK_A, PERIOD, "ready"),
            close_a_period(CLOSE_B, LOCK_B, "another-period", "ready"),
        ])
        .await;
        let h = JobsCompleteStepMatching::with_client(crate::handlers::common::api_client(), base);
        h.invoke(&lock_args(), &lock_ctx(LOCK_EVENT))
            .await
            .expect("runs");

        let calls = puts.lock().unwrap().clone();
        assert_eq!(calls.len(), 2, "the merge, then the flip: {calls:?}");
        let (job, step, body) = &calls[0];
        assert_eq!(job, CLOSE_A, "the close that recorded the locked period");
        assert_eq!(step, &format!("{LOCK_A}/metadata"));
        assert_eq!(
            body["lock_event"], LOCK_EVENT,
            "the evidence is the event's own id — the lock has no packet"
        );
        assert_eq!(body["checksum"], "sha256:d26b", "{{event.checksum}}");
        assert_eq!(body["locked_at"], "2026-10-09T17:28:52Z");
        assert_eq!(
            (calls[1].0.as_str(), calls[1].1.as_str()),
            (CLOSE_A, LOCK_A)
        );
        assert_eq!(calls[1].2, json!({ "status": "completed" }));
    }

    /// A non-packet event's id is an EVENT id: it is never fetched as a
    /// Job. The mock holds a Job under that very id whose metadata
    /// would answer the path — fetched, it would match and complete;
    /// read from the payload only, the path finds nothing, and nothing
    /// is completed.
    #[tokio::test]
    async fn a_non_packet_event_is_never_fetched_as_a_job() {
        let impostor = json!({
            "id": LOCK_EVENT,
            "kind": "something-else",
            "status": "closed",
            "metadata": { "period_id": PERIOD },
            "steps": [],
        });
        let (base, puts) = mock_jobs(vec![
            impostor,
            close_a_period(CLOSE_A, LOCK_A, PERIOD, "ready"),
        ])
        .await;
        let mut a = lock_args();
        a.retain(|(k, _)| k != "event_path");
        a.push((
            "event_path".to_string(),
            Value::String("metadata.period_id".into()),
        ));
        let h = JobsCompleteStepMatching::with_client(crate::handlers::common::api_client(), base);
        h.invoke(&a, &lock_ctx(LOCK_EVENT)).await.expect("runs");
        assert!(
            puts.lock().unwrap().is_empty(),
            "the payload has no metadata.period_id, and the event id is not a Job"
        );
    }

    /// Where the triggering identity comes from: a closing packet's
    /// payload `id` first (every rule written before f4cfb793 reads
    /// exactly as it did), else the event's own id, else nothing — the
    /// runner's `unknown` stand-in for an envelope with no id is not an
    /// identity to record as evidence.
    #[test]
    fn the_trigger_is_the_packet_id_then_the_event_id_then_none() {
        assert_eq!(
            trigger(&close_marker(), "evt-close-1"),
            Some(Trigger::Packet(CONVERGE))
        );
        assert_eq!(
            trigger(&lock_marker(), LOCK_EVENT),
            Some(Trigger::Event(LOCK_EVENT))
        );
        assert_eq!(trigger(&lock_marker(), ""), None);
        assert_eq!(trigger(&lock_marker(), MISSING_TRIGGERING_EVENT_ID), None);
        assert_eq!(
            trigger(&json!({ "id": 7 }), LOCK_EVENT),
            Some(Trigger::Event(LOCK_EVENT)),
            "a non-string id names no packet"
        );
    }

    /// `is_unset` semantics: a value a person already wrote on the step
    /// is kept, and the `""` placeholder counts as unset.
    #[test]
    fn render_fills_unset_keys_only_and_substitutes_facts() {
        let payload = close_marker();
        let candidate = post(POST_A, POST_LIVE_A, "hello", "abc123", "ready");
        let facts = Facts {
            triggering_id: CONVERGE,
            payload: &payload,
            value: "abc123",
            candidate: &candidate,
        };
        let template: serde_json::Map<String, serde_json::Value> = serde_json::from_str(
            r#"{"converge": "{event.id}", "site_hash": "{value}", "verdict": "ok", "n": 3,
                "url": "/blog-{candidate.steps.draft.slug}.html",
                "nothing": "{candidate.steps.draft.missing}"}"#,
        )
        .unwrap();
        let existing: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(r#"{"verdict": "a person's word", "converge": ""}"#).unwrap();
        let fields = render(&existing, &template, &facts);
        assert!(
            !fields.contains_key("verdict"),
            "a person's word is not written over — nor re-sent"
        );
        assert_eq!(
            fields["converge"], CONVERGE,
            "the empty placeholder is unset"
        );
        assert_eq!(fields["site_hash"], "abc123");
        assert_eq!(fields["n"], 3, "non-strings are copied as they are");
        assert_eq!(
            fields["url"], "/blog-hello.html",
            "the candidate's own slug"
        );
        assert!(
            !fields.contains_key("nothing"),
            "a placeholder the candidate cannot answer writes nothing, never a half-filled value"
        );
    }

    #[test]
    fn value_on_job_reads_step_metadata_by_slug_and_the_job_otherwise() {
        let job = converge(json!({ "site": { "hash": "abc123" }, "n": 7, "ok": true }));
        assert_eq!(
            value_on_job(&job, &["steps", "run", "site", "hash"]).as_deref(),
            Some("abc123")
        );
        assert_eq!(
            value_on_job(&job, &["steps", "run", "n"]).as_deref(),
            Some("7")
        );
        assert_eq!(
            value_on_job(&job, &["steps", "run", "ok"]).as_deref(),
            Some("true")
        );
        assert_eq!(
            value_on_job(&job, &["steps", "run", "site"]),
            None,
            "an object is not a value"
        );
        assert_eq!(value_on_job(&job, &["steps", "nope", "x"]), None);
        assert_eq!(
            value_on_job(&job, &["metadata", "outcome"]).as_deref(),
            Some("converged"),
            "a path off the steps walks the Job itself"
        );
        assert_eq!(
            value_on_job(&job, &["title"]).as_deref(),
            Some("Converge the cluster")
        );
    }

    #[test]
    fn a_missing_required_arg_is_a_missing_arg_error() {
        let mut a = args();
        a.retain(|(k, _)| k != "match_field");
        let h = JobsCompleteStepMatching::with_client(
            crate::handlers::common::api_client(),
            "http://unused",
        );
        let err = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(h.invoke(&a, &ctx(close_marker())))
            .expect_err("match_field is required");
        assert!(matches!(err, HandlerError::MissingArg(ref a) if a == "match_field"));
    }

    /// The name a rule row invokes, and the cascade table's entry for
    /// it (what the handler EMITS — a step completion — which is what
    /// the rules visualization draws the loop from).
    #[test]
    fn the_handler_is_registered_under_its_name() {
        let h = JobsCompleteStepMatching::with_client(
            crate::handlers::common::api_client(),
            "http://unused",
        );
        assert_eq!(h.name(), "jobs.complete_step_matching");
        assert_eq!(
            crate::cascade::handler_emits()
                .get("jobs.complete_step_matching")
                .cloned(),
            Some(vec!["jobs.step.completed"]),
            "the cascade table knows what this handler emits"
        );
    }

    /// The fixture a tenant's `seeds/rules.toml` would carry — the
    /// shape this tree does NOT ship as a live rule (the rule is the
    /// tenant's, a separate car). It parses as a rule file, validates
    /// through the same function `POST /api/dispatcher/rules/_validate`
    /// calls, and its args evaluate to the strings the handler reads —
    /// the JSON template's quoting inside an expression string literal
    /// inside a TOML literal string is the part worth a witness.
    const RULE_FIXTURE: &str = r#"
[[rule]]
name = "site-goes-live-on-converge"
why = "a converge that records the hash a site packet published makes that packet live"
version = 1
on_event = "jobs.job.closed"
when = "kind = \"maintenance-cluster-converge\" AND outcome = \"converged\""
[[rule.do]]
handler = "jobs.complete_step_matching"
args = { kind = "\"publish-the-landing-page\"", step = "\"live\"", match_step = "\"publish\"", match_field = "\"site_hash\"", event_path = "\"steps.run.site.hash\"", done_metadata = '"{\"converge\": \"{event.id}\", \"site_hash\": \"{value}\"}"', evidence_key = "\"made_live_by\"" }
"#;

    #[test]
    fn a_rule_file_can_reference_the_handler_with_these_args_and_validates() {
        use boss_dispatcher::rules::authoring::validate;
        use boss_dispatcher::rules::expr::NoHelpers;
        use boss_dispatcher::rules::registry::{Registry, match_event, parse_raw};

        let raw = parse_raw(RULE_FIXTURE).expect("the fixture is a rule file");
        assert_eq!(raw.rules.len(), 1);
        validate(&raw.rules[0]).expect("validates as _validate would");

        let reg = Registry::from_raw(raw).expect("loads as the dispatcher would");
        let outcome = match_event(&reg, "jobs.job.closed", &close_marker(), &NoHelpers);
        assert!(outcome.skipped.is_empty(), "{:?}", outcome.skipped);
        let inv = &outcome.matched[0].invocations[0];
        assert_eq!(inv.handler, "jobs.complete_step_matching");
        let expect = args();
        for (k, v) in expect.iter().filter(|(k, _)| k != "done_metadata") {
            assert_eq!(arg(&inv.args, k), Some(v), "arg {k}");
        }
        assert_eq!(
            arg(&inv.args, "done_metadata"),
            Some(&Value::String(
                r#"{"converge": "{event.id}", "site_hash": "{value}"}"#.into()
            )),
            "the template survives three layers of quoting as the JSON the handler parses"
        );
        let template = template_arg(&inv.args, "done_metadata", "site-goes-live-on-converge")
            .expect("and parses as a JSON object");
        assert_eq!(template["converge"], "{event.id}");
    }
}
