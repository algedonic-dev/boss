//! `ops.scheduling.alarm` — a builder or gate pod unschedulable for
//! capacity past its bound on the build node is ONE urgent alarm, raised
//! and cleared by the observations themselves (backlog 2b7c78f8, part 4:
//! "a capacity alarm when a worker or gate is Pending for capacity
//! longer than N minutes").
//!
//! THE GAP. Car 75dc7942 landed the reader, `check-pod-scheduling <node>
//! <minutes>` (infra/forge/pod-scheduling.py): a complete, typed
//! observation of every boss-dev worker and gate pod, with the ones
//! PodScheduled=False/Unschedulable for CPU or memory past the bound as
//! `findings`, and anything it could not prove as `status: unknown` with
//! the scope and stage where proof failed (F1/N1 of its review). Its
//! verb file says it plainly: it "does not file, clear, route or activate
//! any alarm". The item's source check of 2026-11-25 measured the rest:
//! no dispatcher rule ever invoked the verb, so on 2026-11-21's shape —
//! builders exiting 75 after a 300 s scheduler wait, a gate Unschedulable
//! — nothing would have told anyone.
//!
//! THE READER. A clock rule files the read-only check for the forge
//! (`a-capacity-refusal-on-the-build-node-is-read-every-fifteen-minutes`,
//! where the node and the threshold are registry data); this handler
//! reads every such request when it closes and judges its ONE JSON line.
//!
//! WHAT IT DECIDES, per node (pure: [`observation`], [`fence`]):
//! - `findings` non-empty: raise `capacity:<node>` — the pods, their
//!   category, how long each has waited and the scheduler's own message.
//! - an observed run with no findings: clear `capacity:<node>`.
//! - any run that is not a complete observation — the verb's `unknown`
//!   line, a failure, a refusal, an output that is not this request's
//!   observation, or a sample the system of record's clock contradicts:
//!   raise `unknown:<node>`, carrying the observer's own scope and stage.
//!   An unknown NEVER clears `capacity:` (no evidence is not a pass), and
//!   any observed run clears `unknown:`, because the inventory is read
//!   again. So "the node is full" and "we could not see the node" are two
//!   alarms that never stand in for each other.
//!
//! THE CLOCK IS THE SYSTEM OF RECORD'S. The observer's ages are forge
//! wall-clock arithmetic, labelled so by its own output. This handler
//! accepts an observation only when its sample window lies inside the
//! request's own SoR window — admitted at `opened_at`, reported at the
//! `execute` step's `completed_at` — widened by the rule's declared
//! `clock_skew_seconds`; outside it the reading is `unknown` at stage
//! `sor-clock`. Every stamp this handler writes (`last_seen`,
//! `recovered_at`) is the request's `opened_at`, never this process's
//! clock (backlog 2b03a2df).
//!
//! THE FENCE. Two requests can close out of order (a slow read behind a
//! fast one). The stamps above are request admission times, so a reading
//! older than what an open alarm already records — raised by a later
//! request, or told recovered by one — is STALE: it neither clears nor
//! re-raises, and the request's note says which alarm superseded it. A
//! stamp the alarm carries but that does not parse is read as newer:
//! the fence fails closed. The fence is an ordering over the record,
//! not an atomic compare-and-set on the alarm's metadata, which the
//! packet metadata door does not offer.
//!
//! DEDUP AND ROUTING. Raised through `alarm_item::raise`: one open item
//! per key; a standing condition writes nothing per tick, a changed set
//! of waiting pods is appended as a new occurrence (its episode), and a
//! condition back on an item told RECOVERED is a relapse on it. Filed in
//! the telemetry lane, so `an-alarm-item-is-nominated-to-its-owning-seat`
//! nominates its triage to the Algedonic seat, addressed to the platform
//! owner. A clear withdraws through `common::retraction`, the one
//! judgement every machine alarm closes by.
//!
//! IDEMPOTENT. The request carries [`JUDGED`] once read; a redelivery
//! before that note finds the raise already held and the clear already
//! recorded.

use super::alarm_item::{self, Occurrence};
use super::common::{
    RECOVERED_AT, Retraction, api_client, complete_step, get_json, jobs_where, lane_label,
    owner_for_filing, recovery_note, retraction, row_or_refuse, withdrawal_fields, write_json,
};
use super::jobs_complete_linked_step::step_by_slug;
use async_trait::async_trait;
use boss_dispatcher::rules::expr::Value;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext, arg};
use boss_jobs::channels::InputChannel;
use boss_jobs::ops_execution::{Execution, classify};
use chrono::{DateTime, Utc};
use serde_json::{Value as Json, json};
use std::sync::Arc;

const HANDLER: &str = "ops.scheduling.alarm";
/// The verb whose closed requests this handler judges.
pub(crate) const VERB: &str = "check-pod-scheduling";
/// The dedup key every alarm this handler files carries.
pub(crate) const ALARM_KEY: &str = "scheduling_alarm";
/// The note on a judged request.
pub(crate) const JUDGED: &str = "scheduling_judged";
/// The largest skew the rule may declare: a reading that needs more is
/// not a reading of the request it answers.
const MAX_SKEW_SECONDS: i64 = 600;
/// How many waiting pods an alarm names; the count is always whole.
const MAX_LISTED: usize = 5;
/// How much of one scheduler message an alarm copies.
const MESSAGE_BYTES: usize = 240;

/// What one closed request says about its node.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Reading {
    /// A complete observation with pods past the bound.
    Capacity { minutes: u64, findings: Vec<Json> },
    /// A complete observation with none.
    Clear,
    /// Not a complete observation: where it failed, and why.
    Unknown {
        scope: String,
        stage: String,
        error: String,
    },
}

