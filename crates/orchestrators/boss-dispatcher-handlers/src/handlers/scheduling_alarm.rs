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
//! - a pod in `waiting` past its bound whose cause is NOT CPU or memory
//!   (affinity, volume, taint): raise `placement:<node>`, its own alarm
//!   with its own cause, never in the capacity count; an observed run
//!   with none clears it (design e3305085, backlog 9087ed28).
//! - any run that is not a complete observation — the verb's `unknown`
//!   line, a failure, a refusal, an output that is not this request's
//!   observation, or a sample the system of record's clock contradicts:
//!   raise `unknown:<node>`, carrying the observer's own scope and stage.
//!   An unknown NEVER clears `capacity:` (no evidence is not a pass), and
//!   any observed run clears `unknown:`, because the inventory is read
//!   again. So "the node is full" and "we could not see the node" are two
//!   alarms that never stand in for each other.
//!
//! Every alarm names the request it read and the sha256 of the
//! observation line it judged (its bytes without the surrounding
//! whitespace), so the raw evidence is found by id and checked by hash.
//!
//! WHAT IT CANNOT SEE. The read is a sample every fifteen minutes. A
//! gate waits until it is placed, so a gate past its bound is always
//! read. A builder's pod is retired by dev-build after 300 s, so it is
//! read only when a sample falls inside its wait, past the observer's
//! `WORKER_BOUND_SECONDS` (backlog 43b9e416). A builder refused at
//! BOSS's own resource-claim layer never has a pod and is never here.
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
//! THE FENCE. Two requests can close out of order, and the dispatcher
//! runs firings concurrently, so two readings of different generations
//! can be judged at once. A reading's generation is its request's
//! admission stamp and id ([`GENERATION`]). Every reading that acts on an
//! open alarm — a standing condition included — first records its
//! generation on the alarm, through the jobs API's conditional door, and
//! only while the alarm's stamps still read as it judged them; one that
//! loses reads the alarm again and judges again ([`ATTEMPTS`] times).
//! A reading older than any stamp the alarm or its steps record is
//! STALE: it neither clears nor re-raises, and the request's note says
//! which alarm superseded it. A stamp that does not parse is read as
//! newer: the fence fails closed.
//!
//! A withdrawal closes the alarm on a STEP, which that door does not
//! judge, so the generation is written on the step too: the clear merges
//! its withdrawal and completes the step only while the step still holds
//! the generation it read, and a raise writes its own there, taking back
//! a withdrawal not yet completed. Whichever lands second is refused and
//! judges again; a raise that finds its alarm closed under it files a
//! new one, unless the closed alarm records a newer reading. FILING is
//! the one write with nothing to compare: the create door has no
//! precondition, so two first readings can file twice and the next
//! clean observations withdraw both (backlog a8151276).
//!
//! DEDUP AND ROUTING. Raised through `alarm_item::raise`: one open item
//! per key; a standing condition appends nothing per tick (it only
//! advances the generation and its evidence id and hash), a changed set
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
    Judged, RECOVERED_AT, Retraction, api_client, get_json, jobs_where, lane_label,
    merge_while_unchanged, owner_for_filing, recovery_note, retraction, row_or_refuse,
    step_completion_writes, withdrawal_fields, write_json, write_json_expecting,
};
use super::jobs_complete_linked_step::step_by_slug;
use async_trait::async_trait;
use boss_dispatcher::rules::expr::Value;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext, arg};
use boss_jobs::channels::InputChannel;
use boss_jobs::ops_execution::{Execution, classify};
use chrono::{DateTime, Utc};
use rsa::sha2::{Digest, Sha256};
use serde_json::{Map, Value as Json, json};
use std::sync::Arc;

const HANDLER: &str = "ops.scheduling.alarm";
/// The verb whose closed requests this handler judges.
pub(crate) const VERB: &str = "check-pod-scheduling";
/// The dedup key every alarm this handler files carries.
pub(crate) const ALARM_KEY: &str = "scheduling_alarm";
/// The note on a judged request.
pub(crate) const JUDGED: &str = "scheduling_judged";
/// The newest reading that acted on an alarm, `<opened_at> <request id>`:
/// on the alarm, and on the step a clear would complete.
pub(crate) const GENERATION: &str = "scheduling_generation";
/// The keys a write on an alarm is judged by: every one a reading's
/// generation could have moved, on a build that writes [`GENERATION`] or
/// on one that predates it.
const STAMPS: [&str; 3] = [GENERATION, alarm_item::LAST_SEEN, RECOVERED_AT];
/// The sha256 of the observation line the newest acting reading judged.
const SHA256: &str = "observation_sha256";
/// How often a reading that lost its alarm to another one reads again
/// before the firing is redelivered.
const ATTEMPTS: usize = 5;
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
    /// A complete observation: the pods past their bound for CPU or
    /// memory, and those past it for any other cause. Both empty is clear.
    Observed {
        capacity: Vec<Json>,
        placement: Vec<Json>,
    },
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
            Self::Observed {
                capacity,
                placement,
            } => match (capacity.is_empty(), placement.is_empty()) {
                (true, true) => "clear",
                (false, true) => "capacity",
                (true, false) => "placement",
                (false, false) => "capacity+placement",
            },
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
    /// The observation line the reading came from, when there was one.
    pub sha256: Option<String>,
    pub reading: Reading,
}

