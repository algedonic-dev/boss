//! `jobs.agent_step_overdue` — a real-work step waiting on an AGENT past
//! the bound its workflow declares files an alarm (backlog 078ddcb0).
//!
//! THE CASE. Measured 2026-09-23 by the Finance W39 retro collect and
//! the /ux/finance audit: receive-a-payout packet 931c3bfe's `post` step
//! sat on `agent-claude` from 2026-09-21 01:10Z to 2026-09-23 16:46Z —
//! 63.6 hours — while the $1.00 it recorded sat in Cash in Transit.
//! `boss orient` listed it in MY WORK among ~180 ready steps, most of
//! them backlog builds and page audits, and nobody acted on it. A list
//! is not an alarm: nothing told a step that moves money or answers the
//! outside world apart from a backlog item, and nothing aged it into a
//! signal. An agent executes only when a session reads its queue, so a
//! step on an agent that no session reads waits in silence — the one
//! failure mode CLAUDE.md forbids.
//!
//! WHICH WORKFLOWS ARE THE RULE'S ARGS — one declaration per workflow
//! whose agent-held steps are real work, the same idiom as
//! `cadence-silence-sweep-daily`'s `interval_minutes.<kind>`: the rule
//! row is registry data (append-only, versioned, editable through
//! `/api/dispatcher/rules` with no deploy). A workflow nobody declared is
//! not read at all, and that is deliberate: `backlog-item` holds ~200
//! agent steps days old, and an alarm per backlog build would be the
//! flat list again, shouted. Two forms:
//! - `hours.<workflow> = <n>` watches every agent-held step of it;
//! - `watch.<workflow> = "<slug>[,<slug>]"` watches only the named steps
//!   (backlog c851ed24): a landed car's owed `landed-review` is real work
//!   — the item it carries stays open until a reviewer reads it — while
//!   the `proven` step beside it waits honestly on the world for days.
//!
//! THE BOUND IS THE STEP'S OWN DECLARATION (backlog 82007279): the
//! `duration_hours` of the workflow version the packet is PINNED to
//! (`GET /api/workflows/{kind}/versions/{v}`, the step whose `title` is
//! the slug), never the active row — the reading `jobs.unheld_review_
//! watch` already makes, through the same `declared_hours`. Until
//! 2026-11-17 the rule carried the hours itself, `hours.<workflow>.<slug>
//! = <n>`, so a bound lived twice: ship-a-change's `landed-review` said
//! 2.0 on its row and 24 on this rule, and design 62f27539's C1 had to
//! write publish-to-github's two bounds in both places and pin them equal
//! with a test. CLAUDE.md 9a: collapsed, so the step-hours form now
//! refuses by name. A step whose pinned version declares no bound:
//! - under `watch.` it is NOT judged, and the journal counts it — the
//!   rule names a step and no longer speaks for its length, and the
//!   shipped-rule test holds every watched platform step to declaring one;
//! - under `hours.` the rule's `<n>` is the STATED DEFAULT. The four
//!   instance protocols declared that way (receive-a-payout and kin) live
//!   only in the registry and declare no bound on any step (measured
//!   2026-11-17), so `<n>` is their bound's only copy, not a second one;
//!   leaving them unjudged would silence the 931c3bfe case this handler
//!   exists for. A version that later declares a bound wins over it.
//!
//! WHAT "WAITED" IS MEASURED FROM. The wait ON THE AGENT, and no
//! earlier than either of two lower bounds, the later of them:
//! - the last instant the PACKET provably moved — the newest
//!   `completed_at` on any of its steps, else `metadata.opened_at`
//!   (`jobs_age_out_step::last_moved`, one definition). A step becomes
//!   ready when a step before it completes, so the wait from here is the
//!   step's wait or LESS. Measured against 931c3bfe: its trigger carries
//!   no `completed_at`, so its wait reads from `opened_at` 01:10Z — the
//!   instant the post step was born assigned;
//! - the instant the step was ASSIGNED to its holder: the newest
//!   `step.assigned.<kind>` row for it in the packet's history (`GET
//!   /api/jobs/{id}/events`, [`assigned_since`]). Review d1581351 B1: a
//!   landed review waits UNHELD in its station for hours after its car
//!   boards — `jobs.unheld_review_watch` owns that wait, against the same
//!   row bound, from the ready flip — and only then does a reviewer take
//!   it. Dated from the boarding alone, the first tick after the take
//!   filed an urgent alarm blaming the agent for the queue. Measured
//!   2026-11-17 on 80 completed landed reviews: 70 had waited past their
//!   two hours from the packet's last movement, 29 from their assignment
//!   (18 of those were Codex reviews of 3 to 6 hours). A step born
//!   assigned writes no such row, and its hold began no later than its
//!   ready flip, so the first bound alone is honest for it.
//!
//! The history is read only for a packet holding a step already late by
//! the first bound — the second can only make a wait shorter — so the
//! hourly tick reads no history it will not use. The alarm can be late;
//! it cannot be false.
//!
//! A PACKET THAT WAITS ON ANOTHER IS NOT WAITING ON ITS AGENT (backlog
//! d7c6223c). On 2026-12-04 close-a-period 3e486258's `period` step had
//! sat ready on agent-claude 72.9h behind a block recorded through the
//! block keys — David's answer fcd30538 Q2: the period step waits for the
//! owner deposit to post — and this watch, which never read the block,
//! filed an urgent alarm telling the agent to do the step that answer
//! forbids. So, read through `boss_jobs::block` (one definition, the one
//! urgent-first and the boards already read):
//! - a packet carrying a live `waiting_on` has none of its steps judged;
//!   they are counted in the journal, and an open alarm for one of them is
//!   withdrawn like any other end of a wait;
//! - once a block ends, its clear's recorded instant
//!   (`waiting_on_cleared.at`) is a third lower bound on the wait, so the
//!   hours spent behind the block never count against the agent. A clear
//!   that recorded no instant dates nothing, and the first two bounds
//!   stand as before — an alarm that may come early on such a packet,
//!   rather than one that never comes.
//!
//! WHICH STEPS. `ready` or `active`, assigned to an id the agents
//! registry (`GET /api/agents`) names as an agent's id or alias. An
//! empty registry is refused, never read as "no agents": a dark or
//! narrowed read answers `total: 0` (`common::empty_roster_refusal`).
//!
//! ONE ALARM PER EPISODE. Each alarm is a `backlog-item` carrying the
//! step's id under [`STEP_KEY`], and the dedup read takes EVERY status:
//! a step whose alarm is open, or was closed by a person, is not alarmed
//! again, so a person's close is final and no tick nags. An OPEN alarm
//! whose step no longer waits (completed, reassigned to a person, its
//! packet closed or now waiting on a recorded block, its workflow no
//! longer declared, its step no longer bounded) is withdrawn at the step the alarm waits on
//! (`common::retraction`), stamped `cleared_by` this handler — and that
//! withdrawal ENDS the episode rather than settling the step. Review
//! 677d1c9e P1: on a car pinned to ship-a-change v17, landed-review's 2.0
//! hours overlap `jobs.return_stranded_review`'s 120-minute nomination
//! bound, so an unclaimed nomination alarms at one tick, is returned to
//! the station, and is withdrawn at the next; when a reviewer later
//! claimed it and held it past its bound, the withdrawn alarm still sat
//! in the dedup read and nothing was filed. So the dedup leaves out an
//! alarm this handler withdrew ([`withdrawn_by_this_handler`], the same
//! `cleared_by` read `cadence_silence::settled_recently` makes): the next
//! wait past the bound, dated from its own assignment, files its own
//! alarm, and the withdrawn one stays on the record as written. What
//! separates the two closes is who made it, never the `stale`
//! disposition both may carry — and "who" is the triage's server-stamped
//! `completed_by`, not the `cleared_by` marker, which is merged before
//! the flip and survives a failed one into a person's later close
//! (review f65ccbd3 P2).
//!
//! WHO READS IT. `boss orient` leads MY WORK with the open alarms naming
//! the caller (`boss-cli` `orient::overdue_lines`, reading the keys
//! below — one definition, shared by the crate that writes them).
//!
//! AN ALARM, NOT A LIMIT. Nothing here completes, claims, reassigns or
//! reorders the late step. It files a packet and takes it back.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use boss_dispatcher::rules::expr::Value;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext};
use boss_jobs::channels::InputChannel;
use chrono::{DateTime, Utc};
use serde_json::{Value as Json, json};

use super::common::{
    RECOVERED_AT, Retraction, api_client, complete_step, empty_roster_refusal, get_json,
    jobs_where, open_jobs_of_kind, owner_for_filing, post_json, recovery_note, retraction,
    rows_or_refuse, with_lane, withdrawal_fields, write_json,
};
use super::jobs_age_out_step::last_moved;
use super::jobs_unheld_review_watch::declared_hours;

/// The handler's registered name.
pub const HANDLER: &str = "jobs.agent_step_overdue";

/// The arg prefix of a whole-workflow declaration, `hours.<workflow> =
/// <n>`: every agent-held step, `<n>` the default bound.
pub const ARG_PREFIX: &str = "hours.";

/// The arg prefix of a narrowed declaration, `watch.<workflow> =
/// "<slug>[,<slug>]"`: the named steps only, bounded by their row alone.
pub const WATCH_PREFIX: &str = "watch.";

/// The `scope` every alarm this handler files carries.
pub const SCOPE: &str = "overdue-agent-step";

/// The packet-metadata key holding the late step's id — the dedup key,
/// and the key `boss orient` narrows its read on (`metadata_has`).
pub const STEP_KEY: &str = "overdue_step";

/// The metadata keys the alarm carries for its reader, beside
/// [`STEP_KEY`]: the late step's packet, workflow, slug, assignee, and
/// the measurement.
pub const PACKET_KEY: &str = "overdue_packet";
pub const WORKFLOW_KEY: &str = "workflow";
pub const SLUG_KEY: &str = "step_slug";
pub const ASSIGNEE_KEY: &str = "assignee";
pub const TITLE_KEY: &str = "packet_title";
pub const WAITED_KEY: &str = "waited_hours";
pub const BOUND_KEY: &str = "bound_hours";

/// The key the schedule runner writes the firing instant under, on
/// every sub-day tick (`schedule_runner::tick`).
const TICK_AT: &str = "_at";