impl Reading {
    fn word(&self) -> &'static str {
        match self {
            Self::Capacity { .. } => "capacity",
            Self::Clear => "clear",
            Self::Unknown { .. } => "unknown",
        }
    }
}

/// A closed request, read.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Observation {
    pub node: String,
    /// The request's admission, as the jobs API stamped it.
    pub opened_at: Option<String>,
    pub reading: Reading,
}

fn unknown(scope: &str, stage: &str, error: impl Into<String>) -> Reading {
    Reading::Unknown {
        scope: scope.into(),
        stage: stage.into(),
        error: alarm_item::clip(&error.into(), 1024),
    }
}

fn instant(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

/// The request's admission stamp: the jobs API's top-level `opened_at`,
/// else the `opened_at` admission writes into its metadata.
fn opened_at(request: &Json) -> Option<String> {
    request
        .get("opened_at")
        .and_then(Json::as_str)
        .or_else(|| {
            request
                .pointer("/metadata/opened_at")
                .and_then(Json::as_str)
        })
        .filter(|s| instant(s).is_some())
        .map(str::to_string)
}

/// The observer's line: the LAST line of the output that is a schema-1
/// JSON object. The runner records both streams merged, and the observer
/// prints exactly one such line, last.
fn observation_line(output: &str) -> Option<Json> {
    output.lines().rev().find_map(|line| {
        let line = line.trim();
        if !line.starts_with('{') {
            return None;
        }
        serde_json::from_str::<Json>(line)
            .ok()
            .filter(|v| v.get("schema") == Some(&json!(1)))
    })
}

fn last_line(output: &str) -> &str {
    output
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("no output recorded")
}

/// The schema-1 observer emits the target Node UID and the resource version
/// of every complete list it read. Without these witnesses, an empty findings
/// array cannot clear capacity and a populated array cannot raise it.
fn missing_inventory_witness(observation: &Json) -> Option<&'static str> {
    [
        "/node_uid",
        "/resource_versions/pods",
        "/resource_versions/jobs",
        "/resource_versions/pvcs",
        "/resource_versions/pvs",
    ]
    .into_iter()
    .find(|path| {
        observation
            .pointer(path)
            .and_then(Json::as_str)
            .is_none_or(|value| value.trim().is_empty())
    })
}