impl Observation {
    /// The saved evidence, by id and hash.
    fn evidence(&self, request_id: &str) -> String {
        format!(
            "request {request_id}, observation sha256 {}",
            self.sha256
                .as_deref()
                .unwrap_or("none (no observation line)")
        )
    }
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
/// JSON object, with its text. The runner records both streams merged,
/// and the observer prints exactly one such line, last.
fn observation_line(output: &str) -> Option<(&str, Json)> {
    output.lines().rev().find_map(|line| {
        let line = line.trim();
        if !line.starts_with('{') {
            return None;
        }
        serde_json::from_str::<Json>(line)
            .ok()
            .filter(|v| v.get("schema") == Some(&json!(1)))
            .map(|v| (line, v))
    })
}

fn output_of(request: &Json) -> &str {
    step_by_slug(request, super::ops_judge::REPORT_STEP)
        .and_then(|s| s.pointer("/metadata/output"))
        .and_then(Json::as_str)
        .unwrap_or("")
}

/// PURE: the waits past their bound whose cause is not CPU or memory —
/// `findings` holds the others. The bound is the wait's own
/// `bound_seconds`, or the request's minutes from an observer that
/// predates it. An entry that cannot be judged is an error, never none.
fn placement_waits(observation: &Json, minutes: u64) -> Result<Vec<Json>, String> {
    let waiting = observation["waiting"]
        .as_array()
        .ok_or("the observation carries no waiting list")?;
    let mut past = Vec::new();
    for wait in waiting {
        let (Some(capacity), Some(seconds)) = (
            wait["capacity_cause"].as_bool(),
            wait["unscheduled_seconds"].as_u64(),
        ) else {
            return Err("a waiting pod carries no readable cause or age".into());
        };
        let bound = wait["bound_seconds"]
            .as_u64()
            .unwrap_or(minutes.saturating_mul(60));
        if !capacity && seconds > bound {
            past.push(wait.clone());
        }
    }
    Ok(past)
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
    let sha256 = observation_line(output_of(request)).map(|(line, _)| {
        Sha256::digest(line.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    });
    Observation {
        node,
        opened_at: opened,
        sha256,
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
    let output = output_of(request);
    let line = observation_line(output).map(|(_, v)| v);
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
            match placement_waits(&v, minutes) {
                Ok(placement) => Reading::Observed {
                    capacity: findings.clone(),
                    placement,
                },
                Err(why) => unknown("output", "unread", why),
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

/// PURE: this reading's [`GENERATION`], when the SoR stamped its request.
fn generation(at: Option<&str>, request: &str) -> Option<String> {
    at.map(|at| format!("{at} {request}"))
}

/// PURE: may a reading admitted at `at` by `request` act on `alarm`?
/// Every stamp the alarm records (`last_seen`, `recovered_at`, the
/// generation on it and on each of its steps) must be strictly older, or
/// this reading's own from a delivery that did not finish; one that does
/// not parse is read as newer, so the fence fails closed.
pub(crate) fn fence(alarm: &Json, at: Option<&str>, request: &str) -> Fence {
    let id = alarm["id"]
        .as_str()
        .unwrap_or("an unnamed alarm")
        .to_string();
    let Some(now) = at.and_then(instant) else {
        return Fence::Stale(format!(
            "{id}: this reading has no SoR admission stamp to order it by"
        ));
    };
    let mine = generation(at, request);
    let is_mine = |v: &Json| v.as_str().is_some() && v.as_str() == mine.as_deref();
    let resumed = is_mine(&alarm["metadata"][GENERATION]);
    let steps = alarm["steps"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let stamps = [alarm_item::LAST_SEEN, RECOVERED_AT]
        .iter()
        .map(|key| (*key, &alarm["metadata"][*key], resumed))
        .chain(
            std::iter::once(&alarm["metadata"][GENERATION])
                .chain(steps.iter().map(|s| &s["metadata"][GENERATION]))
                .map(|v| (GENERATION, v, is_mine(v))),
        );
    for (key, value, own) in stamps {
        if value.is_null() {
            continue;
        }
        let stamped = value
            .as_str()
            .and_then(|s| instant(s.split(' ').next().unwrap_or(s)));
        match stamped {
            Some(t) if t < now || (own && t == now) => {}
            _ => return Fence::Stale(format!("{id}: its {key} {value} is not older than {now}")),
        }
    }
    Fence::Current
}

/// PURE: the open steps a raise must write its generation on — the one a
/// clear would complete, and any a clear already wrote to.
fn fenced_steps(alarm: &Json) -> Vec<&Json> {
    let target = match retraction(alarm) {
        Some(Retraction::Complete { step_id, .. }) => Some(step_id),
        _ => None,
    };
    alarm["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| !matches!(s["status"].as_str(), Some("completed" | "skipped")))
        .filter(|s| s["id"].as_str() == target.as_deref() || !s["metadata"][GENERATION].is_null())
        .collect()
}

/// PURE: one waiting pod, in a line.
fn finding_line(f: &Json) -> String {
    format!(
        "{} {}/{} unscheduled {}s since {} (bound {}s): {}",
        f["category"].as_str().unwrap_or("pod"),
        f["namespace"].as_str().unwrap_or("?"),
        f["pod"].as_str().unwrap_or("?"),
        f["unscheduled_seconds"],
        f["unscheduled_since"].as_str().unwrap_or("?"),
        f["bound_seconds"]
            .as_u64()
            .map_or("unread".into(), |b| b.to_string()),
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

    async fn open_alarms(&self, rule: &str) -> Result<Vec<Json>, HandlerError> {
        jobs_where(
            &self.client,
            self.base(),
            &format!("kind=backlog-item&status=open&metadata_has={ALARM_KEY}"),
            rule,
        )
        .await
    }

    async fn alarm(&self, id: &str, rule: &str) -> Result<Json, HandlerError> {
        let row = get_json(
            &self.client,
            &format!("{}/api/jobs/{id}", self.base()),
            rule,
        )
        .await?;
        row_or_refuse(row, &format!("GET /api/jobs/{id}")).map_err(HandlerError::Downstream)
    }

    /// Bring the alarm for `turn.key` to what this reading says, judging
    /// again whenever another reading moved it first. `None` when there
    /// was nothing to do.
    async fn settle(
        &self,
        open: &[Json],
        turn: &Turn<'_>,
        raised: Option<Raise>,
    ) -> Result<Option<String>, HandlerError> {
        let mut rows = open.to_vec();
        let mut lost: Option<String> = None;
        for _ in 0..ATTEMPTS {
            let item = alarm_item::open_item(&rows, ALARM_KEY, turn.key);
            let attempt = match &raised {
                Some(raised) => self.raise(item, lost.as_deref(), turn, raised).await?,
                None => self.clear(item, turn).await?,
            };
            match attempt {
                Attempt::Done(act) => return Ok(act.map(|act| format!("{}: {act}", turn.key))),
                Attempt::Moved => {
                    lost = item.and_then(|i| i["id"].as_str()).map(str::to_string);
                    rows = self.open_alarms(turn.rule).await?;
                }
            }
        }
        Err(HandlerError::Downstream(format!(
            "{}: other readings moved the alarm {ATTEMPTS} times while this one judged it; redeliver",
            turn.key
        )))
    }

    /// Raise for this reading, unless the alarm records a newer one.
    /// `lost` is the alarm an earlier attempt judged, when it moved.
    async fn raise(
        &self,
        item: Option<&Json>,
        lost: Option<&str>,
        turn: &Turn<'_>,
        raised: &Raise,
    ) -> Result<Attempt, HandlerError> {
        let Turn {
            obs, request, rule, ..
        } = *turn;
        let stale = |alarm: &Json| match fence(alarm, obs.opened_at.as_deref(), request) {
            Fence::Stale(why) => Some(Attempt::Done(Some(format!("stale, not raised ({why})")))),
            Fence::Current => None,
        };
        let generation = generation(obs.opened_at.as_deref(), request);
        let refresh = Map::from_iter(
            [
                (GENERATION, generation.clone()),
                (SHA256, obs.sha256.clone()),
                ("scheduling_request", Some(request.to_string())),
            ]
            .into_iter()
            .filter_map(|(k, v)| Some((k.to_string(), Json::String(v?)))),
        );
        let owner = owner_for_filing(self.owner.as_ref(), rule).await;
        let mut body = json!({"kind": "backlog-item", "title": raised.title,
            "subject": {"subject_kind": "custom", "id": format!("pod-scheduling-{}", obs.node)},
            "owner_id": owner, "priority": "critical", "status": "open", "tags": [],
            "metadata": {"input_channel": lane_label(InputChannel::Telemetry), "area": "platform",
                "defect_class": raised.defect_class, ALARM_KEY: turn.key,
                "description": raised.description, "reporter": HANDLER}});
        for (k, v) in &refresh {
            body["metadata"][k.as_str()] = v.clone();
        }
        let Some(item) = item else {
            // The alarm this reading was about to write closed under it:
            // one a newer reading withdrew is not filed again.
            if let Some(id) = lost
                && let Some(done) = stale(&self.alarm(id, rule).await?)
            {
                return Ok(done);
            }
            let done = alarm_item::raise(
                &self.client,
                self.base(),
                None,
                body,
                &raised.occ,
                Map::new(),
                rule,
            )
            .await?;
            return Ok(Attempt::Done(Some(format!("{done:?}"))));
        };
        if let Some(done) = stale(item) {
            return Ok(done);
        }
        let Some(done) = alarm_item::raise_judged(
            &self.client,
            self.base(),
            item,
            &STAMPS,
            body,
            &raised.occ,
            refresh,
            rule,
        )
        .await?
        else {
            return Ok(Attempt::Moved);
        };
        for step in fenced_steps(item) {
            let mut patch = Map::from_iter([(GENERATION.to_string(), json!(generation))]);
            if step["metadata"]["cleared_by"] == HANDLER {
                let taken_back = withdrawal_fields("", HANDLER, "");
                patch.extend(taken_back.into_iter().map(|(k, _)| (k, Json::Null)));
            }
            if self.merge_step(item, step, patch, rule).await? == Judged::Moved {
                return Ok(Attempt::Moved);
            }
        }
        Ok(Attempt::Done(Some(format!("{done:?}"))))
    }

    /// Merge `patch` into an open alarm's step while it still holds the
    /// generation it was read with. A step or alarm closed meanwhile is
    /// the same lost race as a moved generation.
    async fn merge_step(
        &self,
        item: &Json,
        step: &Json,
        patch: Map<String, Json>,
        rule: &str,
    ) -> Result<Judged, HandlerError> {
        let (Some(id), Some(sid)) = (item["id"].as_str(), step["id"].as_str()) else {
            return Err(HandlerError::Downstream(
                "alarm or step id unread; step not written".into(),
            ));
        };
        let expect =
            Map::from_iter([(GENERATION.to_string(), step["metadata"][GENERATION].clone())]);
        let landed = write_json_expecting(
            &self.client,
            reqwest::Method::PATCH,
            &format!("{}/api/jobs/{id}/steps/{sid}/metadata", self.base()),
            &Json::Object(patch),
            &expect,
            rule,
        )
        .await;
        match landed {
            Err(error) => {
                let now = self.alarm(id, rule).await?;
                let step = now["steps"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|s| s["id"] == sid);
                let closed = now["status"] != "open"
                    || step.is_some_and(|s| {
                        matches!(s["status"].as_str(), Some("completed" | "skipped"))
                    });
                if closed {
                    Ok(Judged::Moved)
                } else {
                    Err(error)
                }
            }
            landed => landed,
        }
    }

    /// Withdraw the open alarm, if this reading is newer than all it
    /// records and nobody has been told already.
    async fn clear(&self, item: Option<&Json>, turn: &Turn<'_>) -> Result<Attempt, HandlerError> {
        let Turn {
            obs, request, rule, ..
        } = *turn;
        let done = |act: String| Ok(Attempt::Done(Some(act)));
        let Some(item) = item else {
            return Ok(Attempt::Done(None));
        };
        if super::common::told_recovered(item) {
            return done("already told recovered".into());
        }
        if let Fence::Stale(why) = fence(item, obs.opened_at.as_deref(), request) {
            return done(format!("stale, not cleared ({why})"));
        }
        let at = obs.opened_at.as_deref().unwrap_or_default();
        let id = item["id"]
            .as_str()
            .ok_or_else(|| HandlerError::Downstream("alarm id unread".into()))?;
        let mine = json!(generation(Some(at), request));
        let evidence = format!(
            "check-pod-scheduling {}, admitted {at}, observed {}: {} ({}).",
            obs.evidence(request),
            obs.node,
            turn.gone,
            obs.reading.word()
        );
        let mut claim = Map::from_iter([(GENERATION.to_string(), mine.clone())]);
        let target = match retraction(item) {
            Some(Retraction::Annotate { why_open }) => {
                claim.extend(recovery_note(&evidence, HANDLER, at, &why_open));
                None
            }
            Some(Retraction::Complete { step_id, slug }) => Some((step_id, slug)),
            None => {
                return Err(HandlerError::Downstream(format!(
                    "alarm {id} has no retractable step"
                )));
            }
        };
        let claimed =
            merge_while_unchanged(&self.client, self.base(), item, &STAMPS, claim, rule).await?;
        if claimed == Judged::Moved {
            return Ok(Attempt::Moved);
        }
        let Some((step_id, slug)) = target else {
            return done(format!("told recovered on {id}"));
        };
        let step = item["steps"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|s| s["id"] == step_id.as_str())
            .ok_or_else(|| HandlerError::Downstream(format!("alarm {id} lost step {step_id}")))?;
        let mut fields = withdrawal_fields(&evidence, HANDLER, at);
        fields.insert(GENERATION.into(), mine.clone());
        if self.merge_step(item, step, fields, rule).await? == Judged::Moved {
            return Ok(Attempt::Moved);
        }
        let expect = Map::from_iter([(GENERATION.to_string(), mine)]);
        for (method, path, body) in step_completion_writes(id, &step_id, Map::new()) {
            let url = format!("{}{path}", self.base());
            if write_json_expecting(&self.client, method, &url, &body, &expect, rule).await?
                == Judged::Moved
            {
                return Ok(Attempt::Moved);
            }
        }
        done(format!("withdrawn at {slug} on {id}"))
    }
}

/// One reading's dealing with one alarm.
struct Turn<'a> {
    key: &'a str,
    obs: &'a Observation,
    request: &'a str,
    rule: &'a str,
    /// What a clear says is no longer so.
    gone: &'a str,
}

/// What a raise says.
struct Raise {
    title: String,
    description: String,
    defect_class: &'static str,
    occ: Occurrence,
}

/// One try at an alarm.
enum Attempt {
    /// What was done, if anything was.
    Done(Option<String>),
    /// Another reading moved the alarm first: read it and judge again.
    Moved,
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
        let open = self.open_alarms(rule).await?;
        let at = obs.opened_at.clone();
        let admitted = at.as_deref().unwrap_or("unstamped");
        let saved = obs.evidence(request_id);
        // The id and hash lead, so the bounded evidence never cuts them.
        let stamp = |evidence: String, episode: String| {
            let evidence = format!("{saved}: {evidence}");
            match &at {
                Some(at) => Occurrence::new(at, evidence).in_episode(episode),
                None => Occurrence::unstamped(evidence).in_episode(episode),
            }
        };
        // Each alarm this reading speaks for: what it raises, or a clear.
        let turns: Vec<(&str, &str, Option<Raise>)> = match &obs.reading {
            Reading::Observed {
                capacity,
                placement,
            } => {
                let full = (!capacity.is_empty()).then(|| {
                    let (count, text) = (capacity.len(), findings_text(capacity));
                    Raise {
                        title: format!(
                            "CAPACITY: {count} builder or gate pod(s) unschedulable on {} past their bound",
                            obs.node
                        ),
                        description: format!(
                            "check-pod-scheduling {saved} (admitted {admitted}) observed {count} pod(s) PodScheduled=False/Unschedulable for CPU or memory on {} for longer than their bound: {text}. The scheduler's message is its aggregate refusal, not a per-node diagnosis; read node-pods {} for what holds the node. This alarm clears itself on the next complete observation with none (backlog 2b7c78f8).",
                            obs.node, obs.node
                        ),
                        defect_class: "build-node-capacity",
                        occ: stamp(text, episode(capacity)),
                    }
                });
                let unplaced = (!placement.is_empty()).then(|| {
                    let (count, text) = (placement.len(), findings_text(placement));
                    Raise {
                        title: format!(
                            "PLACEMENT: {count} builder or gate pod(s) bound for {} not placed past their bound, and not for CPU or memory",
                            obs.node
                        ),
                        description: format!(
                            "check-pod-scheduling {saved} (admitted {admitted}) observed {count} pod(s) bound for {} unplaced for longer than their bound for a cause that is not CPU or memory: {text}. Freeing capacity does not place them; the scheduler's message names the cause (affinity, volume, taint). They are not in the capacity alarm's count. This alarm clears itself on the next complete observation with none (design e3305085, backlog 9087ed28).",
                            obs.node
                        ),
                        defect_class: "build-node-placement",
                        occ: stamp(text, episode(placement)),
                    }
                });
                vec![
                    (
                        "capacity",
                        "no builder or gate pod past its bound for CPU or memory",
                        full,
                    ),
                    (
                        "placement",
                        "no builder or gate pod past its bound for another cause",
                        unplaced,
                    ),
                    ("unknown", "the observation was complete", None),
                ]
            }
            Reading::Unknown {
                scope,
                stage,
                error,
            } => vec![(
                "unknown",
                "",
                Some(Raise {
                    title: format!(
                        "SCHEDULING UNKNOWN on {}: the observation failed at {scope}/{stage}",
                        obs.node
                    ),
                    description: format!(
                        "check-pod-scheduling {saved} (admitted {admitted}) is not a complete observation of {}: scope {scope}, stage {stage}: {error}. An unknown is not healthy and does not clear a capacity or placement alarm; it is not a finding either. The next complete observation clears this alarm (backlog 2b7c78f8, review findings F1/N1 of car 75dc7942).",
                        obs.node
                    ),
                    defect_class: "build-node-capacity",
                    occ: stamp(
                        format!("{scope}/{stage}: {error}"),
                        format!("{scope}/{stage}"),
                    ),
                }),
            )],
        };
        let mut acts: Vec<String> = Vec::new();
        for (kind, gone, raised) in turns {
            let turn = Turn {
                key: &format!("{kind}:{}", obs.node),
                obs: &obs,
                request: request_id,
                rule,
                gone,
            };
            acts.extend(self.settle(&open, &turn, raised).await?);
        }
        let note = json!({ JUDGED: {"by": HANDLER, "node": obs.node, "opened_at": at,
            "observation_sha256": obs.sha256, "reading": obs.reading.word(), "acts": acts} });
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
        routing::{get, patch, post, put},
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
            matches!(&o.reading, Reading::Observed { capacity, placement } if capacity.len() == 1 && placement.is_empty())
        );
        let o = observation(&request(&observed(vec![]), "0", OPENED), 60);
        assert_eq!(o.reading.word(), "clear");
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
        assert_eq!(skewed.reading.word(), "clear", "inside the declared skew");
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
            fence(
                &alarm("last_seen", "2026-11-27T16:45:00Z"),
                Some(OPENED),
                "r-2"
            ),
            Fence::Current
        );
        assert!(matches!(
            fence(
                &alarm("last_seen", "2026-11-27T17:15:00Z"),
                Some(OPENED),
                "r-2"
            ),
            Fence::Stale(_)
        ));
        assert!(matches!(
            fence(&alarm("last_seen", OPENED), Some(OPENED), "r-2"),
            Fence::Stale(_)
        ));
        assert!(matches!(
            fence(
                &alarm(RECOVERED_AT, "2026-11-27T17:15:00Z"),
                Some(OPENED),
                "r-2"
            ),
            Fence::Stale(_)
        ));
        for (stamped, current) in [
            ("2026-11-27T16:45:00Z r-1", true),
            ("2026-11-27T17:00:00Z r-2", true),
            ("2026-11-27T17:00:00Z r-1", false),
            ("2026-11-27T17:15:00Z r-3", false),
            ("not a time", false),
        ] {
            let on_item = alarm(GENERATION, stamped);
            let on_step = json!({"id": "a-1", "metadata": {},
                "steps": [{"id": "t", "metadata": {GENERATION: stamped}}]});
            for a in [on_item, on_step] {
                assert_eq!(
                    fence(&a, Some(OPENED), "r-2") == Fence::Current,
                    current,
                    "{a}"
                );
            }
        }
        assert!(matches!(
            fence(&alarm("last_seen", "not a time"), Some(OPENED), "r-2"),
            Fence::Stale(_)
        ));
        assert!(matches!(
            fence(&alarm("last_seen", "2026-11-27T16:45:00Z"), None, "r-2"),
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
        hold: Option<Hold>,
    }

    /// One request of a test's choosing, stopped at the stand-in's door
    /// until the test lets it through: how two readings are interleaved.
    struct Hold {
        method: &'static str,
        path_ends: &'static str,
        reached: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    }

    async fn at_the_door(s: &Shared, method: &str, path: &str) {
        let held = {
            let mut s = s.lock().unwrap();
            match &s.hold {
                Some(h) if h.method == method && path.ends_with(h.path_ends) => s.hold.take(),
                _ => None,
            }
        };
        if let Some(h) = held {
            h.reached.notify_one();
            h.release.notified().await;
        }
    }

    fn merged(into: &mut Json, body: &Json) {
        if !into.is_object() {
            *into = json!({});
        }
        let m = into.as_object_mut().unwrap();
        for (k, v) in body.as_object().unwrap() {
            if v.is_null() {
                m.remove(k);
            } else {
                m.insert(k.clone(), v.clone());
            }
        }
    }

    /// The two step doors' precondition, judged as the jobs API judges
    /// it: the step still open, and every named key still reading so.
    fn step_refusal(
        job: &Json,
        sid: &str,
        headers: &axum::http::HeaderMap,
    ) -> Option<(axum::http::StatusCode, Body<Json>)> {
        use boss_jobs::step_metadata_write as w;
        let step = job["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == sid)
            .unwrap();
        if job["status"] != "open" || step["status"] == "completed" {
            return Some((
                axum::http::StatusCode::CONFLICT,
                Body(json!({"error": "step is completed"})),
            ));
        }
        let expect = w::expectation_from_header(headers.get(w::EXPECT_HEADER)?.as_bytes()).unwrap();
        (!w::metadata_still_reads(&step["metadata"], &expect)).then(|| {
            (
                axum::http::StatusCode::CONFLICT,
                Body(json!({"error": w::STEP_CHANGED_ERROR, "code": w::STEP_CHANGED_CODE})),
            )
        })
    }

    fn step_of<'a>(job: &'a mut Json, sid: &str) -> &'a mut Json {
        job["steps"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|s| s["id"] == sid)
            .unwrap()
    }
    type Shared = Arc<Mutex<Store>>;

    async fn stand_in(jobs: Vec<Json>) -> (String, Shared) {
        let store: Shared = Arc::new(Mutex::new(Store {
            jobs: jobs
                .into_iter()
                .map(|j| (j["id"].as_str().unwrap().to_string(), j))
                .collect(),
            ..Store::default()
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
            if let Some(j) = s.jobs.get_mut(&id) {
                merged(&mut j["metadata"], &body);
            }
            axum::http::StatusCode::NO_CONTENT
        }
        async fn conditional(
            axum::extract::State(s): axum::extract::State<Shared>,
            Path(id): Path<String>,
            Body(command): Body<boss_jobs::conditional_metadata::Command>,
        ) -> axum::http::StatusCode {
            let path = format!("/api/jobs/{id}/metadata/conditional");
            at_the_door(&s, "POST", &path).await;
            command.validate().unwrap();
            let mut s = s.lock().unwrap();
            let body = Json::Object(command.patch.clone());
            let Some(j) = s.jobs.get_mut(&id) else {
                return axum::http::StatusCode::NOT_FOUND;
            };
            let reads = command
                .expected
                .iter()
                .all(|(k, e)| j["metadata"].get(k) == e.present.then_some(&e.value));
            if j["status"] != "open" || !reads {
                return axum::http::StatusCode::CONFLICT;
            }
            merged(&mut j["metadata"], &body);
            s.writes.push(("POST".into(), path, body));
            axum::http::StatusCode::OK
        }
        async fn step_merge(
            axum::extract::State(s): axum::extract::State<Shared>,
            Path((id, sid)): Path<(String, String)>,
            headers: axum::http::HeaderMap,
            Body(body): Body<Json>,
        ) -> (axum::http::StatusCode, Body<Json>) {
            let path = format!("/api/jobs/{id}/steps/{sid}/metadata");
            at_the_door(&s, "PATCH", &path).await;
            let mut s = s.lock().unwrap();
            if let Some(refusal) = step_refusal(&s.jobs[&id], &sid, &headers) {
                return refusal;
            }
            merged(
                &mut step_of(s.jobs.get_mut(&id).unwrap(), &sid)["metadata"],
                &body,
            );
            s.writes.push(("PATCH".into(), path, body));
            (axum::http::StatusCode::OK, Body(Json::Null))
        }
        async fn step_put(
            axum::extract::State(s): axum::extract::State<Shared>,
            Path((id, sid)): Path<(String, String)>,
            headers: axum::http::HeaderMap,
            Body(body): Body<Json>,
        ) -> (axum::http::StatusCode, Body<Json>) {
            let path = format!("/api/jobs/{id}/steps/{sid}");
            at_the_door(&s, "PUT", &path).await;
            let mut s = s.lock().unwrap();
            if let Some(refusal) = step_refusal(&s.jobs[&id], &sid, &headers) {
                return refusal;
            }
            s.writes.push(("PUT".into(), path, body));
            let j = s.jobs.get_mut(&id).unwrap();
            j["status"] = json!("closed");
            step_of(j, &sid)["status"] = json!("completed");
            (axum::http::StatusCode::OK, Body(Json::Null))
        }
        let app = Router::new()
            .route("/api/jobs/{id}", get(one))
            .route("/api/jobs", get(list).post(create))
            .route("/api/jobs/{id}/metadata", patch(merge))
            .route("/api/jobs/{id}/metadata/conditional", post(conditional))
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
        assert_eq!(a["priority"], "critical");
        assert_eq!(a["metadata"][ALARM_KEY], "capacity:w-1");
        assert_eq!(a["metadata"]["input_channel"], "telemetry/monitoring");
        assert_eq!(a["metadata"][alarm_item::LAST_SEEN], OPENED);
        assert!(a["title"].as_str().unwrap().starts_with(
            "CAPACITY: 1 builder or gate pod(s) unschedulable on w-1 past their bound"
        ));
        let alarm_id = a["id"].as_str().unwrap().to_string();

        let before = store.lock().unwrap().writes.len();
        h.invoke(&rule_args(), &ctx("r-2")).await.unwrap();
        let writes: Vec<_> = store.lock().unwrap().writes[before..].to_vec();
        for (_, p, body) in writes.iter().filter(|(_, p, _)| p.contains(&alarm_id)) {
            for key in [alarm_item::OCCURRENCES, alarm_item::OCCURRENCE_LOG] {
                assert!(
                    body.get(key).is_none(),
                    "the same pods a tick later append nothing to the alarm: {p} {body}"
                );
            }
        }
        let held = store.lock().unwrap().jobs[&alarm_id]["metadata"].clone();
        assert_eq!(held[GENERATION], "2026-11-27T17:00:04Z r-2");
        assert_eq!(held[alarm_item::LAST_SEEN], OPENED);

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
            .find(|(_, p, body)| {
                p == &format!("/api/jobs/{alarm_id}/steps/{alarm_id}-triage/metadata")
                    && body.get("disposition").is_some()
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

    fn at(findings: Vec<Json>, opened: &str, id: &str) -> Json {
        let mut r = with_id(request(&observed(findings), "0", opened), id);
        r["steps"][0]["completed_at"] = json!("2026-11-27T17:01:50Z");
        r
    }

    /// Run `first` up to the named write, run `second` whole, then let
    /// `first` finish.
    async fn interleave(
        h: &Arc<SchedulingAlarm>,
        store: &Shared,
        point: (&'static str, &'static str),
        first: &'static str,
        second: &'static str,
    ) {
        let (held, release) = stopped_at(h, store, point, first).await;
        h.invoke(&rule_args(), &ctx(second)).await.unwrap();
        release.notify_one();
        held.await.unwrap().unwrap();
    }

    fn open_alarms(s: &Shared) -> Vec<Json> {
        alarms(s)
            .into_iter()
            .filter(|a| a["status"] == "open")
            .collect()
    }

    /// Backlog a8151276: two readings of different generations judged at
    /// once. The older clean one has read the alarm and is about to
    /// write; the newer one finds the node still full. Whichever write
    /// of the clear it lands in front of, the capacity alarm stands.
    #[tokio::test]
    async fn a_late_clean_reading_never_clears_a_newer_capacity_one() {
        for point in [
            ("PUT", "-triage"),
            ("PATCH", "-triage/metadata"),
            ("POST", "/metadata/conditional"),
        ] {
            for later in ["gate-a", "gate-b"] {
                let (base, store) = stand_in(vec![
                    at(vec![finding("gate-a")], OPENED, "r-1"),
                    at(vec![], "2026-11-27T17:00:04Z", "r-2"),
                    at(vec![finding(later)], "2026-11-27T17:00:05Z", "r-3"),
                ])
                .await;
                let h = handler(base);
                h.invoke(&rule_args(), &ctx("r-1")).await.unwrap();
                interleave(&h, &store, point, "r-2", "r-3").await;
                let open = open_alarms(&store);
                assert_eq!(open.len(), 1, "{point:?} {later}: {:?}", alarms(&store));
                let a = &open[0];
                assert_eq!(a["metadata"][ALARM_KEY], "capacity:w-1");
                assert!(a["metadata"].get(RECOVERED_AT).is_none(), "{point:?}: {a}");
                let step = &a["steps"][0]["metadata"];
                assert!(
                    step.get("disposition").is_none() && step.get("cleared_by").is_none(),
                    "{point:?}: no withdrawal is left on the step: {step}"
                );
            }
        }
    }

    /// The other order: an older capacity reading held at each of its
    /// writes while a newer clean one withdraws the alarm does not file
    /// it again, and one held behind an older clean reading's close does.
    #[tokio::test]
    async fn a_lost_raise_is_judged_again_before_it_writes() {
        for point in [
            ("POST", "/metadata/conditional"),
            ("PATCH", "-triage/metadata"),
        ] {
            for (held, other, stands) in [("r-2", "r-3", 0), ("r-3", "r-2", 1)] {
                let older_is_capacity = held == "r-2";
                let (older, newer) = if older_is_capacity {
                    (vec![finding("gate-b")], vec![])
                } else {
                    (vec![], vec![finding("gate-b")])
                };
                let (base, store) = stand_in(vec![
                    at(vec![finding("gate-a")], OPENED, "r-1"),
                    at(older, "2026-11-27T17:00:04Z", "r-2"),
                    at(newer, "2026-11-27T17:00:05Z", "r-3"),
                ])
                .await;
                let h = handler(base);
                h.invoke(&rule_args(), &ctx("r-1")).await.unwrap();
                interleave(&h, &store, point, held, other).await;
                let open = open_alarms(&store);
                assert_eq!(open.len(), stands, "{point:?} {held}: {:?}", alarms(&store));
            }
        }
    }

    /// Stop `request` at one write: the handle, and the hold's release.
    async fn stopped_at(
        h: &Arc<SchedulingAlarm>,
        store: &Shared,
        (method, path_ends): (&'static str, &'static str),
        request: &'static str,
    ) -> (
        tokio::task::JoinHandle<Result<(), HandlerError>>,
        Arc<tokio::sync::Notify>,
    ) {
        let reached = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        store.lock().unwrap().hold = Some(Hold {
            method,
            path_ends,
            reached: reached.clone(),
            release: release.clone(),
        });
        let h = h.clone();
        let running = tokio::spawn(async move { h.invoke(&rule_args(), &ctx(request)).await });
        tokio::time::timeout(std::time::Duration::from_secs(10), reached.notified())
            .await
            .unwrap_or_else(|_| panic!("{request} never sent {method} …{path_ends}"));
        (running, release)
    }

    /// Both readings past their first write: the older clear has its
    /// generation on the alarm, the newer raise has its own over it, and
    /// the clear's withdrawal lands on the step before the raise's
    /// generation does. The raise finds the step moved (or the alarm
    /// closed) and judges again, so the newer reading stands either way.
    #[tokio::test]
    async fn a_raise_whose_step_moved_under_it_judges_again() {
        for closes_first in [true, false] {
            let (base, store) = stand_in(vec![
                at(vec![finding("gate-a")], OPENED, "r-1"),
                at(vec![], "2026-11-27T17:00:04Z", "r-2"),
                at(vec![finding("gate-b")], "2026-11-27T17:00:05Z", "r-3"),
            ])
            .await;
            let h = handler(base);
            let merge = ("PATCH", "-triage/metadata");
            h.invoke(&rule_args(), &ctx("r-1")).await.unwrap();
            let (clear, let_clear) = stopped_at(&h, &store, merge, "r-2").await;
            let (raise, let_raise) = stopped_at(&h, &store, merge, "r-3").await;
            if closes_first {
                let_clear.notify_one();
                clear.await.unwrap().unwrap();
                assert!(open_alarms(&store).is_empty(), "the clear closed the alarm");
                let_raise.notify_one();
                raise.await.unwrap().unwrap();
            } else {
                let at_put = Arc::new(tokio::sync::Notify::new());
                let let_put = Arc::new(tokio::sync::Notify::new());
                store.lock().unwrap().hold = Some(Hold {
                    method: "PUT",
                    path_ends: "-triage",
                    reached: at_put.clone(),
                    release: let_put.clone(),
                });
                let_clear.notify_one();
                at_put.notified().await;
                let_raise.notify_one();
                raise.await.unwrap().unwrap();
                let_put.notify_one();
                clear.await.unwrap().unwrap();
            }
            let open = open_alarms(&store);
            assert_eq!(
                open.len(),
                1,
                "closes_first {closes_first}: {:?}",
                alarms(&store)
            );
            assert_eq!(open[0]["metadata"][GENERATION], "2026-11-27T17:00:05Z r-3");
            assert!(open[0]["steps"][0]["metadata"].get("disposition").is_none());
        }
    }

    /// The capacity alarm already routed to a build somebody started:
    /// the machine may only write the RECOVERED note, and a late clean
    /// reading may not write it over a newer capacity one.
    #[tokio::test]
    async fn a_late_recovery_note_never_lands_on_a_newer_capacity_reading() {
        let (base, store) = stand_in(vec![
            at(vec![finding("gate-a")], OPENED, "r-1"),
            at(vec![], "2026-11-27T17:00:04Z", "r-2"),
            at(vec![finding("gate-b")], "2026-11-27T17:00:05Z", "r-3"),
        ])
        .await;
        let h = handler(base);
        h.invoke(&rule_args(), &ctx("r-1")).await.unwrap();
        for j in store.lock().unwrap().jobs.values_mut() {
            if j["kind"] == "backlog-item" {
                j["steps"] = json!([
                    {"id": "t", "spec_slug": "triage", "status": "completed", "metadata": {"disposition": "build"}},
                    {"id": "b", "spec_slug": "build", "status": "active", "metadata": {}}]);
            }
        }
        interleave(&h, &store, ("POST", "/metadata/conditional"), "r-2", "r-3").await;
        let open = open_alarms(&store);
        assert_eq!(open.len(), 1);
        assert!(open[0]["metadata"].get(RECOVERED_AT).is_none(), "{open:?}");
        assert_eq!(
            open[0]["metadata"][alarm_item::LAST_SEEN],
            "2026-11-27T17:00:05Z"
        );
    }

    /// Backlog 9087ed28: a wait past its bound for a cause that is not
    /// CPU or memory raises `placement:<node>`, is never in the capacity
    /// count, and clears on its own when it is gone. Both alarms name the
    /// request and the sha256 of the line they judged.
    #[tokio::test]
    async fn a_placement_wait_past_its_bound_has_its_own_alarm_and_evidence_hash() {
        use rsa::sha2::{Digest, Sha256};
        let wait = |pod: &str, seconds: u64, bound: Json, capacity: bool| {
            json!({"namespace": "boss-dev", "pod": pod, "category": "gate",
                "unscheduled_seconds": seconds, "unscheduled_since": "2026-11-27T16:45:00Z",
                "bound_seconds": bound, "capacity_cause": capacity,
                "message": "0/6 nodes are available: 6 node(s) had volume node affinity conflict."})
        };
        let line = |waiting: Vec<Json>| {
            let mut v: Json = serde_json::from_str(&observed(vec![])).unwrap();
            v["waiting"] = json!(waiting);
            v.to_string()
        };
        let stuck = line(vec![
            wait("gate-stuck", 900, json!(600), false),
            wait("gate-young", 599, json!(600), false),
            wait("dev-build-x", 130, json!(120), false),
            wait("gate-full", 900, json!(600), true),
            // An observer older than `bound_seconds` is read by the
            // request's own minutes.
            wait("gate-old", 601, Json::Null, false),
        ]);
        let (base, store) = stand_in(vec![
            with_id(request(&stuck, "0", OPENED), "r-1"),
            at(vec![], "2026-11-27T17:00:05Z", "r-2"),
        ])
        .await;
        let h = handler(base);
        h.invoke(&rule_args(), &ctx("r-1")).await.unwrap();
        let open = open_alarms(&store);
        assert_eq!(open.len(), 1, "{open:?}");
        let a = &open[0];
        assert_eq!(a["metadata"][ALARM_KEY], "placement:w-1");
        assert_eq!(a["metadata"]["defect_class"], "build-node-placement");
        assert!(a["title"].as_str().unwrap().starts_with("PLACEMENT: 3 "));
        let said = a["metadata"]["description"].as_str().unwrap();
        for (pod, named) in [
            ("gate-stuck", true),
            ("gate-old", true),
            ("dev-build-x", true),
            ("gate-young", false),
            ("gate-full", false),
        ] {
            assert_eq!(said.contains(pod), named, "{pod}: {said}");
        }
        let sha: String = Sha256::digest(stuck.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(a["metadata"]["observation_sha256"], sha);
        assert_eq!(a["metadata"]["scheduling_request"], "r-1");
        assert!(said.contains(&sha) && said.contains("r-1"), "{said}");
        assert_eq!(
            store.lock().unwrap().jobs["r-1"]["metadata"][JUDGED]["reading"],
            "placement"
        );
        h.invoke(&rule_args(), &ctx("r-2")).await.unwrap();
        assert!(open_alarms(&store).is_empty(), "{:?}", alarms(&store));
    }

    /// A waiting list nobody can read is not an empty one.
    #[test]
    fn an_unread_waiting_list_is_unknown() {
        for waiting in [Json::Null, json!([{"pod": "p"}]), json!("none")] {
            let mut v: Json = serde_json::from_str(&observed(vec![])).unwrap();
            v["waiting"] = waiting;
            let o = observation(&request(&v.to_string(), "0", OPENED), 60);
            assert!(
                matches!(&o.reading, Reading::Unknown { scope, stage, .. } if scope == "output" && stage == "unread"),
                "{:?}",
                o.reading
            );
        }
    }
}