/// The rows of a packet's history read to date a hold — the API's own
/// ceiling (`GET /api/jobs/{id}/events` clamps `limit` to 1000 and keeps
/// the NEWEST rows).
pub const EVENT_WINDOW: usize = 1000;

/// The event-kind prefix of an assignment (`step.assigned.<kind>`), the
/// marker the step PUT and the claim door write when a step's holder
/// changes.
pub const ASSIGNED_PREFIX: &str = "step.assigned.";

/// The instant `step_id`'s current hold began, off its packet's history
/// (`events`, as `GET /api/jobs/{id}/events?limit=`[`EVENT_WINDOW`]
/// answers it): the newest `step.assigned.<kind>` row naming the step.
/// None when the history holds no assignment — a step born assigned
/// writes none — and the window is the packet's WHOLE history. When the
/// window is full and names no assignment, the hold began before its
/// oldest row, so that row's instant is a bound the read can vouch for:
/// later than the truth, never earlier.
pub fn assigned_since(events: &[Json], step_id: &str) -> Option<DateTime<Utc>> {
    let at = |e: &Json| {
        e.get("at")
            .and_then(Json::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.with_timezone(&Utc))
    };
    let names_step = |e: &Json| {
        e.get("step_id")
            .or_else(|| e.pointer("/payload/step_id"))
            .and_then(Json::as_str)
            == Some(step_id)
    };
    let assigned = events
        .iter()
        .filter(|e| {
            e.get("kind")
                .and_then(Json::as_str)
                .is_some_and(|k| k.starts_with(ASSIGNED_PREFIX))
                && names_step(e)
        })
        .filter_map(at)
        .max();
    match assigned {
        Some(t) => Some(t),
        None if events.len() >= EVENT_WINDOW => events.iter().filter_map(at).min(),
        None => None,
    }
}

/// What one workflow's declaration watches.
#[derive(Debug, Clone, PartialEq)]
pub struct Watch {
    /// The step slugs watched; `None` is every agent-held step.
    pub only: Option<BTreeSet<String>>,
    /// The bound for a step whose pinned version declares no
    /// `duration_hours` — present only on a whole-workflow declaration.
    pub default_hours: Option<i64>,
}

/// The declarations on this rule's args, workflow → what it watches.
/// Args with neither prefix are ignored; a prefixed arg is ALWAYS a
/// declaration, so a malformed one refuses by name rather than vanishing
/// — and a rule that declares nothing refuses too, because a watch over
/// nothing is a check that is not running. Workflow names are kebab-case
/// and never carry a dot, so a dot after a prefix is a step slug: the
/// retired `hours.<workflow>.<slug>` form, refused naming the one that
/// replaced it (backlog 82007279), and a workflow declared in both forms
/// refuses because the two disagree on which steps it watches.
pub fn declarations(args: &[(String, Value)]) -> Result<BTreeMap<String, Watch>, String> {
    let mut out = BTreeMap::new();
    for (key, value) in args {
        let (workflow, watch) = if let Some(workflow) = key.strip_prefix(ARG_PREFIX) {
            if let Some((workflow, slug)) = workflow.split_once('.') {
                return Err(format!(
                    "`{key}` restates a step's hours on the rule — a step's bound is the \
                     `duration_hours` its packet's pinned {workflow} version declares (backlog \
                     82007279); name the step with `{WATCH_PREFIX}{workflow} = \"{slug}\"` and \
                     declare its bound on the row"
                ));
            }
            match value {
                Value::Int(n) if *n > 0 && !workflow.is_empty() => (
                    workflow,
                    Watch {
                        only: None,
                        default_hours: Some(*n),
                    },
                ),
                other => {
                    return Err(format!(
                        "`{key}` must be a positive whole number of hours for a named workflow, \
                         got a {} ({other:?})",
                        other.kind()
                    ));
                }
            }
        } else if let Some(workflow) = key.strip_prefix(WATCH_PREFIX) {
            let slugs: BTreeSet<String> = match value {
                Value::String(s) => s.split(',').map(|x| x.trim().to_string()).collect(),
                _ => BTreeSet::new(),
            };
            if workflow.is_empty()
                || workflow.contains('.')
                || slugs.is_empty()
                || slugs.contains("")
            {
                return Err(format!(
                    "`{key}` must name a workflow and list its watched step slugs as a \
                     comma-separated string, got a {} ({value:?})",
                    value.kind()
                ));
            }
            (
                workflow,
                Watch {
                    only: Some(slugs),
                    default_hours: None,
                },
            )
        } else {
            continue;
        };
        if out.insert(workflow.to_string(), watch).is_some() {
            return Err(format!(
                "`{workflow}` is declared twice — `{ARG_PREFIX}{workflow}` watches every \
                 agent-held step of it and `{WATCH_PREFIX}{workflow}` only the named ones; \
                 declare one"
            ));
        }
    }
    if out.is_empty() {
        return Err(format!(
            "no `{ARG_PREFIX}<workflow>` or `{WATCH_PREFIX}<workflow>` declaration on the rule — \
             it watches nothing"
        ));
    }
    Ok(out)
}

/// (pinned version, step slug) → the `duration_hours` that version
/// declares for the step.
pub type Bounds = BTreeMap<(i64, String), f64>;

/// Every bound one workflow version body declares, keyed for [`Bounds`].
pub fn pinned_bounds(version: i64, spec: &Json) -> Bounds {
    spec.get("steps")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(|s| s.get("title").and_then(Json::as_str))
        .filter_map(|slug| Some(((version, slug.to_string()), declared_hours(spec, slug)?)))
        .collect()
}

fn text(v: &Json, k: &str) -> String {
    v.get(k).and_then(Json::as_str).unwrap_or("").to_string()
}

/// The steps a watch reads on one packet: ready or active, held by an
/// agent, and in the declaration's scope.
fn watched_steps<'a>(
    watch: &'a Watch,
    job: &'a Json,
    agents: &'a BTreeSet<String>,
) -> impl Iterator<Item = &'a Json> + 'a {
    job.get("steps")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter(move |step| {
            matches!(text(step, "status").as_str(), "ready" | "active")
                && agents.contains(&text(step, "assignee_id"))
                && watch
                    .only
                    .as_ref()
                    .is_none_or(|only| only.contains(&text(step, "spec_slug")))
        })
}

/// The pinned versions whose bounds one workflow's judgement needs: the
/// packets holding a watched step, and only those, so an hourly tick
/// reads no version it will not use.
pub fn versions_to_read(
    watch: &Watch,
    packets: &[Json],
    agents: &BTreeSet<String>,
) -> BTreeSet<i64> {
    packets
        .iter()
        .filter(|job| watched_steps(watch, job, agents).next().is_some())
        .filter_map(|job| job.get("workflow_version").and_then(Json::as_i64))
        .collect()
}

/// Every id the agents registry names — each agent's id and aliases.
pub fn agent_identities(agents: &[Json]) -> BTreeSet<String> {
    agents
        .iter()
        .flat_map(|a| {
            let id = a.get("id").and_then(Json::as_str).map(str::to_string);
            let aliases = a
                .get("aliases")
                .and_then(Json::as_array)
                .into_iter()
                .flatten()
                .filter_map(Json::as_str)
                .map(str::to_string);
            id.into_iter().chain(aliases)
        })
        .filter(|s| !s.is_empty())
        .collect()
}

/// One step held by an agent past its workflow's bound.
#[derive(Debug, Clone, PartialEq)]
pub struct Overdue {
    pub packet: String,
    pub packet_title: String,
    pub workflow: String,
    pub step_id: String,
    pub slug: String,
    pub status: String,
    pub assignee: String,
    /// The latest of the packet's last movement, the step's assignment
    /// and the end of the packet's last block.
    pub since: DateTime<Utc>,
    pub waited_hours: f64,
    pub bound_hours: f64,
    /// Where the bound was read: the pinned version's `duration_hours`,
    /// or the rule's stated default.
    pub bound_source: String,
}

/// What one workflow's judgement read: the late steps, how many watched
/// steps it could not judge for want of a bound, and how many it did not
/// judge because their packet waits on a recorded block.
#[derive(Debug, Default, PartialEq)]
pub struct Judged {
    pub late: Vec<Overdue>,
    pub unbounded: usize,
    pub blocked: usize,
}

/// step id → the instant its hold began ([`assigned_since`]).
pub type Held = BTreeMap<String, DateTime<Utc>>;

/// The late steps among one declaration's open packets. Each watched
/// step's bound is its pinned version's (`bounds`, from
/// [`pinned_bounds`]), else the declaration's default, else it is not
/// judged and counted. Its wait runs from the latest of the packet's last
/// movement, its assignment (`held`; a step absent there is dated by the
/// packet alone) and the recorded end of the packet's last block. A
/// packet that waits on a block now is not judged, and its watched steps
/// are counted as `blocked` (backlog d7c6223c). Pure. A packet whose age
/// cannot be read is skipped — "I cannot tell how old this is" is not
/// "late".
pub fn overdue_steps(
    workflow: &str,
    watch: &Watch,
    packets: &[Json],
    bounds: &Bounds,
    held: &Held,
    agents: &BTreeSet<String>,
    now: DateTime<Utc>,
) -> Judged {
    let mut out = Judged::default();
    let no_metadata = Json::Null;
    for job in packets {
        let metadata = job.get("metadata").unwrap_or(&no_metadata);
        if boss_jobs::block::waits_on(metadata).is_some() {
            out.blocked += watched_steps(watch, job, agents).count();
            continue;
        }
        let Some(moved) = last_moved(job, None) else {
            continue;
        };
        let moved = boss_jobs::block::cleared_at(metadata).map_or(moved, |end| moved.max(end));
        let version = job.get("workflow_version").and_then(Json::as_i64);
        for step in watched_steps(watch, job, agents) {
            let since = held
                .get(&text(step, "id"))
                .map_or(moved, |taken| moved.max(*taken));
            let waited_hours = (now - since).num_seconds() as f64 / 3600.0;
            let slug = text(step, "spec_slug");
            let pinned = version.and_then(|v| Some((v, *bounds.get(&(v, slug.clone()))?)));
            let (bound_hours, bound_source) = match (pinned, watch.default_hours) {
                (Some((v, h)), _) => (h, format!("duration_hours of {workflow} v{v}")),
                (None, Some(h)) => (h as f64, format!("the rule's default for {workflow}")),
                (None, None) => {
                    out.unbounded += 1;
                    continue;
                }
            };
            if waited_hours <= bound_hours {
                continue;
            }
            out.late.push(Overdue {
                packet: text(job, "id"),
                packet_title: text(job, "title"),
                workflow: workflow.to_string(),
                step_id: text(step, "id"),
                slug,
                status: text(step, "status"),
                assignee: text(step, "assignee_id"),
                since,
                waited_hours: (waited_hours * 10.0).round() / 10.0,
                bound_hours,
                bound_source,
            });
        }
    }
    out
}