/// PURE: what a closed `check-pod-scheduling` request says. The node and
/// threshold are the request's own args (the runner validated them
/// against the verb's params), and the answer must name both.
pub(crate) fn observation(request: &Json, skew_seconds: i64) -> Observation {
    let args: Vec<&str> = request
        .pointer("/metadata/args")
        .and_then(Json::as_array)
        .map(|a| a.iter().filter_map(Json::as_str).collect())
        .unwrap_or_default();
    let node = args
        .first()
        .filter(|n| {
            !n.is_empty()
                && n.len() <= 63
                && n.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
        .map(|n| n.to_string())
        .unwrap_or_else(|| "unattributed".to_string());
    let opened = opened_at(request);
    let reading = read(request, &args, &node, opened.as_deref(), skew_seconds);
    Observation {
        node,
        opened_at: opened,
        reading,
    }
}

fn read(
    request: &Json,
    args: &[&str],
    node: &str,
    opened: Option<&str>,
    skew_seconds: i64,
) -> Reading {
    let minutes = match args {
        [_, m] => m.parse::<u64>().ok().filter(|m| *m > 0),
        _ => None,
    };
    let Some(minutes) = minutes.filter(|_| node != "unattributed") else {
        return unknown(
            "request",
            "args",
            format!("the request's args {args:?} are not one node and one positive minutes"),
        );
    };
    let execute = step_by_slug(request, super::ops_judge::REPORT_STEP);
    let meta = execute
        .and_then(|s| s.get("metadata"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let output = meta.get("output").and_then(Json::as_str).unwrap_or("");
    let line = observation_line(output);
    match classify(&meta) {
        Execution::Refused { reason } => unknown(
            "runner",
            "refused",
            reason.unwrap_or_else(|| "the runner recorded no reason".into()),
        ),
        Execution::Indeterminate { cause, .. } => unknown("runner", "indeterminate", cause),
        Execution::Failed { exit, timed_out } => match line {
            Some(v) if v["status"] == "unknown" => unknown(
                v.pointer("/unknown/scope")
                    .and_then(Json::as_str)
                    .unwrap_or("unread"),
                v.pointer("/unknown/stage")
                    .and_then(Json::as_str)
                    .unwrap_or("unread"),
                v["error"].as_str().unwrap_or("no error recorded"),
            ),
            _ => unknown(
                "verb",
                if timed_out { "timeout" } else { "failed" },
                format!("exit {exit}: {}", last_line(output)),
            ),
        },
        Execution::Answered { .. } => {
            let Some(v) = line else {
                return unknown("output", "unread", "exit 0 printed no observation line");
            };
            if v["status"] != "observed" {
                return unknown(
                    "output",
                    "contradictory",
                    format!("exit 0 with status {}", v["status"]),
                );
            }
            if v["node"] != json!(node) || v["threshold_minutes"] != json!(minutes) {
                return unknown(
                    "output",
                    "contradictory",
                    format!(
                        "the observation names node {} at {} minutes; the request asked {node} at {minutes}",
                        v["node"], v["threshold_minutes"]
                    ),
                );
            }
            let Some(findings) = v["findings"].as_array() else {
                return unknown(
                    "output",
                    "unread",
                    "the observation carries no findings list",
                );
            };
            if let Some(path) = missing_inventory_witness(&v) {
                return unknown(
                    "output",
                    "inventory-witness",
                    format!("the observation carries no inventory witness at {path}"),
                );
            }
            if let Err(why) = within_sor_window(&v, opened, execute, skew_seconds) {
                return unknown("sample", "sor-clock", why);
            }
            if findings.is_empty() {
                Reading::Clear
            } else {
                Reading::Capacity {
                    minutes,
                    findings: findings.clone(),
                }
            }
        }
    }
}

/// PURE: the observer's forge-clock sample lies inside the request's SoR
/// window, widened by `skew` on each side.
fn within_sor_window(
    v: &Json,
    opened: Option<&str>,
    execute: Option<&Json>,
    skew: i64,
) -> Result<(), String> {
    let from = opened
        .and_then(instant)
        .ok_or("the request's SoR admission stamp is unread")?;
    let to = execute
        .and_then(|s| s.get("completed_at"))
        .and_then(Json::as_str)
        .and_then(instant)
        .ok_or("the execute step's SoR completion stamp is unread")?;
    let sampled = v["sampled_at"]
        .as_str()
        .and_then(instant)
        .ok_or("the observation's sampled_at is unread")?;
    let completed = v["completed_at"]
        .as_str()
        .and_then(instant)
        .ok_or("the observation's completed_at is unread")?;
    let skew = chrono::Duration::seconds(skew);
    if sampled < from - skew || completed > to + skew || completed < sampled {
        return Err(format!(
            "forge sample {sampled}..{completed} is outside the request's SoR window {from}..{to} widened by {}s",
            skew.num_seconds()
        ));
    }
    Ok(())
}

/// What the fence allows against one open alarm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Fence {
    /// The reading is newer than everything the alarm records.
    Current,
    /// The alarm records a reading at or after this one.
    Stale(String),
}

/// PURE: may a reading admitted at `at` act on `alarm`? Every stamp the
/// alarm records (`last_seen`, `recovered_at`) must be strictly older;
/// one that does not parse is read as newer, so the fence fails closed.
pub(crate) fn fence(alarm: &Json, at: Option<&str>) -> Fence {
    let id = alarm["id"]
        .as_str()
        .unwrap_or("an unnamed alarm")
        .to_string();
    let Some(at) = at.and_then(instant) else {
        return Fence::Stale(format!(
            "{id}: this reading has no SoR admission stamp to order it by"
        ));
    };
    for key in [alarm_item::LAST_SEEN, RECOVERED_AT] {
        match alarm.pointer(&format!("/metadata/{key}")) {
            None | Some(Json::Null) => {}
            Some(v) => match v.as_str().and_then(instant) {
                Some(t) if t < at => {}
                _ => return Fence::Stale(format!("{id}: its {key} {v} is not older than {at}")),
            },
        }
    }
    Fence::Current
}

/// PURE: one waiting pod, in a line.
fn finding_line(f: &Json) -> String {
    format!(
        "{} {}/{} unscheduled {}s since {}: {}",
        f["category"].as_str().unwrap_or("pod"),
        f["namespace"].as_str().unwrap_or("?"),
        f["pod"].as_str().unwrap_or("?"),
        f["unscheduled_seconds"],
        f["unscheduled_since"].as_str().unwrap_or("?"),
        alarm_item::clip(f["message"].as_str().unwrap_or("no message"), MESSAGE_BYTES),
    )
}

/// PURE: the waiting pods, named; the count is always whole.
fn findings_text(findings: &[Json]) -> String {
    let mut lines: Vec<String> = findings.iter().take(MAX_LISTED).map(finding_line).collect();
    if findings.len() > MAX_LISTED {
        lines.push(format!("and {} more", findings.len() - MAX_LISTED));
    }
    lines.join("; ")
}

/// PURE: the episode of a capacity occurrence — WHICH pods wait, so a
/// new pod stuck behind the same condition is a new occurrence and the
/// same pods a tick later are not.
fn episode(findings: &[Json]) -> String {
    let mut pods: Vec<&str> = findings.iter().filter_map(|f| f["pod"].as_str()).collect();
    pods.sort_unstable();
    alarm_item::clip(&pods.join(","), 512)
}

pub struct SchedulingAlarm {
    client: boss_core::machine_token::Client,
    base: String,
    owner: Arc<dyn boss_core::platform_owner::PlatformOwner>,
}

impl SchedulingAlarm {
    pub fn new(
        base: impl Into<String>,
        owner: Arc<dyn boss_core::platform_owner::PlatformOwner>,
    ) -> Arc<Self> {
        Arc::new(Self {
            client: api_client(),
            base: base.into(),
            owner,
        })
    }

    fn base(&self) -> &str {
        self.base.trim_end_matches('/')
    }

    /// Raise `key` for this reading, unless an open alarm for it records
    /// a newer one. Returns what was done, in words.
    #[allow(clippy::too_many_arguments)]
    async fn raise(
        &self,
        open: &[Json],
        key: &str,
        obs: &Observation,
        request_id: &str,
        title: String,
        description: String,
        occ: Occurrence,
        rule: &str,
    ) -> Result<String, HandlerError> {
        let item = alarm_item::open_item(open, ALARM_KEY, key);
        if let Some(item) = item
            && let Fence::Stale(why) = fence(item, obs.opened_at.as_deref())
        {
            return Ok(format!("{key}: stale, not raised ({why})"));
        }
        let owner = owner_for_filing(self.owner.as_ref(), rule).await;
        let body = json!({"kind": "backlog-item", "title": title,
            "subject": {"subject_kind": "custom", "id": format!("pod-scheduling-{}", obs.node)},
            "owner_id": owner, "priority": "urgent", "status": "open", "tags": [],
            "metadata": {"input_channel": lane_label(InputChannel::Telemetry), "area": "platform",
                "defect_class": "build-node-capacity", ALARM_KEY: key,
                "scheduling_request": request_id, "description": description, "reporter": HANDLER}});
        let raised = alarm_item::raise(
            &self.client,
            self.base(),
            item,
            body,
            &occ,
            Default::default(),
            rule,
        )
        .await?;
        Ok(format!("{key}: {raised:?}"))
    }

    /// Withdraw the open alarm for `key`, if this reading is newer than
    /// all it records and nobody has been told already.
    async fn clear(
        &self,
        open: &[Json],
        key: &str,
        obs: &Observation,
        request_id: &str,
        rule: &str,
    ) -> Result<Option<String>, HandlerError> {
        let Some(item) = alarm_item::open_item(open, ALARM_KEY, key) else {
            return Ok(None);
        };
        if super::common::told_recovered(item) {
            return Ok(Some(format!("{key}: already told recovered")));
        }
        if let Fence::Stale(why) = fence(item, obs.opened_at.as_deref()) {
            return Ok(Some(format!("{key}: stale, not cleared ({why})")));
        }
        let at = obs.opened_at.as_deref().unwrap_or_default();
        let id = item["id"]
            .as_str()
            .ok_or_else(|| HandlerError::Downstream("alarm id unread".into()))?;
        let evidence = format!(
            "check-pod-scheduling request {request_id}, admitted {at}, observed {} with no builder or gate pod past its bound ({}).",
            obs.node,
            obs.reading.word()
        );
        match retraction(item) {
            Some(Retraction::Complete { step_id, slug }) => {
                complete_step(
                    &self.client,
                    self.base(),
                    id,
                    &step_id,
                    withdrawal_fields(&evidence, HANDLER, at),
                    rule,
                )
                .await?;
                Ok(Some(format!("{key}: withdrawn at {slug} on {id}")))
            }
            Some(Retraction::Annotate { why_open }) => {
                write_json(
                    &self.client,
                    reqwest::Method::PATCH,
                    &format!("{}/api/jobs/{id}/metadata", self.base()),
                    &json!(recovery_note(&evidence, HANDLER, at, &why_open)),
                    rule,
                )
                .await?;
                Ok(Some(format!("{key}: told recovered on {id}")))
            }
            None => Err(HandlerError::Downstream(format!(
                "alarm {id} has no retractable step"
            ))),
        }
    }
}

#[async_trait]
impl Handler for SchedulingAlarm {
    fn name(&self) -> &'static str {
        HANDLER
    }

    async fn invoke(
        &self,
        args: &[(String, Value)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let skew = match arg(args, "clock_skew_seconds") {
            Some(Value::Int(s)) if (0..=MAX_SKEW_SECONDS).contains(s) => *s,
            _ => {
                return Err(HandlerError::Permanent(format!(
                    "{HANDLER} needs clock_skew_seconds in 0..={MAX_SKEW_SECONDS}"
                )));
            }
        };
        let rule = ctx.rule_name.as_str();
        let Some(request_id) = ctx.event_payload.get("id").and_then(Json::as_str) else {
            return Ok(());
        };
        let request = get_json(
            &self.client,
            &format!("{}/api/jobs/{request_id}", self.base()),
            rule,
        )
        .await?;
        let request = row_or_refuse(request, &format!("GET /api/jobs/{request_id}"))
            .map_err(HandlerError::Downstream)?;
        if request["kind"] != "ops-request"
            || request.pointer("/metadata/verb").and_then(Json::as_str) != Some(VERB)
            || request.pointer(&format!("/metadata/{JUDGED}")).is_some()
        {
            return Ok(());
        }
        let obs = observation(&request, skew);
        let open = jobs_where(
            &self.client,
            self.base(),
            &format!("kind=backlog-item&status=open&metadata_has={ALARM_KEY}"),
            rule,
        )
        .await?;
        let capacity = format!("capacity:{}", obs.node);
        let unread = format!("unknown:{}", obs.node);
        let at = obs.opened_at.clone();
        let stamp = |evidence: String, episode: String| match &at {
            Some(at) => Occurrence::new(at, evidence).in_episode(episode),
            None => Occurrence::unstamped(evidence).in_episode(episode),
        };
        let mut acts: Vec<String> = Vec::new();
        match &obs.reading {
            Reading::Capacity { minutes, findings } => {
                let text = findings_text(findings);
                let title = format!(
                    "CAPACITY: {} builder or gate pod(s) unschedulable on {} past {minutes} min",
                    findings.len(),
                    obs.node
                );
                let description = format!(
                    "check-pod-scheduling request {request_id} (admitted {}) observed {} pod(s) PodScheduled=False/Unschedulable for CPU or memory on {} for longer than {minutes} minutes: {text}. The scheduler's message is its aggregate refusal, not a per-node diagnosis; read node-pods {} for what holds the node. This alarm clears itself on the next complete observation with none (backlog 2b7c78f8).",
                    at.as_deref().unwrap_or("unstamped"),
                    findings.len(),
                    obs.node,
                    obs.node
                );
                let occ = stamp(text, episode(findings));
                acts.push(
                    self.raise(
                        &open,
                        &capacity,
                        &obs,
                        request_id,
                        title,
                        description,
                        occ,
                        rule,
                    )
                    .await?,
                );
                acts.extend(self.clear(&open, &unread, &obs, request_id, rule).await?);
            }
            Reading::Clear => {
                acts.extend(self.clear(&open, &capacity, &obs, request_id, rule).await?);
                acts.extend(self.clear(&open, &unread, &obs, request_id, rule).await?);
            }
            Reading::Unknown {
                scope,
                stage,
                error,
            } => {
                let title = format!(
                    "SCHEDULING UNKNOWN on {}: the observation failed at {scope}/{stage}",
                    obs.node
                );
                let description = format!(
                    "check-pod-scheduling request {request_id} (admitted {}) is not a complete observation of {}: scope {scope}, stage {stage}: {error}. An unknown is not healthy and does not clear a capacity alarm; it is not a capacity finding either. The next complete observation clears this alarm (backlog 2b7c78f8, review findings F1/N1 of car 75dc7942).",
                    at.as_deref().unwrap_or("unstamped"),
                    obs.node
                );
                let occ = stamp(
                    format!("{scope}/{stage}: {error}"),
                    format!("{scope}/{stage}"),
                );
                acts.push(
                    self.raise(
                        &open,
                        &unread,
                        &obs,
                        request_id,
                        title,
                        description,
                        occ,
                        rule,
                    )
                    .await?,
                );
            }
        }
        let note = json!({ JUDGED: {"by": HANDLER, "node": obs.node, "opened_at": at,
            "reading": obs.reading.word(), "acts": acts} });
        write_json(
            &self.client,
            reqwest::Method::PATCH,
            &format!("{}/api/jobs/{request_id}/metadata", self.base()),
            &note,
            rule,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json as Body, Router,
        extract::{Path, Query},
        routing::{get, patch, put},
    };
    use std::collections::HashMap;
    use std::sync::Mutex;

    const REQ: &str = "11111111-1111-1111-1111-111111111111";
    const OPENED: &str = "2026-11-27T17:00:00Z";
    const REPORTED: &str = "2026-11-27T17:01:30Z";

    fn finding(pod: &str) -> Json {
        json!({"namespace": "boss-dev", "pod": pod, "category": "gate", "unscheduled_seconds": 900,
            "unscheduled_since": "2026-11-27T16:45:00Z", "capacity_cause": true,
            "message": "0/6 nodes are available: 1 Insufficient cpu, 1 Insufficient memory."})
    }

    fn observed(findings: Vec<Json>) -> String {
        json!({"schema": 1, "status": "observed", "node": "w-1", "threshold_minutes": 10,
            "node_uid": "node-uid",
            "resource_versions": {"pods": "17", "jobs": "18", "pvcs": "19", "pvs": "20"},
            "sampled_at": "2026-11-27T17:00:05Z", "completed_at": "2026-11-27T17:00:09Z",
            "clock_source": "forge-host-wall-clock", "findings": findings, "placed": [],
            "waiting": [], "retained": []})
        .to_string()
    }

    fn request(output: &str, exit: &str, opened: &str) -> Json {
        json!({"id": REQ, "kind": "ops-request", "status": "closed", "opened_at": opened,
            "metadata": {"host": "forge", "verb": VERB, "args": ["w-1", "10"]},
            "steps": [{"id": "s-exec", "spec_slug": "execute", "status": "completed",
                "completed_at": REPORTED,
                "metadata": {"disposition": "answered", "exit_code": exit, "output": output}}]})
    }

    #[test]
    fn findings_past_the_bound_are_capacity_and_none_is_clear() {
        let o = observation(
            &request(&observed(vec![finding("gate-a")]), "0", OPENED),
            60,
        );
        assert_eq!(o.node, "w-1");
        assert_eq!(o.opened_at.as_deref(), Some(OPENED));
        assert!(
            matches!(&o.reading, Reading::Capacity { minutes: 10, findings } if findings.len() == 1)
        );
        let o = observation(&request(&observed(vec![]), "0", OPENED), 60);
        assert_eq!(o.reading, Reading::Clear);
    }

    #[test]
    fn a_successful_exit_without_inventory_witnesses_is_unknown() {
        for findings in [vec![], vec![finding("gate-a")]] {
            let row: Json = serde_json::from_str(&observed(findings)).unwrap();
            for (path, field, replacement) in [
                ("/node_uid", "node_uid", Json::Null),
                ("/resource_versions/pods", "pods", json!(" ")),
                ("/resource_versions/jobs", "jobs", json!(18)),
                ("/resource_versions/pvcs", "pvcs", Json::Null),
                ("/resource_versions/pvs", "pvs", Json::Null),
            ] {
                let mut incomplete = row.clone();
                *incomplete.pointer_mut(path).unwrap() = replacement;
                let result = observation(&request(&incomplete.to_string(), "0", OPENED), 60);
                assert!(
                    matches!(&result.reading, Reading::Unknown { scope, stage, error }
                        if scope == "output" && stage == "inventory-witness" && error.contains(field)),
                    "{path}: {:?}",
                    result.reading
                );
            }
        }
    }

    /// The observer's own unknown (exit 1) keeps ITS scope and stage, so
    /// F1/N1's producer-scope unknown is not read as the node's.
    #[test]
    fn an_unknown_observation_keeps_the_observers_scope_and_stage() {
        let out =
            json!({"schema": 1, "status": "unknown", "error": "node intent is not uniquely pinned",
            "unknown": {"scope": "producer", "stage": "node-intent"}})
            .to_string();
        let o = observation(&request(&out, "1", OPENED), 60);
        assert_eq!(
            o.reading,
            Reading::Unknown {
                scope: "producer".into(),
                stage: "node-intent".into(),
                error: "node intent is not uniquely pinned".into()
            }
        );
        let o = observation(
            &request(
                "check-pod-scheduling: FAILED — jq is unavailable",
                "1",
                OPENED,
            ),
            60,
        );
        assert!(
            matches!(&o.reading, Reading::Unknown { scope, stage, error } if scope == "verb" && stage == "failed" && error.contains("jq is unavailable"))
        );
    }

    #[test]
    fn an_answer_that_is_not_this_requests_observation_is_unknown() {
        for (out, stage) in [
            ("no json here".to_string(), "unread"),
            (
                observed(vec![]).replace("\"w-1\"", "\"w-2\""),
                "contradictory",
            ),
            (
                observed(vec![]).replace("\"observed\"", "\"unknown\""),
                "contradictory",
            ),
        ] {
            let o = observation(&request(&out, "0", OPENED), 60);
            assert!(
                matches!(&o.reading, Reading::Unknown { scope, stage: s, .. } if scope == "output" && s == stage),
                "{out}: {:?}",
                o.reading
            );
        }
        let mut r = request(&observed(vec![]), "0", OPENED);
        r["metadata"]["args"] = json!(["w-1"]);
        assert!(
            matches!(observation(&r, 60).reading, Reading::Unknown { scope, .. } if scope == "request")
        );
    }

    /// The forge's sample must fall inside the SoR's own window for the
    /// request: a sample before admission is not this request's reading.
    #[test]
    fn a_sample_the_sor_clock_contradicts_is_unknown() {
        let early = observation(&request(&observed(vec![]), "0", "2026-11-27T17:05:00Z"), 60);
        assert!(
            matches!(&early.reading, Reading::Unknown { scope, stage, .. } if scope == "sample" && stage == "sor-clock"),
            "{:?}",
            early.reading
        );
        let skewed = observation(&request(&observed(vec![]), "0", "2026-11-27T17:00:30Z"), 60);
        assert_eq!(skewed.reading, Reading::Clear, "inside the declared skew");
        let mut r = request(&observed(vec![]), "0", OPENED);
        r.as_object_mut().unwrap().remove("opened_at");
        assert!(
            matches!(observation(&r, 60).reading, Reading::Unknown { stage, .. } if stage == "sor-clock")
        );
    }

    #[test]
    fn a_runner_refusal_is_unknown_never_clear() {
        let mut r = request("", "0", OPENED);
        r["steps"][0]["metadata"] =
            json!({"disposition": "refused", "reason": "verb not allowlisted"});
        assert!(
            matches!(observation(&r, 60).reading, Reading::Unknown { scope, stage, error } if scope == "runner" && stage == "refused" && error.contains("allowlisted"))
        );
    }

    #[test]
    fn the_fence_refuses_a_reading_not_newer_than_the_alarm() {
        let alarm = |k: &str, v: &str| json!({"id": "a-1", "metadata": {k: v}});
        assert_eq!(
            fence(&alarm("last_seen", "2026-11-27T16:45:00Z"), Some(OPENED)),
            Fence::Current
        );
        assert!(matches!(
            fence(&alarm("last_seen", "2026-11-27T17:15:00Z"), Some(OPENED)),
            Fence::Stale(_)
        ));
        assert!(matches!(
            fence(&alarm("last_seen", OPENED), Some(OPENED)),
            Fence::Stale(_)
        ));
        assert!(matches!(
            fence(&alarm(RECOVERED_AT, "2026-11-27T17:15:00Z"), Some(OPENED)),
            Fence::Stale(_)
        ));
        assert!(matches!(
            fence(&alarm("last_seen", "not a time"), Some(OPENED)),
            Fence::Stale(_)
        ));
        assert!(matches!(
            fence(&alarm("last_seen", "2026-11-27T16:45:00Z"), None),
            Fence::Stale(_)
        ));
    }

    #[test]
    fn an_alarm_names_at_most_five_pods_and_the_whole_count() {
        let many: Vec<Json> = (0..7).map(|i| finding(&format!("gate-{i}"))).collect();
        let text = findings_text(&many);
        assert!(text.contains("gate boss-dev/gate-4 unscheduled 900s"));
        assert!(!text.contains("gate-5"));
        assert!(text.ends_with("and 2 more"));
        assert_eq!(
            episode(&[finding("b"), finding("a")]),
            "a,b",
            "the episode is the sorted set of waiting pods"
        );
    }

    // ---- the handler against a stand-in jobs API ----

    #[derive(Default)]
    struct Store {
        jobs: HashMap<String, Json>,
        writes: Vec<(String, String, Json)>,
    }
    type Shared = Arc<Mutex<Store>>;

    async fn stand_in(jobs: Vec<Json>) -> (String, Shared) {
        let store: Shared = Arc::new(Mutex::new(Store {
            jobs: jobs
                .into_iter()
                .map(|j| (j["id"].as_str().unwrap().to_string(), j))
                .collect(),
            writes: vec![],
        }));
        async fn one(
            axum::extract::State(s): axum::extract::State<Shared>,
            Path(id): Path<String>,
        ) -> Result<Body<Json>, axum::http::StatusCode> {
            s.lock()
                .unwrap()
                .jobs
                .get(&id)
                .cloned()
                .map(Body)
                .ok_or(axum::http::StatusCode::NOT_FOUND)
        }
        async fn list(
            axum::extract::State(s): axum::extract::State<Shared>,
            Query(q): Query<HashMap<String, String>>,
        ) -> Body<Json> {
            let rows: Vec<Json> = s
                .lock()
                .unwrap()
                .jobs
                .values()
                .filter(|j| {
                    q.get("kind").is_none_or(|k| j["kind"] == json!(k))
                        && q.get("status").is_none_or(|v| j["status"] == json!(v))
                        && q.get("metadata_has")
                            .is_none_or(|k| j["metadata"].get(k).is_some())
                })
                .cloned()
                .collect();
            Body(json!({"data": rows, "total": rows.len()}))
        }
        async fn create(
            axum::extract::State(s): axum::extract::State<Shared>,
            Body(body): Body<Json>,
        ) -> (axum::http::StatusCode, Body<Json>) {
            let mut s = s.lock().unwrap();
            s.writes
                .push(("POST".into(), "/api/jobs".into(), body.clone()));
            let id = format!("a0000000-0000-0000-0000-{:012}", s.jobs.len());
            let mut row = body;
            row["id"] = json!(id);
            row["steps"] =
                json!([{"id": format!("{id}-triage"), "spec_slug": "triage", "status": "ready"}]);
            s.jobs.insert(id.clone(), row);
            (axum::http::StatusCode::CREATED, Body(json!({"id": id})))
        }
        async fn merge(
            axum::extract::State(s): axum::extract::State<Shared>,
            Path(id): Path<String>,
            Body(body): Body<Json>,
        ) -> axum::http::StatusCode {
            let mut s = s.lock().unwrap();
            s.writes.push((
                "PATCH".into(),
                format!("/api/jobs/{id}/metadata"),
                body.clone(),
            ));
            if let Some(m) = s
                .jobs
                .get_mut(&id)
                .and_then(|j| j["metadata"].as_object_mut())
            {
                for (k, v) in body.as_object().unwrap() {
                    if v.is_null() {
                        m.remove(k);
                    } else {
                        m.insert(k.clone(), v.clone());
                    }
                }
            }
            axum::http::StatusCode::NO_CONTENT
        }
        async fn step_merge(
            axum::extract::State(s): axum::extract::State<Shared>,
            Path((id, sid)): Path<(String, String)>,
            Body(body): Body<Json>,
        ) -> axum::http::StatusCode {
            s.lock().unwrap().writes.push((
                "PATCH".into(),
                format!("/api/jobs/{id}/steps/{sid}/metadata"),
                body,
            ));
            axum::http::StatusCode::NO_CONTENT
        }
        async fn step_put(
            axum::extract::State(s): axum::extract::State<Shared>,
            Path((id, sid)): Path<(String, String)>,
            Body(body): Body<Json>,
        ) -> axum::http::StatusCode {
            let mut s = s.lock().unwrap();
            s.writes
                .push(("PUT".into(), format!("/api/jobs/{id}/steps/{sid}"), body));
            if let Some(j) = s.jobs.get_mut(&id) {
                j["status"] = json!("closed");
            }
            axum::http::StatusCode::NO_CONTENT
        }
        let app = Router::new()
            .route("/api/jobs/{id}", get(one))
            .route("/api/jobs", get(list).post(create))
            .route("/api/jobs/{id}/metadata", patch(merge))
            .route("/api/jobs/{id}/steps/{sid}/metadata", patch(step_merge))
            .route("/api/jobs/{id}/steps/{sid}", put(step_put))
            .with_state(store.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}"), store)
    }

    fn handler(base: String) -> Arc<SchedulingAlarm> {
        Arc::new(SchedulingAlarm {
            client: api_client(),
            base,
            owner: Arc::new(boss_core::platform_owner::Fixed("emp-owner".into())),
        })
    }

    fn rule_args() -> Vec<(String, Value)> {
        vec![("clock_skew_seconds".into(), Value::Int(60))]
    }

    fn ctx(id: &str) -> InvocationContext {
        InvocationContext {
            event_timestamp: None,
            rule_name: "a-capacity-refusal-on-the-build-node-is-alarmed".into(),
            triggering_event_id: format!("evt-{id}"),
            triggering_topic: "jobs.job.closed".into(),
            event_payload: json!({"id": id, "kind": "ops-request", "outcome": "answered"}),
        }
    }

    fn with_id(mut r: Json, id: &str) -> Json {
        r["id"] = json!(id);
        r
    }

    fn alarms(s: &Shared) -> Vec<Json> {
        s.lock()
            .unwrap()
            .jobs
            .values()
            .filter(|j| j["kind"] == "backlog-item")
            .cloned()
            .collect()
    }

    /// The whole loop: a refusal past the bound files ONE urgent
    /// telemetry alarm; the same pods a tick later write nothing to it;
    /// an OLDER observation that closes late does not clear it; the next
    /// clean observation withdraws it at triage with the SoR stamp.
    #[tokio::test]
    async fn raise_hold_fence_and_clear() {
        let first = with_id(
            request(&observed(vec![finding("gate-a")]), "0", OPENED),
            "r-1",
        );
        let mut second = with_id(
            request(
                &observed(vec![finding("gate-a")]),
                "0",
                "2026-11-27T17:00:04Z",
            ),
            "r-2",
        );
        second["steps"][0]["completed_at"] = json!("2026-11-27T17:01:40Z");
        let stale = with_id(
            request(&observed(vec![]), "0", "2026-11-27T16:59:00Z"),
            "r-0",
        );
        let mut clean = with_id(
            request(&observed(vec![]), "0", "2026-11-27T17:00:05Z"),
            "r-3",
        );
        clean["steps"][0]["completed_at"] = json!("2026-11-27T17:01:50Z");
        let (base, store) = stand_in(vec![first, second, stale, clean]).await;
        let h = handler(base);

        h.invoke(&rule_args(), &ctx("r-1")).await.unwrap();
        let filed = alarms(&store);
        assert_eq!(filed.len(), 1, "one alarm: {filed:?}");
        let a = &filed[0];
        assert_eq!(a["priority"], "urgent");
        assert_eq!(a["metadata"][ALARM_KEY], "capacity:w-1");
        assert_eq!(a["metadata"]["input_channel"], "telemetry/monitoring");
        assert_eq!(a["metadata"][alarm_item::LAST_SEEN], OPENED);
        assert!(
            a["title"]
                .as_str()
                .unwrap()
                .starts_with("CAPACITY: 1 builder or gate pod(s) unschedulable on w-1 past 10 min")
        );
        let alarm_id = a["id"].as_str().unwrap().to_string();

        let before = store.lock().unwrap().writes.len();
        h.invoke(&rule_args(), &ctx("r-2")).await.unwrap();
        let writes: Vec<_> = store.lock().unwrap().writes[before..].to_vec();
        assert!(
            writes.iter().all(|(_, p, _)| !p.contains(&alarm_id)),
            "the same pods a tick later write nothing to the alarm: {writes:?}"
        );

        h.invoke(&rule_args(), &ctx("r-0")).await.unwrap();
        let note = store.lock().unwrap().jobs["r-0"]["metadata"][JUDGED].clone();
        assert_eq!(note["reading"], "clear");
        assert!(
            note["acts"][0]
                .as_str()
                .unwrap()
                .contains("stale, not cleared"),
            "{note}"
        );
        assert_eq!(store.lock().unwrap().jobs[&alarm_id]["status"], "open");

        h.invoke(&rule_args(), &ctx("r-3")).await.unwrap();
        let s = store.lock().unwrap();
        let merged = s
            .writes
            .iter()
            .find(|(_, p, _)| {
                p == &format!("/api/jobs/{alarm_id}/steps/{alarm_id}-triage/metadata")
            })
            .expect("the clear withdraws at triage");
        assert_eq!(merged.2["disposition"], "stale");
        assert_eq!(merged.2[RECOVERED_AT], "2026-11-27T17:00:05Z");
        assert_eq!(s.jobs[&alarm_id]["status"], "closed");
        assert_eq!(s.jobs["r-3"]["metadata"][JUDGED]["reading"], "clear");
    }

    /// An unknown never clears capacity, and is its own alarm; a later
    /// complete observation clears the unknown one.
    #[tokio::test]
    async fn an_unknown_is_its_own_alarm_and_never_clears_capacity() {
        let unknown_out =
            json!({"schema": 1, "status": "unknown", "error": "pods could not be read",
            "unknown": {"scope": "inventory", "stage": "pods"}})
            .to_string();
        let capacity = with_id(
            request(&observed(vec![finding("gate-a")]), "0", OPENED),
            "r-1",
        );
        let blind = with_id(request(&unknown_out, "1", "2026-11-27T17:00:04Z"), "r-2");
        let mut seen = with_id(
            request(
                &observed(vec![finding("gate-a")]),
                "0",
                "2026-11-27T17:00:05Z",
            ),
            "r-3",
        );
        seen["steps"][0]["completed_at"] = json!("2026-11-27T17:01:50Z");
        let (base, store) = stand_in(vec![capacity, blind, seen]).await;
        let h = handler(base);
        h.invoke(&rule_args(), &ctx("r-1")).await.unwrap();
        h.invoke(&rule_args(), &ctx("r-2")).await.unwrap();
        let open: Vec<Json> = alarms(&store)
            .into_iter()
            .filter(|a| a["status"] == "open")
            .collect();
        let keys: Vec<&str> = open
            .iter()
            .map(|a| a["metadata"][ALARM_KEY].as_str().unwrap())
            .collect();
        assert_eq!(open.len(), 2, "{keys:?}");
        assert!(keys.contains(&"capacity:w-1") && keys.contains(&"unknown:w-1"));
        let blind_alarm = open
            .iter()
            .find(|a| a["metadata"][ALARM_KEY] == "unknown:w-1")
            .unwrap();
        assert!(
            blind_alarm["title"]
                .as_str()
                .unwrap()
                .contains("failed at inventory/pods")
        );
        h.invoke(&rule_args(), &ctx("r-3")).await.unwrap();
        let still: Vec<String> = alarms(&store)
            .into_iter()
            .filter(|a| a["status"] == "open")
            .map(|a| a["metadata"][ALARM_KEY].as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            still,
            vec!["capacity:w-1".to_string()],
            "a complete observation clears unknown and keeps capacity"
        );
    }

    #[tokio::test]
    async fn another_verb_or_a_judged_request_is_not_read() {
        let mut other = with_id(request(&observed(vec![finding("g")]), "0", OPENED), "r-1");
        other["metadata"]["verb"] = json!("node-pods");
        let mut judged = with_id(request(&observed(vec![finding("g")]), "0", OPENED), "r-2");
        judged["metadata"][JUDGED] = json!({"reading": "capacity"});
        let (base, store) = stand_in(vec![other, judged]).await;
        let h = handler(base);
        h.invoke(&rule_args(), &ctx("r-1")).await.unwrap();
        h.invoke(&rule_args(), &ctx("r-2")).await.unwrap();
        assert!(store.lock().unwrap().writes.is_empty());
    }

    #[tokio::test]
    async fn a_skew_outside_its_bound_is_permanent() {
        let (base, _) = stand_in(vec![]).await;
        let err = handler(base)
            .invoke(
                &[("clock_skew_seconds".into(), Value::Int(3600))],
                &ctx("r-1"),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, HandlerError::Permanent(_)));
    }
}