/// The alarm one late step files.
pub fn alarm_body(o: &Overdue, owner: &str, now: DateTime<Utc>, rule: &str) -> Json {
    let id8 = &o.packet[..o.packet.len().min(8)];
    let detail = format!(
        "Raised by {HANDLER} (rule {rule}, backlog 078ddcb0) at {now}: step `{slug}` of \
         {workflow} packet {packet} ({title}) is {status} and assigned to {assignee}, and has \
         waited on it since {since} (the latest of its assignment, the packet's last \
         movement and the end of the packet's last block) — {waited}h, past the step's {bound}h bound ({source}). An agent acts only when a session reads its queue, so a step on an \
         agent that no session reads waits in silence; this alarm is that read. Do the step — \
         `boss orient` lists it first under MY WORK. This alarm refuses nothing, and it is \
         withdrawn once the step no longer waits on an agent.",
        now = now.to_rfc3339(),
        slug = o.slug,
        workflow = o.workflow,
        packet = o.packet,
        title = o.packet_title,
        status = o.status,
        assignee = o.assignee,
        since = o.since.to_rfc3339(),
        waited = o.waited_hours,
        bound = o.bound_hours,
        source = o.bound_source,
    );
    let metadata = json!({
        "area": "platform",
        "scope": SCOPE,
        STEP_KEY: o.step_id,
        PACKET_KEY: o.packet,
        WORKFLOW_KEY: o.workflow,
        SLUG_KEY: o.slug,
        ASSIGNEE_KEY: o.assignee,
        TITLE_KEY: o.packet_title,
        WAITED_KEY: o.waited_hours,
        BOUND_KEY: o.bound_hours,
        "bound_source": o.bound_source,
        "waiting_since": o.since.to_rfc3339(),
        "measured_at": now.to_rfc3339(),
        "detail": detail,
    });
    json!({
        "kind": "backlog-item",
        "title": format!(
            "OVERDUE: {} `{}` has waited {}h on {} (bound {}h) — packet {id8}",
            o.workflow, o.slug, o.waited_hours, o.assignee, o.bound_hours
        ),
        "subject": {"subject_kind": "custom", "id": o.packet},
        "owner_id": owner,
        "priority": "critical",
        "status": "open",
        "tags": [],
        "metadata": with_lane(metadata, InputChannel::Telemetry),
    })
}

/// Did THIS handler withdraw the alarm — closed, with a step stamped
/// `cleared_by` [`HANDLER`] ([`withdrawal_fields`]) that an AUTOMATON
/// completed? The marker alone is intent, not proof (review f65ccbd3
/// P2): `common::complete_step` merges it BEFORE the flip, so a flip
/// that fails leaves it on an open alarm, and a person who then closes
/// that alarm keeps it — the merge door retains omitted keys. Who ended
/// the alarm is the step's server-stamped `completed_by`, read through
/// the one executor-kind mapping (`ActorId::executor_kind`, never an id
/// prefix: backlog 8e8d0b1a), which names the dispatcher's
/// `automation:rule:<name>` and its legacy `rule:<name>` an automaton. A
/// person, an agent, or no stamp at all is no machine withdrawal: the
/// alarm keeps speaking for its step, as every closed alarm did before
/// review 677d1c9e.
pub fn withdrawn_by_this_handler(row: &Json) -> bool {
    row.get("status").and_then(Json::as_str) != Some("open")
        && row
            .get("steps")
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
            .filter(|s| s.pointer("/metadata/cleared_by").and_then(Json::as_str) == Some(HANDLER))
            .any(|s| {
                s.get("status").and_then(Json::as_str) == Some("completed")
                    && s.get("completed_by")
                        .and_then(Json::as_str)
                        .map(str::trim)
                        .filter(|b| !b.is_empty())
                        .and_then(|b| b.parse::<boss_core::actor::ActorId>().ok())
                        .is_some_and(|a| {
                            a.executor_kind() == boss_core::actor::ExecutorKind::Automaton
                        })
            })
}

/// Every alarm that still speaks for its step, keyed by the step it
/// names: open, or closed by anyone but this handler's own completed
/// withdrawal. One this handler withdrew is
/// left out ([`withdrawn_by_this_handler`]) — its episode ended when the
/// step stopped waiting, so it holds back no later one (review 677d1c9e
/// P1). It stays on the record untouched.
pub fn alarms_by_step(rows: &[Json]) -> BTreeMap<String, Json> {
    rows.iter()
        .filter(|row| !withdrawn_by_this_handler(row))
        .filter_map(|row| {
            let step = row
                .pointer(&format!("/metadata/{STEP_KEY}"))
                .and_then(Json::as_str)
                .filter(|s| !s.is_empty())?;
            Some((step.to_string(), row.clone()))
        })
        .collect()
}

pub struct JobsAgentStepOverdue {
    client: boss_core::machine_token::Client,
    jobs_base: String,
    /// Who the alarms are owned by — the platform owner through the port
    /// (backlog 3c23662d); never a literal.
    owner: Arc<dyn boss_core::platform_owner::PlatformOwner>,
}

impl JobsAgentStepOverdue {
    pub fn new(
        jobs_base: impl Into<String>,
        owner: Arc<dyn boss_core::platform_owner::PlatformOwner>,
    ) -> Arc<Self> {
        Arc::new(Self {
            client: api_client(),
            jobs_base: jobs_base.into(),
            owner,
        })
    }

    fn base(&self) -> &str {
        self.jobs_base.trim_end_matches('/')
    }

    async fn withdraw(
        &self,
        step_id: &str,
        alarm: &Json,
        now: DateTime<Utc>,
        rule: &str,
    ) -> Result<&'static str, HandlerError> {
        let id = alarm.get("id").and_then(Json::as_str).unwrap_or_default();
        let evidence = format!(
            "{HANDLER} read the declared workflows' open packets at {}: step {step_id} is no \
             longer a ready or active step held by an agent past its bound (completed, \
             reassigned, its packet closed, its packet now waits on a recorded block, its \
             workflow no longer declared, or its step no longer bounded).",
            now.to_rfc3339()
        );
        match retraction(alarm) {
            None => {
                tracing::warn!(rule, packet = %id, "{HANDLER}: the open alarm has no triage step to close");
                Ok("unclosable")
            }
            // The fields through the step merge door, then the flip
            // (e39a9d2a).
            Some(Retraction::Complete { step_id: sid, .. }) => {
                complete_step(
                    &self.client,
                    self.base(),
                    id,
                    &sid,
                    withdrawal_fields(&evidence, HANDLER, &now.to_rfc3339()),
                    rule,
                )
                .await?;
                Ok("withdrawn")
            }
            // A packet already told is not told again on every tick.
            Some(Retraction::Annotate { .. })
                if alarm
                    .pointer(&format!("/metadata/{RECOVERED_AT}"))
                    .is_some_and(|v| !v.is_null()) =>
            {
                Ok("told")
            }
            Some(Retraction::Annotate { why_open }) => {
                write_json(
                    &self.client,
                    reqwest::Method::PATCH,
                    &format!("{}/api/jobs/{id}/metadata", self.base()),
                    &Json::Object(recovery_note(
                        &evidence,
                        HANDLER,
                        &now.to_rfc3339(),
                        &why_open,
                    )),
                    rule,
                )
                .await?;
                Ok("told")
            }
        }
    }
}

#[async_trait]
impl Handler for JobsAgentStepOverdue {
    fn name(&self) -> &'static str {
        HANDLER
    }

    async fn invoke(
        &self,
        args: &[(String, Value)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let rule = ctx.rule_name.as_str();
        let declared = declarations(args).map_err(HandlerError::Permanent)?;
        // The tick's own instant. Absent on a daily firing — a bound of
        // hours judged once a day is the same silence one level up.
        let now = ctx
            .event_payload
            .get(TICK_AT)
            .and_then(Json::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.with_timezone(&Utc))
            .ok_or_else(|| {
                HandlerError::Permanent(format!(
                    "the firing carries no `{TICK_AT}` — {HANDLER} judges hours and needs a \
                     sub-day cadence (hourly, every-<n>-minutes)"
                ))
            })?;

        let listing = get_json(&self.client, &format!("{}/api/agents", self.base()), rule).await?;
        let agents: Vec<Json> =
            rows_or_refuse(&listing, "GET /api/agents").map_err(HandlerError::Downstream)?;
        let agents = agent_identities(&agents);
        if agents.is_empty() {
            return Err(empty_roster_refusal(
                HANDLER,
                "agents",
                "every instance runs at least one registered agent, and an empty read is a dark \
                 or narrowed registry — judging it would call every agent-held step on time",
            ));
        }

        let mut late: Vec<Overdue> = Vec::new();
        let mut unbounded = 0usize;
        // Watched steps whose packet waits on a recorded block: not
        // judged, and said so in the journal (backlog d7c6223c).
        let mut blocked = 0usize;
        for (workflow, watch) in &declared {
            let packets = open_jobs_of_kind(&self.client, self.base(), workflow, rule).await?;
            // Each pinned version once, and only the ones a watched step
            // needs — the bound is the version's, never the active row's.
            let mut bounds = Bounds::new();
            for v in versions_to_read(watch, &packets, &agents) {
                let spec = get_json(
                    &self.client,
                    &format!("{}/api/workflows/{workflow}/versions/{v}", self.base()),
                    rule,
                )
                .await?;
                bounds.extend(pinned_bounds(v, &spec));
            }
            // Late by the packet's last movement first; only those
            // packets' histories are read, because an assignment can
            // only make a wait shorter (review d1581351 B1).
            let by_packet = overdue_steps(
                workflow,
                watch,
                &packets,
                &bounds,
                &Held::new(),
                &agents,
                now,
            );
            let mut held = Held::new();
            let candidates: BTreeSet<&str> =
                by_packet.late.iter().map(|o| o.packet.as_str()).collect();
            for id in candidates {
                let what = format!("GET /api/jobs/{id}/events");
                let history = get_json(
                    &self.client,
                    &format!("{}/api/jobs/{id}/events?limit={EVENT_WINDOW}", self.base()),
                    rule,
                )
                .await?;
                let events: Vec<Json> =
                    rows_or_refuse(&history, &what).map_err(HandlerError::Downstream)?;
                for o in by_packet.late.iter().filter(|o| o.packet == id) {
                    if let Some(taken) = assigned_since(&events, &o.step_id) {
                        held.insert(o.step_id.clone(), taken);
                    }
                }
            }
            let judged = overdue_steps(workflow, watch, &packets, &bounds, &held, &agents, now);
            if judged.unbounded > 0 {
                tracing::warn!(
                    rule,
                    workflow = workflow.as_str(),
                    unbounded = judged.unbounded,
                    "{HANDLER}: watched agent-held step(s) whose pinned version declares no \
                     duration_hours were not judged"
                );
            }
            unbounded += judged.unbounded;
            blocked += judged.blocked;
            late.extend(judged.late);
        }

        // EVERY status: a step whose alarm is open, or closed by a person,
        // is not alarmed again; one this handler withdrew holds back no
        // later episode (`alarms_by_step`).
        let filed = alarms_by_step(
            &jobs_where(
                &self.client,
                self.base(),
                &format!("kind=backlog-item&metadata_has={STEP_KEY}"),
                rule,
            )
            .await?,
        );

        let owner = owner_for_filing(self.owner.as_ref(), rule).await;
        let mut raised = 0usize;
        for o in &late {
            if filed.contains_key(&o.step_id) {
                continue;
            }
            post_json(
                &self.client,
                &format!("{}/api/jobs", self.base()),
                &alarm_body(o, &owner, now, rule),
                rule,
            )
            .await?;
            raised += 1;
        }

        let still_late: BTreeSet<&str> = late.iter().map(|o| o.step_id.as_str()).collect();
        let mut withdrawn = 0usize;
        for (step_id, alarm) in &filed {
            let open = alarm.get("status").and_then(Json::as_str) == Some("open");
            if !open || still_late.contains(step_id.as_str()) {
                continue;
            }
            if self.withdraw(step_id, alarm, now, rule).await? == "withdrawn" {
                withdrawn += 1;
            }
        }
        tracing::info!(
            rule,
            late = late.len(),
            unbounded,
            blocked,
            raised,
            withdrawn,
            "{HANDLER}: read {} declared workflow(s)",
            declared.len()
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::listing_stub;
    use super::*;

    const NOW: &str = "2026-09-23T16:00:00+00:00";

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn ctx() -> InvocationContext {
        InvocationContext {
            event_timestamp: None,
            rule_name: "agent-held-real-work-is-watched-hourly".into(),
            triggering_event_id: format!("clock-tick:{NOW}"),
            triggering_topic: "clock.tick".into(),
            event_payload: json!({"_day": "2026-09-23", "_at": NOW}),
        }
    }

    fn args() -> Vec<(String, Value)> {
        vec![("hours.receive-a-payout".to_string(), Value::Int(4))]
    }

    fn agents() -> BTreeSet<String> {
        agent_identities(&[json!({"id": "agent-claude", "aliases": ["claude@algedonic.dev"]})])
    }

    /// A receive-a-payout packet in the shape 931c3bfe had: a trigger
    /// born completed with no stamp, and `post` on the agent.
    fn payout(id: &str, opened_at: &str, post_status: &str, assignee: &str) -> Json {
        json!({
            "id": id, "kind": "receive-a-payout", "status": "open",
            "title": format!("Payout {id}"),
            "metadata": {"opened_at": opened_at},
            "steps": [
                {"id": format!("{id}-paid"), "spec_slug": "paid", "status": "completed",
                 "completed_at": null},
                {"id": format!("{id}-post"), "spec_slug": "post", "status": post_status,
                 "assignee_id": assignee},
                {"id": format!("{id}-posted"), "spec_slug": "posted", "status": "pending"},
            ],
        })
    }

    fn listing(rows: Vec<Json>) -> Json {
        let n = rows.len();
        json!({"data": rows, "total": n})
    }

    fn alarm_row(step: &str, status: &str, triage: &str) -> Json {
        json!({
            "id": "al-1", "kind": "backlog-item", "status": status,
            "metadata": {"scope": SCOPE, STEP_KEY: step},
            "steps": [{"id": "al-1-triage", "spec_slug": "triage", "status": triage,
                       "metadata": {"authority_role": "platform-admin"}}],
        })
    }

    /// A whole-workflow watch, `hours.<workflow> = <n>`.
    fn whole(n: i64) -> Watch {
        Watch {
            only: None,
            default_hours: Some(n),
        }
    }

    #[test]
    fn a_declaration_is_a_positive_whole_number_of_hours_for_a_named_workflow() {
        let ok = declarations(&[
            ("hours.receive-a-payout".into(), Value::Int(4)),
            ("unrelated".into(), Value::String("x".into())),
        ])
        .unwrap();
        assert_eq!(
            ok,
            BTreeMap::from([("receive-a-payout".to_string(), whole(4))])
        );
        for bad in [
            Value::Int(0),
            Value::Int(-3),
            Value::String("soon".into()),
            Value::Float(1.5),
        ] {
            let err = declarations(&[("hours.receive-a-payout".into(), bad.clone())]).unwrap_err();
            assert!(err.contains("hours.receive-a-payout"), "{bad:?}: {err}");
        }
        assert!(
            declarations(&[("hours.".into(), Value::Int(4))]).is_err(),
            "a declaration names its workflow"
        );
        assert!(
            declarations(&[]).unwrap_err().contains("watches nothing"),
            "a rule that declares nothing refuses"
        );
    }

    /// The case: the payout post, 63.6h on the agent against a 4h bound,
    /// is late; the same step on a person, a step not yet ready, and a
    /// packet inside its bound are not.
    #[test]
    fn only_a_ready_or_active_agent_step_past_the_bound_is_late() {
        let packets = vec![
            payout("late", "2026-09-21T01:10:00Z", "ready", "agent-claude"),
            payout(
                "alias",
                "2026-09-21T01:10:00Z",
                "active",
                "claude@algedonic.dev",
            ),
            payout("person", "2026-09-21T01:10:00Z", "ready", "emp-david"),
            payout("pending", "2026-09-21T01:10:00Z", "pending", "agent-claude"),
            payout("fresh", "2026-09-23T13:00:00Z", "ready", "agent-claude"),
            json!({"id": "ageless", "metadata": {}, "steps": [
                {"id": "x", "spec_slug": "post", "status": "ready", "assignee_id": "agent-claude"}]}),
        ];
        let late = overdue_steps(
            "receive-a-payout",
            &whole(4),
            &packets,
            &Bounds::new(),
            &Held::new(),
            &agents(),
            at(NOW),
        )
        .late;
        let ids: Vec<&str> = late.iter().map(|o| o.packet.as_str()).collect();
        assert_eq!(ids, vec!["late", "alias"], "{late:?}");
        assert_eq!(late[0].step_id, "late-post");
        assert_eq!(late[0].slug, "post");
        assert_eq!(late[0].waited_hours, 62.8);
        assert_eq!(late[0].since, at("2026-09-21T01:10:00Z"));
    }

    /// A packet that moved later reads younger: the wait is measured from
    /// its newest completion, so the alarm can be late but never false.
    #[test]
    fn the_wait_is_measured_from_the_packets_last_movement() {
        let mut p = payout("moved", "2026-09-21T01:10:00Z", "ready", "agent-claude");
        p["steps"][0]["completed_at"] = json!("2026-09-23T14:00:00Z");
        let judged = overdue_steps(
            "receive-a-payout",
            &whole(4),
            &[p],
            &Bounds::new(),
            &Held::new(),
            &agents(),
            at(NOW),
        );
        assert!(judged.late.is_empty(), "{judged:?}");
    }

    /// A payout packet carrying the block 3e486258 carried (backlog
    /// d7c6223c): `waiting_on` another packet, with why, who and when.
    fn blocked(mut p: Json) -> Json {
        let block = boss_jobs::block::block_patch(
            "0c6b001c-eebe-421e-859c-52dc5286d2b4",
            None,
            "David, fcd30538 Q2: the period step waits for the owner deposit to post.",
            "claude-b",
            "2026-09-21T01:15:00Z",
        );
        for (k, v) in block.as_object().unwrap() {
            p["metadata"][k] = v.clone();
        }
        p
    }

    /// THE CASE (backlog d7c6223c). close-a-period 3e486258's `period`
    /// step sat ready on agent-claude 72.9h behind a RECORDED block — David
    /// had answered that it waits for the owner deposit — and the watch,
    /// which never read the block, filed an urgent alarm telling the agent
    /// to do the step that answer forbids. A packet that waits on another
    /// packet is not waiting on its agent: not late, and counted.
    #[test]
    fn a_packet_waiting_on_a_recorded_block_is_not_late() {
        let packets = vec![
            blocked(payout(
                "held",
                "2026-09-21T01:10:00Z",
                "ready",
                "agent-claude",
            )),
            payout("free", "2026-09-21T01:10:00Z", "ready", "agent-claude"),
        ];
        let judged = overdue_steps(
            "receive-a-payout",
            &whole(4),
            &packets,
            &Bounds::new(),
            &Held::new(),
            &agents(),
            at(NOW),
        );
        let ids: Vec<&str> = judged.late.iter().map(|o| o.packet.as_str()).collect();
        assert_eq!(ids, vec!["free"], "{judged:?}");
        assert_eq!(judged.blocked, 1, "the blocked step is counted, not lost");
        // A cleared edge is `""` (block.rs): that packet waits on nothing.
        let mut cleared = payout("cleared", "2026-09-21T01:10:00Z", "ready", "agent-claude");
        cleared["metadata"]["waiting_on"] = json!("");
        let judged = overdue_steps(
            "receive-a-payout",
            &whole(4),
            &[cleared],
            &Bounds::new(),
            &Held::new(),
            &agents(),
            at(NOW),
        );
        assert_eq!(judged.late.len(), 1, "{judged:?}");
        assert_eq!(judged.blocked, 0);
    }

    /// The same packet once its block ends is judged from the END, as the
    /// clear recorded it (`waiting_on_cleared.at`): the hours it spent
    /// waiting on another packet were never the agent's. A clear that
    /// recorded no instant dates nothing, and the wait reads from the
    /// packet's own bounds as before.
    #[test]
    fn a_cleared_block_dates_the_wait_from_its_clearing() {
        let clear = |when: Option<&str>| {
            let mut p = blocked(payout(
                "p1",
                "2026-09-21T01:10:00Z",
                "ready",
                "agent-claude",
            ));
            let patch = boss_jobs::block::clear_patch(&p["metadata"], "deposit posted", "x", when);
            for (k, v) in patch.as_object().unwrap() {
                if v.is_null() {
                    p["metadata"].as_object_mut().unwrap().remove(k);
                } else {
                    p["metadata"][k] = v.clone();
                }
            }
            overdue_steps(
                "receive-a-payout",
                &whole(4),
                &[p],
                &Bounds::new(),
                &Held::new(),
                &agents(),
                at(NOW),
            )
        };
        let recent = clear(Some("2026-09-23T14:00:00Z"));
        assert!(recent.late.is_empty(), "2h since the clear: {recent:?}");
        assert_eq!(recent.blocked, 0);
        let earlier = clear(Some("2026-09-23T10:00:00Z"));
        assert_eq!(earlier.late.len(), 1, "{earlier:?}");
        assert_eq!(earlier.late[0].since, at("2026-09-23T10:00:00Z"));
        assert_eq!(earlier.late[0].waited_hours, 6.0);
        let undated = clear(None);
        assert_eq!(undated.late.len(), 1, "{undated:?}");
        assert_eq!(undated.late[0].since, at("2026-09-21T01:10:00Z"));
        // A packet that moved AFTER the clear reads from its movement.
        let mut moved = blocked(payout(
            "p2",
            "2026-09-21T01:10:00Z",
            "ready",
            "agent-claude",
        ));
        moved["metadata"]["waiting_on"] = json!("");
        moved["metadata"]["waiting_on_cleared"] = json!({"at": "2026-09-22T00:00:00Z"});
        moved["steps"][0]["completed_at"] = json!("2026-09-23T10:30:00Z");
        let judged = overdue_steps(
            "receive-a-payout",
            &whole(4),
            &[moved],
            &Bounds::new(),
            &Held::new(),
            &agents(),
            at(NOW),
        );
        assert_eq!(judged.late[0].since, at("2026-09-23T10:30:00Z"));
    }

    /// End to end: the blocked packet files nothing, and an alarm already
    /// open for its step is withdrawn through the alarm's own triage step,
    /// the way every other end of a wait withdraws one.
    #[tokio::test]
    async fn a_blocked_packet_files_no_alarm_and_withdraws_an_open_one() {
        let held = || {
            listing(vec![blocked(payout(
                "p1",
                "2026-09-21T01:10:00Z",
                "ready",
                "agent-claude",
            ))])
        };
        let stub = listing_stub::serve(vec![
            (AGENTS, agents_listing()),
            (OPEN, held()),
            (P1_EVENTS, no_history()),
            (ALARMS, listing(vec![])),
        ])
        .await;
        handler(&stub).invoke(&args(), &ctx()).await.unwrap();
        assert!(stub.writes().is_empty(), "{:?}", stub.writes());

        let stub = listing_stub::serve(vec![
            (AGENTS, agents_listing()),
            (OPEN, held()),
            (P1_EVENTS, no_history()),
            (ALARMS, listing(vec![alarm_row("p1-post", "open", "ready")])),
        ])
        .await;
        handler(&stub).invoke(&args(), &ctx()).await.unwrap();
        let sent = stub.sent();
        assert_eq!(sent.len(), 2, "the merge, then the flip: {sent:?}");
        assert_eq!(sent[0].0, "PATCH /api/jobs/al-1/steps/al-1-triage/metadata");
        assert_eq!(sent[0].1["cleared_by"], HANDLER);
        assert!(
            sent[0].1["evidence"]
                .as_str()
                .is_some_and(|e| e.contains("waits on a recorded block")),
            "the withdrawal names the block as a reason: {:?}",
            sent[0].1
        );
        assert_eq!(sent[1].0, "PUT /api/jobs/al-1/steps/al-1-triage");
    }

    #[test]
    fn the_alarm_names_the_step_the_packet_the_wait_and_the_bound() {
        let o = &overdue_steps(
            "receive-a-payout",
            &whole(4),
            &[payout(
                "931c3bfe-e483",
                "2026-09-21T01:10:00Z",
                "ready",
                "agent-claude",
            )],
            &Bounds::new(),
            &Held::new(),
            &agents(),
            at(NOW),
        )
        .late[0];
        let body = alarm_body(o, "emp-owner", at(NOW), "r");
        assert_eq!(body["kind"], "backlog-item");
        assert_eq!(body["priority"], "critical");
        assert_eq!(body["owner_id"], "emp-owner");
        let m = &body["metadata"];
        assert_eq!(m[STEP_KEY], "931c3bfe-e483-post");
        assert_eq!(m[PACKET_KEY], "931c3bfe-e483");
        assert_eq!(m[ASSIGNEE_KEY], "agent-claude");
        assert_eq!(m[BOUND_KEY], 4.0);
        assert_eq!(m["bound_source"], "the rule's default for receive-a-payout");
        assert_eq!(m["scope"], SCOPE);
        let title = body["title"].as_str().unwrap();
        assert!(
            title.starts_with("OVERDUE: receive-a-payout `post` has waited 62.8h on agent-claude"),
            "{title}"
        );
        assert!(
            m["detail"].as_str().unwrap().contains("boss orient"),
            "the alarm says where the step is listed"
        );
    }

    // -- end to end, against the stub jobs API ---------------------------

    const AGENTS: &str = "/api/agents";
    const OPEN: &str = "/api/jobs?kind=receive-a-payout&status=open";
    const ALARMS: &str = "/api/jobs?kind=backlog-item&metadata_has=overdue_step";

    fn handler(stub: &listing_stub::Stub) -> Arc<JobsAgentStepOverdue> {
        JobsAgentStepOverdue::new(
            stub.base.clone(),
            Arc::new(boss_core::platform_owner::Fixed("emp-owner".into())),
        )
    }

    fn agents_listing() -> Json {
        listing(vec![
            json!({"id": "agent-claude", "aliases": ["claude@algedonic.dev"]}),
        ])
    }

    #[tokio::test]
    async fn a_late_payout_post_files_one_alarm() {
        let stub = listing_stub::serve(vec![
            (AGENTS, agents_listing()),
            (
                OPEN,
                listing(vec![payout(
                    "p1",
                    "2026-09-21T01:10:00Z",
                    "ready",
                    "agent-claude",
                )]),
            ),
            (P1_EVENTS, no_history()),
            (ALARMS, listing(vec![])),
        ])
        .await;
        handler(&stub).invoke(&args(), &ctx()).await.unwrap();
        let sent = stub.sent();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].0, "POST /api/jobs");
        assert_eq!(sent[0].1["metadata"][STEP_KEY], "p1-post");
    }

    const P1_EVENTS: &str = "/api/jobs/p1/events";

    /// A history with no assignment in it — 931c3bfe's shape: its `post`
    /// was born assigned, so no `step.assigned` row was ever written.
    fn no_history() -> Json {
        json!({ "data": [] })
    }

    /// One alarm per step, ever: an open one is held, and one a person
    /// closed is not re-raised while the step still waits.
    #[tokio::test]
    async fn a_step_already_alarmed_is_not_alarmed_again_in_any_status() {
        for (status, triage) in [("open", "ready"), ("closed", "completed")] {
            let stub = listing_stub::serve(vec![
                (AGENTS, agents_listing()),
                (
                    OPEN,
                    listing(vec![payout(
                        "p1",
                        "2026-09-21T01:10:00Z",
                        "ready",
                        "agent-claude",
                    )]),
                ),
                (P1_EVENTS, no_history()),
                (ALARMS, listing(vec![alarm_row("p1-post", status, triage)])),
            ])
            .await;
            handler(&stub).invoke(&args(), &ctx()).await.unwrap();
            assert!(stub.writes().is_empty(), "{status}: {:?}", stub.writes());
        }
    }

    #[tokio::test]
    async fn a_step_that_no_longer_waits_withdraws_its_open_alarm() {
        let stub = listing_stub::serve(vec![
            (AGENTS, agents_listing()),
            (OPEN, listing(vec![])),
            (ALARMS, listing(vec![alarm_row("p1-post", "open", "ready")])),
        ])
        .await;
        handler(&stub).invoke(&args(), &ctx()).await.unwrap();
        let sent = stub.sent();
        assert_eq!(sent.len(), 2, "the merge, then the flip: {sent:?}");
        assert_eq!(sent[0].0, "PATCH /api/jobs/al-1/steps/al-1-triage/metadata");
        let m = &sent[0].1;
        assert_eq!(m["disposition"], "stale");
        assert_eq!(m["cleared_by"], HANDLER);
        assert!(
            m.get("authority_role").is_none(),
            "the step's own keys are not re-sent: the merge door keeps them"
        );
        assert_eq!(sent[1].0, "PUT /api/jobs/al-1/steps/al-1-triage");
        assert_eq!(sent[1].1, json!({"status": "completed"}));
    }

    #[tokio::test]
    async fn an_empty_agents_registry_is_refused_not_read_as_no_agents() {
        let stub = listing_stub::serve(vec![
            (AGENTS, listing_stub::empty_listing()),
            (
                OPEN,
                listing(vec![payout(
                    "p1",
                    "2026-09-21T01:10:00Z",
                    "ready",
                    "agent-claude",
                )]),
            ),
            (ALARMS, listing(vec![])),
        ])
        .await;
        let err = handler(&stub).invoke(&args(), &ctx()).await.unwrap_err();
        assert!(
            matches!(err, HandlerError::Permanent(ref m) if m.contains("agents")),
            "{err}"
        );
        assert!(stub.writes().is_empty());
    }

    #[tokio::test]
    async fn an_agents_read_with_no_data_array_refuses_by_name() {
        let stub = listing_stub::serve(vec![(AGENTS, listing_stub::no_data_array())]).await;
        listing_stub::assert_refused_by_name(
            handler(&stub).invoke(&args(), &ctx()).await,
            "GET /api/agents",
        );
        assert!(stub.writes().is_empty());
    }

    #[tokio::test]
    async fn a_daily_firing_without_an_instant_is_a_permanent_refusal() {
        let stub = listing_stub::serve(vec![]).await;
        let mut c = ctx();
        c.event_payload = json!({"_day": "2026-09-23"});
        let err = handler(&stub).invoke(&args(), &c).await.unwrap_err();
        assert!(
            matches!(err, HandlerError::Permanent(ref m) if m.contains("_at") && m.contains("hourly")),
            "{err}"
        );
    }

    /// A ship-a-change car whose landed review is owed: proof and review
    /// both ready on the agent, the car last moved when it boarded.
    fn landed_car(id: &str, boarded_at: &str) -> Json {
        json!({
            "id": id, "kind": "ship-a-change", "status": "open",
            "title": format!("fix/{id}"),
            "metadata": {"opened_at": "2026-09-20T00:00:00Z", "merged": "true"},
            "steps": [
                {"id": format!("{id}-review"), "spec_slug": "review", "status": "completed",
                 "completed_at": boarded_at},
                {"id": format!("{id}-proven"), "spec_slug": "proven", "status": "ready",
                 "assignee_id": "agent-claude"},
                {"id": format!("{id}-landed-review"), "spec_slug": "landed-review",
                 "status": "ready", "assignee_id": "agent-claude"},
            ],
        })
    }

    /// A DECLARATION NARROWED TO ONE STEP (backlog c851ed24). Option A
    /// (bd331d38) makes every unheld car owe a `landed-review` after it
    /// lands, and the item it carries closes only when that completes —
    /// so a review nobody dispatches must age into a packet. But the
    /// same car's `proven` step sits on the agent for days honestly
    /// waiting on the world, and a whole-workflow bound would alarm on
    /// every one of them. `watch.<workflow> = "<slug>"` watches that one
    /// step and nothing else on the packet, by the bound its pinned
    /// version declares.
    #[test]
    fn a_narrowed_declaration_watches_only_that_step_by_its_rows_bound() {
        let declared = declarations(&[(
            "watch.ship-a-change".into(),
            Value::String("landed-review".into()),
        )])
        .unwrap();
        let watch = &declared["ship-a-change"];
        assert_eq!(
            watch,
            &Watch {
                only: Some(BTreeSet::from(["landed-review".to_string()])),
                default_hours: None,
            }
        );
        let cars = vec![
            pinned(landed_car("old", "2026-09-22T10:00:00Z"), 17),
            pinned(landed_car("fresh", "2026-09-23T15:00:00Z"), 17),
        ];
        let bounds = pinned_bounds(
            17,
            &spec(&[
                ("proven", None),
                ("review", Some(2.0)),
                ("landed-review", Some(2.0)),
            ]),
        );
        assert_eq!(
            versions_to_read(watch, &cars, &agents()),
            BTreeSet::from([17]),
            "a version is read only for packets holding a watched step"
        );
        let late = overdue_steps(
            "ship-a-change",
            watch,
            &cars,
            &bounds,
            &Held::new(),
            &agents(),
            at(NOW),
        )
        .late;
        let steps: Vec<&str> = late.iter().map(|o| o.step_id.as_str()).collect();
        assert_eq!(
            steps,
            vec!["old-landed-review"],
            "the owed review past its row's two hours, never the proof beside it: {late:?}"
        );
        assert_eq!(late[0].workflow, "ship-a-change");
        assert_eq!(late[0].slug, "landed-review");
        assert_eq!(late[0].bound_hours, 2.0);
        assert_eq!(late[0].bound_source, "duration_hours of ship-a-change v17");
    }

    /// The step-hours form is the copy this collapse removed (backlog
    /// 82007279): refused by name, pointing at the form that replaced it.
    /// A narrowed watch names at least one step, and a workflow is
    /// declared once.
    #[test]
    fn a_step_cannot_carry_its_hours_on_the_rule() {
        let err = declarations(&[("hours.ship-a-change.landed-review".into(), Value::Int(24))])
            .unwrap_err();
        assert!(
            err.contains("duration_hours") && err.contains("watch.ship-a-change"),
            "{err}"
        );
        for bad in [
            Value::String("".into()),
            Value::String("landed-review,".into()),
            Value::Int(24),
        ] {
            let err = declarations(&[("watch.ship-a-change".into(), bad.clone())]).unwrap_err();
            assert!(err.contains("watch.ship-a-change"), "{bad:?}: {err}");
        }
        assert!(
            declarations(&[("watch.".into(), Value::String("post".into()))]).is_err(),
            "a narrowed watch names its workflow"
        );
        let err = declarations(&[
            ("hours.receive-a-payout".into(), Value::Int(4)),
            (
                "watch.receive-a-payout".into(),
                Value::String("post".into()),
            ),
        ])
        .unwrap_err();
        assert!(err.contains("declared twice"), "{err}");
        let two = declarations(&[(
            "watch.publish-to-github".into(),
            Value::String("measure, review".into()),
        )])
        .unwrap();
        assert_eq!(
            two["publish-to-github"].only,
            Some(BTreeSet::from([
                "measure".to_string(),
                "review".to_string()
            ]))
        );
    }

    /// A packet with no pinned version reads no row: a whole-workflow
    /// watch falls back to its default, a narrowed one counts it unjudged.
    #[test]
    fn a_packet_with_no_pinned_version_takes_the_default_or_is_counted() {
        let p = payout("p", "2026-09-21T01:10:00Z", "ready", "agent-claude");
        let whole_wf = overdue_steps(
            "receive-a-payout",
            &whole(4),
            std::slice::from_ref(&p),
            &Bounds::new(),
            &Held::new(),
            &agents(),
            at(NOW),
        );
        assert_eq!(whole_wf.late.len(), 1);
        assert_eq!(whole_wf.unbounded, 0);
        let narrowed = Watch {
            only: Some(BTreeSet::from(["post".to_string()])),
            default_hours: None,
        };
        let judged = overdue_steps(
            "receive-a-payout",
            &narrowed,
            &[p],
            &Bounds::new(),
            &Held::new(),
            &agents(),
            at(NOW),
        );
        assert!(judged.late.is_empty());
        assert_eq!(judged.unbounded, 1);
    }

    /// The shipped rule's declarations parse and name at least the
    /// payout, the case this handler exists for.
    ///
    /// No step's hours are restated on the rule (backlog 82007279): a
    /// narrowed watch NAMES its steps, and each one declares its own
    /// `duration_hours` on the platform row this tree ships — the one
    /// copy of the bound, read off the packet's pinned version. The four
    /// `hours.<workflow>` declarations are the stated default for
    /// instance-only protocols whose rows declare no bound at all (none
    /// lives in this tree to hold them to).
    #[test]
    fn the_shipped_rule_declares_the_payout_post() {
        let raw =
            boss_dispatcher::rules::registry::parse_raw_path(boss_testing::dispatcher_rules_dir())
                .expect("parse the shipped rule registry");
        let rule = raw
            .rules
            .iter()
            .find(|r| r.do_steps.iter().any(|d| d.handler == HANDLER))
            .expect("a shipped rule invokes this handler");
        // Each arg is a literal expression: a quoted string, else a whole
        // number.
        let args: Vec<(String, Value)> = rule
            .do_steps
            .iter()
            .flat_map(|d| d.args.iter())
            .map(|(k, v)| {
                let v = v.trim();
                let value = if v.starts_with('"') {
                    Value::String(v.trim_matches('"').to_string())
                } else {
                    Value::Int(v.parse().unwrap_or(-1))
                };
                (k.clone(), value)
            })
            .collect();
        let declared = declarations(&args).unwrap_or_else(|e| panic!("{}: {e}", rule.name));
        assert!(
            declared.contains_key("receive-a-payout"),
            "{}: {declared:?}",
            rule.name
        );
        let hours_of_a_step: Vec<&str> = args
            .iter()
            .map(|(k, _)| k.as_str())
            .filter(|k| k.strip_prefix("hours.").is_some_and(|w| w.contains('.')))
            .collect();
        assert!(
            hours_of_a_step.is_empty(),
            "a step's bound lives on its protocol row, never restated on the rule: \
             {hours_of_a_step:?}"
        );
        // NARROWED (backlog 9788e22d): no backlog-item declaration HERE,
        // whole or narrowed to a step — every build of every priority
        // would alarm on its wait, and an urgent build whose car waits on
        // its train waits honestly. The urgent ones ARE watched, scoped
        // by priority, by `jobs.urgent_item_watch`, whose own shipped-rule
        // test holds that scope to urgent and emergency.
        assert!(
            !declared.contains_key("backlog-item"),
            "backlog builds are the flat list this alarm exists to stand apart from: {declared:?}"
        );
        assert!(
            raw.rules.iter().any(|r| r
                .do_steps
                .iter()
                .any(|d| d.handler == super::super::jobs_urgent_item_watch::HANDLER)),
            "the only watch on backlog-item claims is the priority-scoped one"
        );
        // Every narrowed watch names agent steps of a platform row that
        // declare their bound — a watched step with no `duration_hours`
        // would be watched by nothing.
        let bundle =
            boss_jobs::seed_loader::load_workflows(boss_jobs::registry::platform_bundle_path())
                .expect("the platform bundle parses");
        let mut watched = Vec::new();
        for (key, value) in &args {
            let Some(workflow) = key.strip_prefix("watch.") else {
                continue;
            };
            let Value::String(slugs) = value else {
                panic!("`{key}` names its steps as a string: {value:?}");
            };
            let row = bundle
                .iter()
                .find(|w| w.kind == workflow)
                .unwrap_or_else(|| panic!("`{key}`: {workflow} ships in the platform bundle"));
            for slug in slugs.split(',').map(str::trim) {
                let step = row
                    .steps
                    .iter()
                    .find(|s| s.title == slug)
                    .unwrap_or_else(|| panic!("`{key}`: {workflow} has a `{slug}` step"));
                assert!(
                    step.agent.is_some(),
                    "`{key}`: `{slug}` is no agent's step — this watch reads agent-held steps"
                );
                assert!(
                    step.duration_hours.is_some_and(|h| h > 0.0),
                    "`{key}`: `{slug}` declares no duration_hours on {workflow}, so the watch \
                     naming it judges nothing"
                );
                watched.push(format!("{workflow}.{slug}"));
            }
        }
        // The owed landed review is watched, and ONLY that step of a car
        // — a whole-ship-a-change bound would alarm on every honest
        // proof wait (backlog c851ed24).
        assert!(
            watched.iter().any(|w| w == "ship-a-change.landed-review"),
            "{}: {watched:?}",
            rule.name
        );
        assert!(
            !args.iter().any(|(k, _)| k == "hours.ship-a-change"),
            "a car's proof waits on the world; only its owed review is watched"
        );
    }

    // -- the bound is the pinned protocol's (backlog 82007279) -------------

    const CARS: &str = "/api/jobs?kind=ship-a-change&status=open";
    const CAR_SPEC_16: &str = "/api/workflows/ship-a-change/versions/16";
    const CAR_SPEC_17: &str = "/api/workflows/ship-a-change/versions/17";
    const PAYOUT_V1: &str = "/api/workflows/receive-a-payout/versions/1";
    const PAYOUT_V2: &str = "/api/workflows/receive-a-payout/versions/2";

    /// A workflow version body whose named steps declare (or do not) a
    /// `duration_hours`.
    fn spec(steps: &[(&str, Option<f64>)]) -> Json {
        let steps: Vec<Json> = steps
            .iter()
            .map(|(title, hours)| match hours {
                Some(h) => json!({"title": title, "duration_hours": h}),
                None => json!({"title": title}),
            })
            .collect();
        json!({"steps": steps})
    }

    fn pinned(mut job: Json, version: i64) -> Json {
        job["workflow_version"] = json!(version);
        job
    }

    fn watch_landed_review() -> Vec<(String, Value)> {
        vec![(
            "watch.ship-a-change".to_string(),
            Value::String("landed-review".into()),
        )]
    }

    /// THE COLLAPSE. A landed car's owed review declares 2.0 hours on the
    /// ship-a-change version the car is pinned to, and the rule names the
    /// step without restating its hours: held three hours by the agent,
    /// five after boarding, it is late, and the alarm carries the row's
    /// bound. The proof beside it is not watched.
    #[tokio::test]
    async fn a_watched_step_is_judged_by_its_pinned_versions_duration_hours() {
        let stub = listing_stub::serve(vec![
            (AGENTS, agents_listing()),
            (
                CARS,
                listing(vec![pinned(landed_car("c1", "2026-09-23T11:00:00Z"), 17)]),
            ),
            (
                CAR_SPEC_17,
                spec(&[("proven", None), ("landed-review", Some(2.0))]),
            ),
            (
                C1_EVENTS,
                history(&[("c1-landed-review", "2026-09-23T13:00:00Z", "agent-claude")]),
            ),
            (ALARMS, listing(vec![])),
        ])
        .await;
        handler(&stub)
            .invoke(&watch_landed_review(), &ctx())
            .await
            .unwrap();
        let sent = stub.sent();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].1["metadata"][STEP_KEY], "c1-landed-review");
        assert_eq!(sent[0].1["metadata"][BOUND_KEY], 2.0);
    }

    const C1_EVENTS: &str = "/api/jobs/c1/events";

    /// A packet's history holding one `step.assigned.<kind>` row per
    /// (step, instant, assignee), oldest first, as `GET /api/jobs/{id}/
    /// events` answers it, behind a step-ready row for each step.
    fn history(assigned: &[(&str, &str, &str)]) -> Json {
        let rows: Vec<Json> = assigned
            .iter()
            .flat_map(|(step, at, who)| {
                [
                    json!({"kind": "step.ready.task", "at": "2026-09-23T10:59:00Z",
                           "step_id": step, "payload": {"step_id": step}}),
                    json!({"kind": "step.assigned.task", "at": at, "step_id": step,
                           "payload": {"step_id": step, "assignee_id": who}}),
                ]
            })
            .collect();
        json!({ "data": rows })
    }

    /// B1 of review d1581351. A landed review waits UNHELD in the station
    /// for hours after its car boards — the unheld watch owns that wait,
    /// against the same row bound, from the ready flip — and only then
    /// does a reviewer take it. Dated from the car's boarding, the first
    /// tick after the take would file an urgent alarm blaming the agent
    /// for the queue: measured on 80 completed landed reviews, 70 waited
    /// past two hours from the packet's last movement and 29 from their
    /// assignment. So an agent-held step's wait starts no earlier than
    /// the instant it was assigned: boarded five hours ago, taken half an
    /// hour ago, it is on time.
    #[tokio::test]
    async fn a_step_taken_late_is_judged_from_its_assignment_not_the_queue() {
        let stub = listing_stub::serve(vec![
            (AGENTS, agents_listing()),
            (
                CARS,
                listing(vec![pinned(landed_car("c1", "2026-09-23T11:00:00Z"), 17)]),
            ),
            (CAR_SPEC_17, spec(&[("landed-review", Some(2.0))])),
            (
                C1_EVENTS,
                history(&[
                    ("c1-landed-review", "2026-09-23T11:05:00Z", "agent-codex"),
                    ("c1-landed-review", "2026-09-23T15:30:00Z", "agent-claude"),
                ]),
            ),
            (ALARMS, listing(vec![])),
        ])
        .await;
        handler(&stub)
            .invoke(&watch_landed_review(), &ctx())
            .await
            .unwrap();
        assert!(stub.writes().is_empty(), "{:?}", stub.writes());
    }

    /// The hold's start is the NEWEST assignment naming the step — a
    /// reassignment restarts it, another step's does not — and a history
    /// with none answers None only when the read held all of it. A full
    /// window naming none means the hold began before its oldest row, so
    /// that row is the bound: later than the truth, never earlier.
    #[test]
    fn a_hold_starts_at_the_newest_assignment_of_that_step() {
        let rows = history(&[
            ("s", "2026-09-23T11:05:00Z", "agent-codex"),
            ("s", "2026-09-23T15:30:00Z", "agent-claude"),
            ("other", "2026-09-23T15:50:00Z", "agent-claude"),
        ]);
        let rows = rows["data"].as_array().unwrap();
        assert_eq!(assigned_since(rows, "s"), Some(at("2026-09-23T15:30:00Z")));
        assert_eq!(assigned_since(rows, "never"), None);
        let full: Vec<Json> = (0..EVENT_WINDOW)
            .map(|i| {
                json!({"kind": "jobs.step.updated", "step_id": "x",
                       "at": format!("2026-09-23T{:02}:00:00Z", 10 + i.min(5))})
            })
            .collect();
        assert_eq!(
            assigned_since(&full, "s"),
            Some(at("2026-09-23T10:00:00Z")),
            "a truncated history vouches only for its oldest row"
        );
    }

    /// The same step held past its bound alarms, and says when the hold
    /// began — the assignment, not the boarding.
    #[tokio::test]
    async fn a_step_held_past_its_bound_alarms_from_its_assignment() {
        let stub = listing_stub::serve(vec![
            (AGENTS, agents_listing()),
            (
                CARS,
                listing(vec![pinned(landed_car("c1", "2026-09-23T11:00:00Z"), 17)]),
            ),
            (CAR_SPEC_17, spec(&[("landed-review", Some(2.0))])),
            (
                C1_EVENTS,
                history(&[("c1-landed-review", "2026-09-23T13:00:00Z", "agent-claude")]),
            ),
            (ALARMS, listing(vec![])),
        ])
        .await;
        handler(&stub)
            .invoke(&watch_landed_review(), &ctx())
            .await
            .unwrap();
        let sent = stub.sent();
        assert_eq!(sent.len(), 1, "{sent:?}");
        let m = &sent[0].1["metadata"];
        assert_eq!(m["waiting_since"], "2026-09-23T13:00:00+00:00");
        assert_eq!(m[WAITED_KEY], 3.0);
    }

    /// A narrowed watch has no default: a car pinned to a version whose
    /// step declares no bound is not judged, however long it has waited
    /// — the row says nothing, and the rule no longer speaks for it.
    #[tokio::test]
    async fn a_watched_step_whose_pinned_version_declares_no_bound_is_not_judged() {
        let stub = listing_stub::serve(vec![
            (AGENTS, agents_listing()),
            (
                CARS,
                listing(vec![pinned(landed_car("c0", "2026-09-20T11:00:00Z"), 16)]),
            ),
            (
                CAR_SPEC_16,
                spec(&[("proven", None), ("landed-review", None)]),
            ),
            (ALARMS, listing(vec![])),
        ])
        .await;
        handler(&stub)
            .invoke(&watch_landed_review(), &ctx())
            .await
            .unwrap();
        assert!(stub.writes().is_empty(), "{:?}", stub.writes());
    }

    /// A whole-workflow declaration's hours are the STATED DEFAULT, for a
    /// step whose pinned version declares no bound. A step whose version
    /// does is judged by its own: the post on a v2 payout declaring four
    /// hours is late at five though the rule says 24, and the v1 payout
    /// beside it, declaring nothing, is on time under the default.
    #[tokio::test]
    async fn a_declared_duration_wins_over_the_rules_default() {
        let stub = listing_stub::serve(vec![
            (AGENTS, agents_listing()),
            (
                OPEN,
                listing(vec![
                    pinned(
                        payout("v1", "2026-09-23T11:00:00Z", "ready", "agent-claude"),
                        1,
                    ),
                    pinned(
                        payout("v2", "2026-09-23T11:00:00Z", "ready", "agent-claude"),
                        2,
                    ),
                ]),
            ),
            (PAYOUT_V1, spec(&[("post", None)])),
            (PAYOUT_V2, spec(&[("post", Some(4.0))])),
            ("/api/jobs/v2/events", no_history()),
            (ALARMS, listing(vec![])),
        ])
        .await;
        handler(&stub)
            .invoke(
                &[("hours.receive-a-payout".to_string(), Value::Int(24))],
                &ctx(),
            )
            .await
            .unwrap();
        let sent = stub.sent();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].1["metadata"][STEP_KEY], "v2-post");
        assert_eq!(sent[0].1["metadata"][BOUND_KEY], 4.0);
    }

    // -- an episode the machine withdrew is over (review 677d1c9e P1) -----

    fn ctx_at(at: &str) -> InvocationContext {
        InvocationContext {
            event_payload: json!({"_day": &at[..10], "_at": at}),
            triggering_event_id: format!("clock-tick:{at}"),
            ..ctx()
        }
    }

    /// The landed review of car c1, boarded 13:00, as each tick reads it.
    fn review_state(status: &str, assignee: Option<&str>) -> Json {
        let mut car = pinned(landed_car("c1", "2026-09-23T13:00:00Z"), 17);
        car["steps"][2]["status"] = json!(status);
        car["steps"][2]["assignee_id"] = json!(assignee);
        car
    }

    /// Ticks one and two of the race, against the stub API: a nomination
    /// at 13:50 is two hours old at the 16:00 tick under v17's 2.0-hour
    /// bound and alarms; the return rule's own 120-minute bound hands it
    /// back to the station, and the 17:00 tick withdraws that alarm.
    /// Answers the withdrawal's merge body, as the handler wrote it.
    async fn a_nomination_alarmed_then_withdrawn() -> Json {
        let first = listing_stub::serve(vec![
            (AGENTS, agents_listing()),
            (
                CARS,
                listing(vec![review_state("ready", Some("agent-claude"))]),
            ),
            (CAR_SPEC_17, spec(&[("landed-review", Some(2.0))])),
            (
                C1_EVENTS,
                history(&[("c1-landed-review", "2026-09-23T13:50:00Z", "agent-claude")]),
            ),
            (ALARMS, listing(vec![])),
        ])
        .await;
        handler(&first)
            .invoke(&watch_landed_review(), &ctx_at("2026-09-23T16:00:00+00:00"))
            .await
            .unwrap();
        let sent = first.sent();
        assert_eq!(sent.len(), 1, "16:00 alarms the nomination: {sent:?}");
        assert_eq!(sent[0].0, "POST /api/jobs");

        let second = listing_stub::serve(vec![
            (AGENTS, agents_listing()),
            (CARS, listing(vec![review_state("ready", None)])),
            (
                ALARMS,
                listing(vec![alarm_row("c1-landed-review", "open", "ready")]),
            ),
        ])
        .await;
        handler(&second)
            .invoke(&watch_landed_review(), &ctx_at("2026-09-23T17:00:00+00:00"))
            .await
            .unwrap();
        let sent = second.sent();
        assert_eq!(
            sent.len(),
            2,
            "17:00 withdraws it, merge then flip: {sent:?}"
        );
        assert_eq!(sent[0].0, "PATCH /api/jobs/al-1/steps/al-1-triage/metadata");
        assert_eq!(sent[1].1, json!({"status": "completed"}));
        sent[0].1.clone()
    }

    /// Tick three: a reviewer claims the review at 17:05 and still holds
    /// it ACTIVE at 22:00, nearly three hours past its two, while the
    /// alarm history holds `closed`, the alarm row as the dedup read
    /// answers it.
    async fn the_later_claim_judged(closed: Json) -> listing_stub::Stub {
        let stub = listing_stub::serve(vec![
            (AGENTS, agents_listing()),
            (
                CARS,
                listing(vec![review_state("active", Some("agent-claude"))]),
            ),
            (CAR_SPEC_17, spec(&[("landed-review", Some(2.0))])),
            (
                C1_EVENTS,
                history(&[
                    ("c1-landed-review", "2026-09-23T13:50:00Z", "agent-claude"),
                    ("c1-landed-review", "2026-09-23T17:05:00Z", "agent-claude"),
                ]),
            ),
            (ALARMS, listing(vec![closed])),
        ])
        .await;
        handler(&stub)
            .invoke(&watch_landed_review(), &ctx_at("2026-09-23T22:00:00+00:00"))
            .await
            .unwrap();
        stub
    }

    /// The actor the jobs API stamps as `completed_by` on a step this
    /// rule's dispatcher write completes (`automation:rule:<name>`, the
    /// spelling `sweep_judge_report` and `jobs_release_on_review` name).
    const RULE_ACTOR: &str = "automation:rule:agent-held-real-work-is-watched-hourly";

    /// The closed alarm row whose triage holds `fields` over its own keys,
    /// completed by `by` (`None`: a row that carries no stamp).
    fn closed_alarm(fields: &Json, by: Option<&str>) -> Json {
        let mut row = alarm_row("c1-landed-review", "closed", "completed");
        row["steps"][0]["completed_by"] = json!(by);
        let triage = &mut row["steps"][0]["metadata"];
        for (k, v) in fields.as_object().unwrap() {
            triage[k] = v.clone();
        }
        row
    }

    /// P1 of review 677d1c9e. On a car pinned to v17, landed-review's 2.0
    /// hours overlap the return rule's 120-minute nomination bound, so a
    /// nomination can be alarmed at one tick and withdrawn by THIS
    /// handler at the next. Until this fix that withdrawn alarm sat in
    /// the every-status dedup read and silenced the step for good: the
    /// later genuine claim, held past its bound, filed nothing. The
    /// machine's own withdrawal ends an episode, it does not settle the
    /// step: the claim alarms, dated from the claim, and the withdrawn
    /// alarm stays on the record as it was written.
    #[tokio::test]
    async fn reviewer_a_machine_withdrawn_nomination_alarm_does_not_silence_a_later_claim() {
        let withdrawal = a_nomination_alarmed_then_withdrawn().await;
        assert_eq!(withdrawal["cleared_by"], HANDLER);
        assert_eq!(withdrawal["disposition"], "stale");
        let third = the_later_claim_judged(closed_alarm(&withdrawal, Some(RULE_ACTOR))).await;
        let sent = third.sent();
        assert_eq!(sent.len(), 1, "the later claim alarms: {sent:?}");
        assert_eq!(sent[0].0, "POST /api/jobs");
        let m = &sent[0].1["metadata"];
        assert_eq!(m[STEP_KEY], "c1-landed-review");
        assert_eq!(m["waiting_since"], "2026-09-23T17:05:00+00:00");
        assert_eq!(m[WAITED_KEY], 4.9);
    }

    /// The control: the same sequence, but a PERSON closed the alarm —
    /// with the same `stale` disposition the machine writes, and no
    /// `cleared_by`. A person's close is final, so the later claim files
    /// nothing. What separates the two is who cleared it, never the
    /// disposition, and never the alarm being closed.
    #[tokio::test]
    async fn a_person_closed_alarm_still_silences_a_later_claim() {
        let third = the_later_claim_judged(closed_alarm(
            &json!({
                "disposition": "stale",
                "evidence": "Read it: the reviewer has this in hand; no alarm wanted.",
            }),
            Some("emp-person"),
        ))
        .await;
        assert!(third.writes().is_empty(), "{:?}", third.writes());
    }

    /// P2 of review f65ccbd3. The machine's withdrawal is two writes: the
    /// merge that stamps `cleared_by`, then the flip (`common::
    /// complete_step`). When the flip fails, the alarm stays OPEN with the
    /// marker already on its triage; a person who later reads it and
    /// closes it is stamped `completed_by` by the API, and the merge door
    /// keeps the machine's keys beside that stamp. The marker records the
    /// machine's intent; only the completion stamp says who ended the
    /// alarm, and here it was a person — so the alarm still speaks for the
    /// step and the later claim files nothing.
    #[tokio::test]
    async fn reviewer_f65_person_completion_after_interrupted_withdrawal_still_suppresses() {
        let withdrawal = a_nomination_alarmed_then_withdrawn().await;
        assert_eq!(withdrawal["cleared_by"], HANDLER);
        let third = the_later_claim_judged(closed_alarm(&withdrawal, Some("emp-person"))).await;
        assert!(third.writes().is_empty(), "{:?}", third.writes());
    }

    /// The stamp is read through the executor-kind mapping, so the
    /// dispatcher's spelling (measured on the live withdrawals 84858873
    /// and 77e2bcf6, 2026-11-23) and its legacy `rule:<name>` both read
    /// as the machine; the marker on an OPEN alarm is never a withdrawal.
    #[test]
    fn a_withdrawal_is_the_marker_on_a_step_an_automaton_completed() {
        let marked = |by: &str| closed_alarm(&json!({"cleared_by": HANDLER}), Some(by));
        assert!(withdrawn_by_this_handler(&marked(RULE_ACTOR)));
        assert!(withdrawn_by_this_handler(&marked(
            "rule:agent-held-real-work-is-watched-hourly"
        )));
        for by in ["emp-person", "agent-claude", "claude:opus-5-5", " "] {
            assert!(!withdrawn_by_this_handler(&marked(by)), "{by}");
        }
        let mut open = marked(RULE_ACTOR);
        open["status"] = json!("open");
        assert!(!withdrawn_by_this_handler(&open));
    }

    /// The same for an agent's close (a robot's judgement, not this rule),
    /// and for a row whose triage carries the marker but no completion
    /// stamp at all: absent proof that the machine ended the alarm, it
    /// suppresses, as every closed alarm did before review 677d1c9e.
    #[tokio::test]
    async fn a_marked_alarm_closed_by_anyone_but_an_automaton_still_suppresses() {
        let withdrawal = a_nomination_alarmed_then_withdrawn().await;
        for by in [Some("agent-claude"), None] {
            let third = the_later_claim_judged(closed_alarm(&withdrawal, by)).await;
            assert!(third.writes().is_empty(), "{by:?}: {:?}", third.writes());
        }
    }

    #[test]
    fn the_handler_is_registered_under_its_name() {
        let h = JobsAgentStepOverdue::new(
            "http://unused",
            Arc::new(boss_core::platform_owner::Fixed("emp-owner".into())),
        );
        assert_eq!(h.name(), HANDLER);
        assert!(
            crate::cascade::handler_emits().contains_key(HANDLER),
            "the cascade table knows what this handler emits"
        );
    }
}
