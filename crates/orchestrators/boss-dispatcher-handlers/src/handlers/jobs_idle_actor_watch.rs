//! `jobs.idle_actor_watch` — an actor that holds READY urgent
//! nominations and has run nothing for a bound is an alarm that names
//! the actor, the work it holds, and how long it has been silent
//! (backlog 861360bc).
//!
//! THE CASE. Measured 2026-10-19 13:47Z by the conductor: from 12:52Z
//! to 13:40Z agent-claude-b had no open agent-run while four urgent
//! build steps were READY and nominated to it (f17627b6, 870dbfe4,
//! bbc13a4e, 3e2c8ddc, all nominated on 10-18), beside 16 ready
//! reviews and 45 ready triages. Nothing fired; David noticed the yard
//! was still. The session had stopped on a time-boxed chat order — the
//! cause half is backlog 37e3295c (the working window as packet data);
//! this is the detection half, because a factory can also go dark on a
//! session end, a crash or a context loss, none of which says so.
//!
//! WHY NO NEIGHBOUR COVERED IT. `an-urgent-item-is-released-when-unrun-
//! and-rescoped-when-long` reads a CLAIMED (active) urgent build with no
//! run, and an item open for days; a READY nomination nobody has claimed
//! is neither. `agent-held-real-work-is-watched-hourly` leaves
//! `backlog-item` undeclared on purpose. And both are keyed by the STEP:
//! the defect here is a property of the ACTOR — one alarm per idle
//! actor, never one per held step (four alarms for one stopped session
//! is the flat list shouted).
//!
//! THE CONDITION, per registered agent (every spelling the agents
//! registry ties to it):
//!   - it holds at least one READY step on an open packet whose priority
//!     the rule's `priorities` names (the shipped rule: urgent,
//!     emergency, read as the Critical band both migrate into, review
//!     6108c1ac A4) — read from the actor's own queue
//!     (`/api/jobs/assignments?assignee_id=`), so a nomination on any
//!     kind counts, not only backlog builds;
//!   - NO agent-run of it is open (an open run is the actor working, and
//!     the watch is silent — packet check "silent while any run of the
//!     actor is open");
//!   - NO agent-run of it moved within `idle_minutes` — no run opened (a
//!     run's `claimed` trigger completes at dispatch) and none closed,
//!     read with `step_completed_since`, so a run that closed a minute
//!     ago holds the alarm whichever run was admitted last;
//!   - NO alarm of this rule for the actor is OPEN and unrecovered.
//!     Agent-run movement or vanished actionable nominations start its
//!     shared recovery hold (595e32f6); a relapse appends to that alarm,
//!     and only the quiet window withdraws it. A closed alarm answers
//!     for the nominations it named inside the rule's `refile_hours`
//!     (`alarm_item::answered`, backlog e83a95c6); a changed set, or a
//!     passed bound, files again.
//!   - only actionable nominations count: outcomes and steps declared
//!     human-only never count. Structured STEP waiting_on
//!     {on,id,since,why} skips a registered person or eligible open packet
//!     inside the declared wait bound from an immutable server observation.
//!     Rewrites, self-packets and work-sessions never suppress. Versions
//!     without a declared bound never suppress waits. Unknown,
//!     malformed, future-stamped and unread waits remain actionable.
//!   - a nomination whose PACKET waits on an open packet (`boss block`,
//!     the job's own `waiting_on`), or whose build an open car already
//!     carries, is nobody's idle work either (`open_work`, backlog
//!     e83a95c6). A blocker that closed, a car owed a repair, and a read
//!     that failed each leave it counted.
//!
//! IT CARRIES THE CAUSE, NOT THE SYMPTOM. The alarm names the actor,
//! every ready urgent nomination (packet, step, when and by whom it was
//! nominated, oldest first), the actor's newest run and when it last
//! moved, and its open work-session's `last_active_at` — or that it has
//! no open session, which is itself the answer to "why".
//!
//! IT DOES NOT REPORT THROUGH ITS SUBJECT. The dispatcher's clock reads
//! the record; nothing here waits on the idle actor, its session or its
//! hooks. The alarm is owned by the platform owner and assigned to
//! nobody — routing it to the actor that stopped would be an alarm only
//! the silent can read. And because a step assigned to nobody pages
//! nobody, the platform owner is TOLD: a `direct` inbox message beside
//! the filing, re-sent under the same collapsing id while the alarm is
//! open (`common::tell_owner`, backlog 35dabc3d — on 2026-11-17 two such
//! alarms fired inside a seven-hour stall and their only reader was the
//! coordinator session that had stopped).
//!
//! It files and never routes: no nomination is released or moved, no
//! run is opened. Those are the coordinator's acts, made on a read of
//! the alarm.

use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use boss_dispatcher::rules::expr::Value;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext, arg};
use boss_jobs::channels::InputChannel;
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value as Json, json};

use super::alarm_item::{self, Occurrence, Raised};
use super::common::{
    Failures, Hold, api_client, complete_step, declared_band, dispatcher_actor_header,
    empty_roster_refusal, get_json, held_evidence, hold, hold_end_note, hold_note, hold_priority,
    hold_window, in_declared_bands, jobs_where_slim, owner_for_filing, recovery_note, retraction,
    rows_or_refuse, tell_owner, told_recovered, with_lane, with_note, withdrawal_fields,
    write_json,
};
use super::jobs_age_out_step::last_moved;
use super::open_work::{Carried, OpenWork, changes_note, names};

/// The handler's registered name.
pub const HANDLER: &str = "jobs.idle_actor_watch";

/// The alarm's dedup key: the agent id it names. Read with
/// `metadata_has` over OPEN backlog items; a closed one only answers for
/// the set it named, inside the rule's bound (`alarm_item::is_answered`).
pub const ACTOR_KEY: &str = "idle_actor";

/// The `scope` every alarm this handler files carries.
pub const SCOPE: &str = "idle-actor-holding-urgent-work";

/// Recovery provenance on the existing alarm (595e32f6, part 1).
pub const CLEARED_BY: &str = HANDLER;

/// The run kind, and the key on it naming the actor it signs as
/// (infra/platform/workflows/agent-run.toml: `agent`).
const RUN_KIND: &str = "agent-run";
const RUN_AGENT: &str = "agent";

/// The session kind, the key naming its actor, and its heartbeat
/// (infra/platform/workflows/work-session.toml).
const SESSION_KIND: &str = "work-session";
const SESSION_ACTOR: &str = "actor";
const HEARTBEAT: &str = "last_active_at";

/// The step key `boss step nominate` writes (boss-cli `nominate_step`).
const NOMINATION: &str = "nomination_requested";

/// The jobs API's own page ceiling for a queue read (boss-jobs
/// `http::MAX_LIMIT`). A queue that fills it or says truncated is
/// unknown: it can never establish that nominations vanished.
const QUEUE_LIMIT: usize = 1000;

/// The key the schedule runner writes the firing instant under.
const TICK_AT: &str = "_at";

/// One immutable original per nominated step, preserved by the existing record door.
const WAIT_RECORD: &str = "idle_actor_watch_first_wait";

#[cfg(test)]
mod wire_tests;

/// The rule's declaration.
#[derive(Debug, Clone, PartialEq)]
pub struct Bounds {
    pub priorities: BTreeSet<String>,
    pub idle_minutes: i64,
    pub person_wait_minutes: Option<i64>,
    pub wait_minutes: Option<i64>,
    pub hold_window: Duration,
    /// How long a closed alarm answers for the set it named.
    pub refile: Option<Duration>,
}

/// Parse the rule's args. Both are required; a malformed one refuses by
/// name — a watch reading nothing is a watch that is not running.
pub fn bounds(args: &[(String, Value)]) -> Result<Bounds, String> {
    let priorities: BTreeSet<String> = match arg(args, "priorities") {
        Some(Value::String(s)) => s
            .split(',')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect(),
        Some(other) => {
            return Err(format!(
                "`priorities` must be a comma-separated string of job priorities, got a {} \
                 ({other:?})",
                other.kind()
            ));
        }
        None => return Err("`priorities` is not declared on the rule".into()),
    };
    if priorities.is_empty() {
        return Err("`priorities` names no priority — the watch would read nothing".into());
    }
    // A word that names no band would match nothing — a watch that is
    // not running — so it refuses by name (`common::declared_band`).
    if let Some(bad) = priorities.iter().find(|p| declared_band(p).is_none()) {
        return Err(format!(
            "`priorities` names `{bad}`, which is neither a priority band nor a word one \
             absorbs — it would match no step"
        ));
    }
    let idle_minutes = match arg(args, "idle_minutes") {
        Some(Value::Int(n)) if *n > 0 => *n,
        Some(other) => {
            return Err(format!(
                "`idle_minutes` must be a positive whole number, got a {} ({other:?})",
                other.kind()
            ));
        }
        None => {
            return Err(
                "`idle_minutes` is not declared on the rule — the bound is the rule's to state"
                    .into(),
            );
        }
    };
    let person_wait_minutes = match arg(args, "person_wait_minutes") {
        None => None,
        Some(Value::Int(n)) if *n > 0 && Duration::try_minutes(*n).is_some() => Some(*n),
        Some(_) => return Err("`person_wait_minutes` must be positive whole minutes".into()),
    };
    let wait_minutes = match arg(args, "wait_minutes") {
        None => None,
        Some(Value::Int(n)) if *n > 0 && Duration::try_minutes(*n).is_some() => Some(*n),
        Some(_) => return Err("`wait_minutes` must be positive whole minutes".into()),
    };
    Ok(Bounds {
        priorities,
        idle_minutes,
        person_wait_minutes,
        wait_minutes,
        hold_window: hold_window(args)?,
        refile: alarm_item::refile_bound(args)?,
    })
}

/// One registered agent and every spelling the registry ties to it.
#[derive(Debug, Clone, PartialEq)]
pub struct Actor {
    pub id: String,
    pub spellings: BTreeSet<String>,
}

/// The agents registry's rows as actors — id plus aliases, each actor
/// once.
pub fn actors(agents: &[Json]) -> Vec<Actor> {
    agents
        .iter()
        .filter_map(|a| {
            let id = a
                .get("id")
                .and_then(Json::as_str)
                .filter(|s| !s.is_empty())?;
            let spellings = std::iter::once(id.to_string())
                .chain(
                    a.get("aliases")
                        .and_then(Json::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(Json::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                )
                .collect();
            Some(Actor {
                id: id.to_string(),
                spellings,
            })
        })
        .collect()
}

fn text<'a>(v: &'a Json, k: &str) -> &'a str {
    v.get(k).and_then(Json::as_str).unwrap_or("")
}

fn instant(v: Option<&Json>) -> Option<DateTime<Utc>> {
    v.and_then(Json::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|t| t.with_timezone(&Utc))
}

use boss_jobs::step_wait::{Declaration as WaitingOn, Target as WaitTarget};

trait ObservedWait {
    fn observed_active(&self, original: &Json, now: DateTime<Utc>, b: &Bounds) -> bool;
}
impl ObservedWait for WaitingOn {
    fn observed_active(&self, original: &Json, now: DateTime<Utc>, b: &Bounds) -> bool {
        let Some(first) = instant(original.get("observed_at")) else {
            return false;
        };
        first <= now
            && self.since <= now
            && original.get("waiting_on").and_then(Self::parse).as_ref() == Some(self)
            && b.wait_minutes
                .or(b.person_wait_minutes)
                .and_then(Duration::try_minutes)
                .is_some_and(|bound| now - first < bound)
    }
}

/// One READY step on a watched-priority packet, held by the actor.
#[derive(Debug, Clone, PartialEq)]
pub struct Nomination {
    pub packet: String,
    pub packet_title: String,
    pub priority: String,
    pub step_id: String,
    pub slug: String,
    pub assignee: String,
    /// `nomination_requested.at`, when the step carries one naming this
    /// holder. A step assigned some other way carries none.
    pub nominated_at: Option<DateTime<Utc>>,
    pub nominated_by: Option<String>,
    waiting_on: Option<WaitingOn>,
    /// The step's `returned_for_changes` note, null without one.
    returned: Json,
}

impl Nomination {
    /// What makes this nomination the same one at the next reading: its
    /// step and when it was given. Nominated anew, it is another.
    fn member(&self) -> String {
        format!("{}@{}", self.step_id, stamp(self.nominated_at))
    }
}

/// The actor's ready nominations of a watched priority, OLDEST first
/// (an unstamped one after every stamped one, then by packet id). Pure.
/// `rows` is the queue read (`AssignmentRow`s): the packet's priority
/// and the whole step ride on each row.
pub fn nominations(rows: &[Json], actor: &Actor, b: &Bounds) -> Vec<Nomination> {
    let mut out: Vec<Nomination> = rows
        .iter()
        .filter_map(|r| {
            // The packet's priority as served, word or number (design
            // 67f17da0 D3), watched when its number falls in a band the
            // rule declares — a Critical 750 like an urgent 800 (review
            // 6108c1ac A4) — and spelt for the alarm as served.
            if !in_declared_bands(&r["priority"], &b.priorities) {
                return None;
            }
            let priority = boss_core::priority::spelt(&r["priority"])?;
            let step = r.get("step")?;
            let assignee = text(step, "assignee_id");
            if text(step, "status") != "ready"
                || !actor.spellings.contains(assignee)
                || text(step, "kind") == "outcome"
                || boss_jobs::human_only::declared(&step["metadata"])
            {
                return None;
            }
            let nomination = step
                .pointer(&format!("/metadata/{NOMINATION}"))
                .filter(|n| text(n, "assignee_id") == assignee);
            Some(Nomination {
                packet: text(r, "job_id").to_string(),
                packet_title: text(r, "job_title").to_string(),
                priority,
                step_id: text(step, "id").to_string(),
                slug: text(step, "spec_slug").to_string(),
                assignee: assignee.to_string(),
                nominated_at: instant(nomination.and_then(|n| n.get("at"))),
                nominated_by: nomination
                    .map(|n| text(n, "by"))
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                waiting_on: step
                    .pointer("/metadata/waiting_on")
                    .and_then(WaitingOn::parse),
                returned: changes_note(step),
            })
        })
        .collect();
    out.sort_by(|a, b| {
        (a.nominated_at.is_none(), a.nominated_at, &a.packet).cmp(&(
            b.nominated_at.is_none(),
            b.nominated_at,
            &b.packet,
        ))
    });
    out.dedup_by(|a, b| a.step_id == b.step_id);
    out
}

/// The actor's newest run, as the alarm names it.
#[derive(Debug, Clone, PartialEq)]
pub struct LastRun {
    pub id: String,
    pub packet: String,
    pub status: String,
    pub opened_at: Option<DateTime<Utc>>,
    /// The newest step completion on it — its close, for a closed run.
    pub last_moved: Option<DateTime<Utc>>,
}

/// The newest of the runs read (by last movement), or `None`.
pub fn last_run(runs: &[Json]) -> Option<LastRun> {
    runs.iter()
        .map(|r| LastRun {
            id: text(r, "id").to_string(),
            packet: r
                .pointer("/metadata/packet")
                .and_then(Json::as_str)
                .unwrap_or("")
                .to_string(),
            status: text(r, "status").to_string(),
            opened_at: instant(r.pointer("/metadata/opened_at")),
            last_moved: last_moved(r, None),
        })
        .max_by_key(|r| r.last_moved)
}

/// The actor's open session, as the alarm names it: the newest
/// heartbeat across its open work-sessions.
#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    pub id: String,
    pub last_active_at: Option<DateTime<Utc>>,
}

pub fn open_session(sessions: &[Json]) -> Option<Session> {
    sessions
        .iter()
        .filter(|s| text(s, "status") == "open")
        .map(|s| Session {
            id: text(s, "id").to_string(),
            last_active_at: instant(s.pointer(&format!("/metadata/{HEARTBEAT}"))),
        })
        .max_by_key(|s| s.last_active_at)
}

/// Every actor an open run names, as the registry's id.
pub fn running(open_runs: &[Json], actors: &[Actor]) -> BTreeSet<String> {
    open_runs
        .iter()
        .filter(|r| text(r, "status") == "open")
        .filter_map(|r| {
            r.pointer(&format!("/metadata/{RUN_AGENT}"))
                .and_then(Json::as_str)
        })
        .filter_map(|who| actors.iter().find(|a| a.spellings.contains(who)))
        .map(|a| a.id.clone())
        .collect()
}

/// What one alarm states.
#[derive(Debug, Clone, PartialEq)]
pub struct Idle {
    pub actor: String,
    pub nominations: Vec<Nomination>,
    pub last_run: Option<LastRun>,
    pub session: Option<Session>,
    pub bound_minutes: i64,
    /// The rule's refile bound, for the alarm to say what a close does.
    pub refile: Option<Duration>,
}

/// The nominations as the alarm records them.
fn listed(nominations: &[Nomination]) -> Json {
    nominations
        .iter()
        .map(|n| {
            json!({
                "packet": n.packet,
                "packet_title": n.packet_title,
                "priority": n.priority,
                "step": n.slug,
                "step_id": n.step_id,
                "assignee": n.assignee,
                "nominated_at": n.nominated_at.map(|t| t.to_rfc3339()),
                "nominated_by": n.nominated_by,
                "waiting_on": n.waiting_on,
            })
        })
        .collect()
}

/// The fingerprint of the nominations an alarm names ([`alarm_item::HELD_SET`]).
fn held_set(nominations: &[Nomination]) -> String {
    alarm_item::held_set(nominations.iter().map(Nomination::member))
}

fn stamp(t: Option<DateTime<Utc>>) -> String {
    t.map(|t| t.to_rfc3339())
        .unwrap_or_else(|| "unstamped".into())
}

fn minutes(since: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Option<i64> {
    since.map(|t| (now - t).num_minutes())
}

/// The alarm one idle actor files.
pub fn alarm_body(i: &Idle, owner: &str, now: DateTime<Utc>, rule: &str) -> Json {
    let oldest = &i.nominations[0];
    let id8 = |s: &str| s[..s.len().min(8)].to_string();
    let silent_since = i.last_run.as_ref().and_then(|r| r.last_moved);
    let held: Vec<String> = i
        .nominations
        .iter()
        .map(|n| {
            format!(
                "{} `{}` on {} ({}, {}) nominated {} by {}",
                n.priority,
                n.slug,
                n.packet,
                n.packet_title,
                n.assignee,
                stamp(n.nominated_at),
                n.nominated_by.as_deref().unwrap_or("an unrecorded hand"),
            )
        })
        .collect();
    let run = match &i.last_run {
        Some(r) => format!(
            "its newest agent-run is {} (for packet {}, {}), opened {} and last moved {} — \
             {} minute(s) before this tick",
            r.id,
            r.packet,
            r.status,
            stamp(r.opened_at),
            stamp(r.last_moved),
            minutes(r.last_moved, now)
                .map(|m| m.to_string())
                .unwrap_or_else(|| "an unknown number of".into()),
        ),
        None => "it has no agent-run on record at all".into(),
    };
    let session = match &i.session {
        Some(s) => format!(
            "its open work-session {} last prompted at {}",
            s.id,
            stamp(s.last_active_at)
        ),
        None => "it has NO open work-session — the session that would run this work has ended \
                 or never started"
            .into(),
    };
    let detail = format!(
        "Raised by {HANDLER} (rule {rule}, backlog 861360bc) at {now}: {actor} holds {n} READY \
         nomination(s) of a watched priority and has opened or closed no agent-run for at least \
         {bound} minutes, with none open. Held: {held}. The oldest is {oldest_slug} on {oldest} \
         ({oldest_age}). {run}; {session}. Nothing is executing this work. Either start a \
         session that dispatches it (`boss dispatch <packet> --step <slug>`), or release it to \
         someone who will (`boss step release <packet> --step <slug> --why <text>`). This \
         alarm files once per idle stretch: {closing}. It refuses nothing and routes nothing.",
        closing = match i.refile {
            Some(bound) => format!(
                "closed, it is not filed again for these same nominations for {} hour(s)",
                bound.num_hours()
            ),
            None => "closing it re-arms the watch".into(),
        },
        now = now.to_rfc3339(),
        actor = i.actor,
        n = i.nominations.len(),
        bound = i.bound_minutes,
        held = held.join("; "),
        oldest_slug = oldest.slug,
        oldest = oldest.packet,
        oldest_age = match minutes(oldest.nominated_at, now) {
            Some(m) => format!("nominated {m} minute(s) ago"),
            None => "nomination unstamped".into(),
        },
    );
    let metadata = json!({
        "area": "agents",
        "scope": SCOPE,
        ACTOR_KEY: i.actor,
        "nominations": listed(&i.nominations),
        alarm_item::HELD_SET: held_set(&i.nominations),
        "oldest_nomination": oldest.packet,
        "last_run": i.last_run.as_ref().map(|r| json!({
            "id": r.id,
            "packet": r.packet,
            "status": r.status,
            "opened_at": r.opened_at.map(|t| t.to_rfc3339()),
            "last_moved": r.last_moved.map(|t| t.to_rfc3339()),
        })),
        "silent_since": silent_since.map(|t| t.to_rfc3339()),
        "silent_minutes": minutes(silent_since, now),
        "session": i.session.as_ref().map(|s| json!({
            "id": s.id,
            HEARTBEAT: s.last_active_at.map(|t| t.to_rfc3339()),
        })),
        "bound_minutes": i.bound_minutes,
        "measured_at": now.to_rfc3339(),
        "detail": detail,
    });
    json!({
        "kind": "backlog-item",
        "title": format!(
            "IDLE: {} holds {} ready {} nomination(s) and has run nothing for {}m — oldest {} `{}`",
            i.actor,
            i.nominations.len(),
            oldest.priority,
            minutes(silent_since, now)
                .map(|m| m.to_string())
                .unwrap_or_else(|| format!("{}+", i.bound_minutes)),
            id8(&oldest.packet),
            oldest.slug,
        ),
        "subject": {"subject_kind": "custom", "id": i.actor},
        "owner_id": owner,
        "priority": "critical",
        "status": "open",
        "tags": [],
        "metadata": with_lane(metadata, InputChannel::Telemetry),
    })
}

/// A query string, form-encoded — an alias carries `@` and `.`, a
/// containment filter `{`, `"` and `:`.
pub fn query(pairs: &[(&str, &str)]) -> String {
    reqwest::Url::parse_with_params("http://q.invalid/", pairs)
        .ok()
        .and_then(|u| u.query().map(str::to_string))
        .unwrap_or_default()
}

/// `{"<key>":"<value>"}`, the containment door's argument. Shared with
/// `jobs.silent_session_watch`, which reads the same actor's sessions
/// and runs (628dc540).
pub(super) fn containment(key: &str, value: &str) -> String {
    json!({ key: value }).to_string()
}

/// An RFC3339 instant in the `Z` spelling: a `+00:00` in a query string
/// is a space once decoded.
fn zulu(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// Every row a per-actor read answered must be the actor's: a server
/// that ignored the filter answers somebody else's page, and judging
/// it would hold or fire on another actor's runs.
pub(super) fn own_rows(
    rows: Vec<Json>,
    key: &str,
    actor: &Actor,
    what: &str,
) -> Result<Vec<Json>, String> {
    if let Some(stray) = rows.iter().find(|r| {
        !r.pointer(&format!("/metadata/{key}"))
            .and_then(Json::as_str)
            .is_some_and(|w| actor.spellings.contains(w))
    }) {
        return Err(format!(
            "the {what} read for {} answered {} that names another actor — the metadata filter \
             was not applied",
            actor.id,
            text(stray, "id")
        ));
    }
    Ok(rows)
}

pub struct JobsIdleActorWatch {
    client: boss_core::machine_token::Client,
    jobs_base: String,
    messages_base: String,
    owner: Arc<dyn boss_core::platform_owner::PlatformOwner>,
    people: Arc<dyn boss_people_client::PeopleClient>,
    observation_clock: Arc<dyn boss_clock_client::ClockClient>,
}

impl JobsIdleActorWatch {
    pub fn new(
        jobs_base: impl Into<String>,
        messages_base: impl Into<String>,
        owner: Arc<dyn boss_core::platform_owner::PlatformOwner>,
        people: Arc<dyn boss_people_client::PeopleClient>,
        observation_clock: Arc<dyn boss_clock_client::ClockClient>,
    ) -> Arc<Self> {
        Arc::new(Self {
            client: api_client(),
            jobs_base: jobs_base.into(),
            messages_base: messages_base.into(),
            owner,
            people,
            observation_clock,
        })
    }

    fn base(&self) -> &str {
        self.jobs_base.trim_end_matches('/')
    }

    #[allow(clippy::too_many_arguments)]
    /// Read recovery independently of the filing short-circuit: an open
    /// alarm must not prevent the read that would tell it work resumed.
    /// Three witnesses clear it: an open own agent-run, agent-run movement
    /// since the episode, or a complete queue with no actionable
    /// nominations. Claimed-step history is not a fourth (decided
    /// 2026-11-21 on 595e32f6: every alarmed actor has a run record).
    async fn recover_open(
        &self,
        alarm: &Json,
        actor: &Actor,
        b: &Bounds,
        now: DateTime<Utc>,
        working: bool,
        work: &OpenWork<'_>,
        rule: &str,
    ) -> Result<(), HandlerError> {
        let id = text(alarm, "id");
        let alarm = super::common::get_row(
            &self.client,
            &format!("{}/api/jobs/{id}", self.base()),
            rule,
        )
        .await?;
        // A close or ownership change since the listing is not our alarm.
        if !alarm_item::is_open(&alarm)
            || alarm.pointer("/metadata/scope").and_then(Json::as_str) != Some(SCOPE)
            || alarm.pointer("/metadata/idle_actor").and_then(Json::as_str)
                != Some(actor.id.as_str())
        {
            return Ok(());
        }
        let Some(retract) = retraction(&alarm) else {
            return Ok(());
        };
        let (queue, complete) = if working {
            (Vec::new(), true)
        } else {
            self.queue(actor, rule).await?
        };
        // A cut queue (truncated, or at the QUEUE_LIMIT page) withholds
        // only the no-nominations witness: its unread rows are unknown, so
        // it counts as actionable. Run movement needs no queue and is still
        // read below; only a cut queue with no movement errors (landed
        // review c2eb4153 F1, 595e32f6 — it used to error before that read,
        // so such an actor could never recover and the rule erred every tick).
        let incomplete = || {
            HandlerError::Downstream(format!(
                "{HANDLER}: {} has an incomplete queue and no run movement; unread nominations are unknown, never recovery",
                actor.id
            ))
        };
        let mut actionable = !complete;
        if complete {
            for nomination in nominations(&queue, actor, b) {
                if nomination.packet != id && !self.set_aside(&nomination, b, now, work, rule).await
                {
                    actionable = true;
                    break;
                }
            }
        }
        let evidence = if working {
            format!("{} has an open agent-run in its own run record", actor.id)
        } else if !actionable {
            format!(
                "{} has no actionable ready nominations in its complete alias-aware queue",
                actor.id
            )
        } else {
            // After recovery, only recent movement keeps the condition clear;
            // otherwise the existing raise path appends the relapse. Before
            // recovery, catch movement even when this watcher missed its tick.
            let since = if told_recovered(&alarm) {
                Some(now - Duration::minutes(b.idle_minutes))
            } else {
                alarm
                    .pointer("/metadata/last_seen")
                    .or_else(|| alarm.pointer("/metadata/measured_at"))
                    .and_then(Json::as_str)
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|t| t.with_timezone(&Utc))
                    .filter(|t| *t <= now)
            };
            let Some(since) = since else {
                return if complete { Ok(()) } else { Err(incomplete()) };
            };
            if !self.moved_since(actor, since, rule).await? {
                return if complete { Ok(()) } else { Err(incomplete()) };
            }
            format!(
                "{} has agent-run movement at or after {} in its own run record",
                actor.id,
                zulu(since)
            )
        };
        let window = b.hold_window;
        let note = match hold(&alarm, retract, Some(now), window) {
            // A hold already running still owes its priority (595e32f6).
            Hold::Holding => return hold_priority(&self.client, self.base(), &alarm, rule).await,
            Hold::Withdraw {
                step_id,
                recovered_at,
                ..
            } => {
                return complete_step(
                    &self.client,
                    self.base(),
                    id,
                    &step_id,
                    withdrawal_fields(
                        &held_evidence(&alarm, CLEARED_BY, window, now),
                        CLEARED_BY,
                        &recovered_at,
                    ),
                    rule,
                )
                .await;
            }
            Hold::Note => hold_note(&evidence, CLEARED_BY, &now.to_rfc3339(), window),
            Hold::End { why_open } => hold_end_note(&evidence, &why_open),
            Hold::Annotate { why_open } => {
                recovery_note(&evidence, CLEARED_BY, &now.to_rfc3339(), &why_open)
            }
        };
        let note = Json::Object(note);
        write_json(
            &self.client,
            reqwest::Method::PATCH,
            &format!("{}/api/jobs/{id}/metadata", self.base()),
            &note,
            rule,
        )
        .await?;
        // The note first: the lowering is guarded on the hold it lowers
        // for, and a restoration that fails is repaired by the next pass.
        hold_priority(&self.client, self.base(), &with_note(&alarm, &note), rule).await
    }

    /// Is `nomination` nobody's to start now: its step waits
    /// ([`Self::is_waiting`]), its packet does, or an open car carries its
    /// build? Only a reading that shows so answers yes (`open_work`).
    async fn set_aside(
        &self,
        nomination: &Nomination,
        b: &Bounds,
        now: DateTime<Utc>,
        work: &OpenWork<'_>,
        rule: &str,
    ) -> bool {
        let n = nomination;
        let why = if self.is_waiting(n, b, now, work, rule).await {
            "its step waits"
        } else if work.blocked_id(&n.packet).await {
            "its packet waits on an open packet"
        } else if matches!(
            work.carried(&n.packet, &n.slug, &n.returned).await,
            Some(Carried::InHand(_))
        ) {
            "an open car carries its fix"
        } else {
            return false;
        };
        tracing::info!(rule, packet = %n.packet, step = %n.step_id, why,
            "nomination is not idle work");
        true
    }

    async fn is_waiting(
        &self,
        nomination: &Nomination,
        b: &Bounds,
        now: DateTime<Utc>,
        work: &OpenWork<'_>,
        rule: &str,
    ) -> bool {
        let Some(wait) = nomination.waiting_on.as_ref().filter(|w| w.since <= now) else {
            return false;
        };
        if wait.on == WaitTarget::Person {
            if !matches!(self.people.employee_exists(&wait.id).await, Ok(true)) {
                return false;
            }
            return self.original_wait(nomination, wait, b, now, rule).await;
        }
        // An open packet, never this one and never a session.
        !names(&wait.id, &nomination.packet)
            && work.open_packet(&wait.id).await.is_some()
            && self.original_wait(nomination, wait, b, now, rule).await
    }

    async fn original_wait(
        &self,
        n: &Nomination,
        wait: &WaitingOn,
        b: &Bounds,
        now: DateTime<Utc>,
        rule: &str,
    ) -> bool {
        let Ok(packet) = n.packet.parse::<uuid::Uuid>() else {
            return false;
        };
        let Ok(step) = n.step_id.parse::<uuid::Uuid>() else {
            return false;
        };
        let url = format!(
            "{}/api/jobs/{packet}/steps/{step}/records/{WAIT_RECORD}",
            self.base()
        );
        let read = self
            .client
            .get(&url)
            .header("x-boss-user", super::common::dispatcher_reader_header())
            .header("x-sim-origin", super::common::sim_origin_value())
            .send()
            .await;
        let Ok(response) = read else {
            return false;
        };
        let record = if response.status() == reqwest::StatusCode::NOT_FOUND {
            // A lost write acknowledgement is resolved by the original receipt read,
            // never by guessing whether the write happened or replacing a marker.
            let body = json!({"key":WAIT_RECORD,"value":wait,"expected_absence":true});
            let _write = self
                .client
                .post(format!(
                    "{}/api/jobs/{packet}/steps/{step}/metadata/records",
                    self.base()
                ))
                .header("x-boss-user", dispatcher_actor_header(rule))
                .header("x-sim-origin", super::common::sim_origin_value())
                .json(&body)
                .send()
                .await;
            get_json(&self.client, &url, rule).await.ok()
        } else if response.status().is_success() {
            response.json::<Json>().await.ok()
        } else {
            None
        };
        let Some(record) = record
            .and_then(|v| serde_json::from_value::<boss_jobs::first_record::FirstRecord>(v).ok())
        else {
            return false;
        };
        use rsa::sha2::{Digest, Sha256};
        let canonical = boss_core::job::canonical_json_bytes(&record.value);
        let digest: String = Sha256::digest(&canonical)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let valid = record.job_id.to_string() == n.packet
            && record.step_id.to_string() == n.step_id
            && record.key == WAIT_RECORD
            && record.actor == boss_core::actor::ActorId::Automation(format!("rule:{rule}"))
            && !record.event_id.is_nil()
            && record.canonical == canonical
            && record.digest == digest
            && serde_json::from_str::<Json>(&record.value_json)
                .ok()
                .as_ref()
                == Some(&record.value)
            && record.matches(&json!(wait));
        // The server's first observation follows the scheduled tick. This
        // separate receipt-boundary clock does not move the idle/run tick.
        let observed_now = self.observation_clock.now().await.now;
        let honored = valid
            && wait.since <= now
            && wait.observed_active(
                &json!({"waiting_on":record.value,"observed_at":record.recorded_at}),
                observed_now,
                b,
            );
        if !honored {
            tracing::warn!(rule, packet = %n.packet, step = %n.step_id,
                original_event = %record.event_id, first_observed = %record.recorded_at,
                "waiting_on original changed, invalid, future or past its bound; nomination remains actionable");
        }
        honored
    }

    /// The actor's queue and whether it is complete, every spelling.
    /// A visible nomination remains a positive witness on a cut page;
    /// only recovery needs proof that nothing actionable remains.
    async fn queue(&self, actor: &Actor, rule: &str) -> Result<(Vec<Json>, bool), HandlerError> {
        let mut rows = Vec::new();
        let mut complete = true;
        for who in &actor.spellings {
            let body = get_json(
                &self.client,
                &format!(
                    "{}/api/jobs/assignments?{}",
                    self.base(),
                    query(&[("assignee_id", who), ("limit", &QUEUE_LIMIT.to_string())])
                ),
                rule,
            )
            .await?;
            let page: Vec<Json> = rows_or_refuse(&body, "GET /api/jobs/assignments")
                .map_err(HandlerError::Downstream)?;
            if page.len() >= QUEUE_LIMIT
                || body.get("truncated").and_then(Json::as_bool) == Some(true)
                || body
                    .get("total")
                    .and_then(Json::as_u64)
                    .is_none_or(|n| n > page.len() as u64)
            {
                complete = false;
                tracing::warn!(rule, actor = %actor.id, spelling = %who,
                    "{HANDLER}: incomplete queue or {QUEUE_LIMIT}-row ceiling; only visible positive witnesses are known");
            }
            rows.extend(page);
        }
        Ok((rows, complete))
    }

    /// Did any run of the actor move (open or close a step) at or after
    /// `since`? Read by count, never by page: the answer is `total`.
    async fn moved_since(
        &self,
        actor: &Actor,
        since: DateTime<Utc>,
        rule: &str,
    ) -> Result<bool, HandlerError> {
        for who in &actor.spellings {
            let body = get_json(
                &self.client,
                &format!(
                    "{}/api/jobs?{}",
                    self.base(),
                    query(&[
                        ("kind", RUN_KIND),
                        ("metadata", &containment(RUN_AGENT, who)),
                        ("step_completed_since", &zulu(since)),
                        ("full", "false"),
                        ("limit", "1"),
                    ])
                ),
                rule,
            )
            .await?;
            let rows: Vec<Json> =
                rows_or_refuse(&body, "GET /api/jobs").map_err(HandlerError::Downstream)?;
            own_rows(rows, RUN_AGENT, actor, "agent-run").map_err(HandlerError::Downstream)?;
            let total = body.get("total").and_then(Json::as_u64).ok_or_else(|| {
                HandlerError::Downstream(format!(
                    "the agent-run movement read for {} carried no `total` — a count that is \
                     not there is not zero",
                    actor.id
                ))
            })?;
            if total > 0 {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The actor's newest run, by admission, every spelling.
    async fn newest_run(&self, actor: &Actor, rule: &str) -> Result<Option<LastRun>, HandlerError> {
        let mut runs = Vec::new();
        for who in &actor.spellings {
            let body = get_json(
                &self.client,
                &format!(
                    "{}/api/jobs?{}",
                    self.base(),
                    query(&[
                        ("kind", RUN_KIND),
                        ("metadata", &containment(RUN_AGENT, who)),
                        ("order", "newest"),
                        ("full", "false"),
                        ("limit", "3"),
                    ])
                ),
                rule,
            )
            .await?;
            let rows: Vec<Json> =
                rows_or_refuse(&body, "GET /api/jobs").map_err(HandlerError::Downstream)?;
            runs.extend(
                own_rows(rows, RUN_AGENT, actor, "agent-run").map_err(HandlerError::Downstream)?,
            );
        }
        Ok(last_run(&runs))
    }

    async fn session(&self, actor: &Actor, rule: &str) -> Result<Option<Session>, HandlerError> {
        let mut sessions = Vec::new();
        for who in &actor.spellings {
            let rows = jobs_where_slim(
                &self.client,
                self.base(),
                &query(&[
                    ("kind", SESSION_KIND),
                    ("status", "open"),
                    ("metadata", &containment(SESSION_ACTOR, who)),
                ]),
                rule,
            )
            .await?;
            sessions.extend(
                own_rows(rows, SESSION_ACTOR, actor, "work-session")
                    .map_err(HandlerError::Downstream)?,
            );
        }
        Ok(open_session(&sessions))
    }
}

#[async_trait]
impl Handler for JobsIdleActorWatch {
    fn name(&self) -> &'static str {
        HANDLER
    }

    async fn invoke(
        &self,
        args: &[(String, Value)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let rule = ctx.rule_name.as_str();
        let b = bounds(args).map_err(HandlerError::Permanent)?;
        let now = ctx
            .event_payload
            .get(TICK_AT)
            .and_then(Json::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.with_timezone(&Utc))
            .ok_or_else(|| {
                HandlerError::Permanent(format!(
                    "the firing carries no `{TICK_AT}` — {HANDLER} judges minutes and needs a \
                     sub-day cadence (every-<n>-minutes)"
                ))
            })?;

        let listing = get_json(&self.client, &format!("{}/api/agents", self.base()), rule).await?;
        let rows: Vec<Json> =
            rows_or_refuse(&listing, "GET /api/agents").map_err(HandlerError::Downstream)?;
        let actors = actors(&rows);
        if actors.is_empty() {
            return Err(empty_roster_refusal(
                HANDLER,
                "agents",
                "every instance runs at least one registered agent, and an empty read is a dark \
                 or narrowed registry — judging it would read every factory as never started",
            ));
        }
        let busy = running(
            &jobs_where_slim(
                &self.client,
                self.base(),
                &query(&[("kind", RUN_KIND), ("status", "open")]),
                rule,
            )
            .await?,
            &actors,
        );
        let open_alarms = jobs_where_slim(
            &self.client,
            self.base(),
            &query(&[
                ("kind", "backlog-item"),
                ("status", "open"),
                ("metadata_has", ACTOR_KEY),
            ]),
            rule,
        )
        .await?;
        let own_alarm_ids: BTreeSet<&str> = open_alarms
            .iter()
            .filter(|alarm| alarm.pointer("/metadata/scope").and_then(Json::as_str) == Some(SCOPE))
            .map(|alarm| text(alarm, "id"))
            .collect();
        let work = OpenWork::new(&self.client, self.base(), rule);
        // An open alarm is assigned to nobody, so its owner is told
        // directly; the re-send collapses on its id, and repairs a send
        // that failed after the filing (backlog 35dabc3d).
        let mut failures = Failures::default();
        for alarm in open_alarms
            .iter()
            .filter(|alarm| own_alarm_ids.contains(text(alarm, "id")))
        {
            let told = tell_owner(
                &self.client,
                &self.messages_base,
                SCOPE,
                text(alarm, "id"),
                alarm,
                text(alarm, "owner_id"),
                rule,
            )
            .await;
            failures.note(
                format!("the owner's message about {}", text(alarm, "id")),
                told,
            );
            // A live alarm is owed its priority on EVERY pass: the filing
            // loop skips one that records its condition, and recovery
            // returns early while its actor is still idle, so a restore
            // that failed beside the relapse's note was never retried
            // and the alarm sat at scheduled, out of the pull (backlog
            // 394ad4b9). One told it recovered owes its priority to the
            // hold, or to the relapse that ends it, below.
            if !told_recovered(alarm) {
                failures.note(
                    format!("the priority of {}", text(alarm, "id")),
                    hold_priority(&self.client, self.base(), alarm, rule).await,
                );
            }
        }

        for alarm in open_alarms
            .iter()
            .filter(|alarm| own_alarm_ids.contains(text(alarm, "id")))
        {
            if let Some(actor) = actors.iter().find(|actor| {
                alarm.pointer("/metadata/idle_actor").and_then(Json::as_str)
                    == Some(actor.id.as_str())
            }) {
                failures.note(
                    format!("recovery of {}", actor.id),
                    self.recover_open(alarm, actor, &b, now, busy.contains(&actor.id), &work, rule)
                        .await,
                );
            }
        }

        let owner = owner_for_filing(self.owner.as_ref(), rule).await;
        let cutoff = now - Duration::minutes(b.idle_minutes);
        let mut filed = 0usize;
        let mut already_alarmed = 0usize;
        for actor in &actors {
            // The open alarm for the actor, by the one definition every
            // alarm reads (backlog f4b0ad41). One that already records
            // this condition is held without reading the actor's queue.
            let open = alarm_item::open_item(&open_alarms, ACTOR_KEY, &actor.id);
            if open.is_some() {
                already_alarmed += 1;
            }
            if busy.contains(&actor.id) || alarm_item::already_recorded(open, None) {
                continue;
            }
            // One actor's failed read, filing or message ends that actor's
            // judgement and no other's (backlog 7805b035).
            let judged: Result<(), HandlerError> = async {
                let mut held = Vec::new();
                let (queue, _) = self.queue(actor, rule).await?;
                for nomination in nominations(&queue, actor, &b)
                    .into_iter()
                    .filter(|nomination| !own_alarm_ids.contains(nomination.packet.as_str()))
                {
                    if !self.set_aside(&nomination, &b, now, &work, rule).await {
                        held.push(nomination);
                    }
                }
                if held.is_empty() || self.moved_since(actor, cutoff, rule).await? {
                    return Ok(());
                }
                let named = held_set(&held);
                if open.is_none()
                    && alarm_item::is_answered(
                        &self.client,
                        self.base(),
                        ACTOR_KEY,
                        &actor.id,
                        &alarm_item::Held::exactly(&named),
                        now,
                        b.refile,
                        rule,
                    )
                    .await
                {
                    return Ok(());
                }
                // A relapse is told with what is held now, so a close
                // answers for the set the alarm shows.
                let refresh = serde_json::Map::from_iter([
                    ("nominations".to_string(), listed(&held)),
                    (alarm_item::HELD_SET.to_string(), json!(named)),
                ]);
                let idle = Idle {
                    actor: actor.id.clone(),
                    nominations: held,
                    last_run: self.newest_run(actor, rule).await?,
                    session: self.session(actor, rule).await?,
                    bound_minutes: b.idle_minutes,
                    refile: b.refile,
                };
                let occ = Occurrence::new(
                    now.to_rfc3339(),
                    format!(
                        "{} holds {} ready nomination(s) with no run for {} minutes",
                        actor.id,
                        idle.nominations.len(),
                        idle.bound_minutes
                    ),
                );
                let alarm = alarm_body(&idle, &owner, now, rule);
                let raised = alarm_item::raise_minted(
                    &self.client,
                    self.base(),
                    open,
                    alarm.clone(),
                    &occ,
                    refresh,
                    rule,
                )
                .await?;
                // A new alarm tells its owner (35dabc3d); an open one was told
                // above, under its collapsing id.
                if let Raised::Filed(Some(id)) = &raised {
                    filed += 1;
                    tell_owner(
                        &self.client,
                        &self.messages_base,
                        SCOPE,
                        id,
                        &alarm,
                        &owner,
                        rule,
                    )
                    .await?;
                }
                Ok(())
            }
            .await;
            failures.note(format!("the alarm for {}", actor.id), judged);
        }
        tracing::info!(
            rule,
            actors = actors.len(),
            running = busy.len(),
            already_alarmed,
            filed,
            failed = failures.len(),
            "{HANDLER}: read {} actor(s)",
            actors.len()
        );
        failures.into_result()
    }
}

#[cfg(test)]
mod tests {
    use super::super::listing_stub;
    use super::*;

    const B: &str = "agent-claude-b";
    const B_ALIAS: &str = "claude-b@algedonic.dev";

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    pub(super) fn ctx(now: &str) -> InvocationContext {
        InvocationContext {
            event_timestamp: None,
            rule_name: "an-idle-actor-holding-urgent-nominations-is-alarmed".into(),
            triggering_event_id: format!("clock-tick:{now}"),
            triggering_topic: "clock.tick".into(),
            event_payload: json!({"_day": &now[..10], "_at": now}),
        }
    }

    fn args() -> Vec<(String, Value)> {
        vec![
            (
                "priorities".to_string(),
                Value::String("urgent,emergency".into()),
            ),
            ("idle_minutes".to_string(), Value::Int(30)),
            ("wait_minutes".to_string(), Value::Int(1440)),
            ("refile_hours".to_string(), Value::Int(24)),
        ]
    }

    pub(super) fn b() -> Bounds {
        bounds(&args()).unwrap()
    }

    fn agents_rows() -> Vec<Json> {
        vec![
            json!({"id": B, "aliases": [B_ALIAS]}),
            json!({"id": "agent-claude", "aliases": ["claude@algedonic.dev"]}),
        ]
    }

    pub(super) fn actor_b() -> Actor {
        actors(&agents_rows()).remove(0)
    }

    /// A queue row as `/api/jobs/assignments` answers it: the packet's
    /// identity and priority, and the whole step.
    pub(super) fn queue_row(
        packet: &str,
        priority: &str,
        slug: &str,
        status: &str,
        nominated: Option<&str>,
    ) -> Json {
        let mut step = json!({
            "id": uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, format!("{packet}-{slug}").as_bytes()), "spec_slug": slug, "status": status,
            "assignee_id": B, "metadata": {},
        });
        if let Some(t) = nominated {
            step["metadata"][NOMINATION] = json!({
                "assignee_id": B, "at": t, "by": "claude@algedonic.dev", "why": "build it",
            });
        }
        json!({
            "job_id": packet, "job_title": format!("item {packet}"), "workflow": "backlog-item",
            "priority": priority, "step": step,
        })
    }

    /// THE MEASURED QUEUE, 2026-10-19 12:52Z–13:40Z: four urgent builds
    /// ready on agent-claude-b, nominated on 10-18, beside ready
    /// standard reviews and triages (16 and 45 live; a few here).
    fn measured_queue() -> Vec<Json> {
        let mut rows = vec![
            queue_row(
                "f17627b6-0000-4000-8000-000000000001",
                "urgent",
                "build",
                "ready",
                Some("2026-10-18T20:30:00Z"),
            ),
            queue_row(
                "870dbfe4-0000-4000-8000-000000000002",
                "urgent",
                "build",
                "ready",
                Some("2026-10-18T15:45:00Z"),
            ),
            queue_row(
                "bbc13a4e-0000-4000-8000-000000000003",
                "urgent",
                "build",
                "ready",
                Some("2026-10-18T20:29:00Z"),
            ),
            queue_row(
                "3e2c8ddc-0000-4000-8000-000000000004",
                "urgent",
                "build",
                "ready",
                Some("2026-10-18T03:28:00Z"),
            ),
        ];
        for i in 0..3 {
            rows.push(queue_row(
                &format!("review-{i}"),
                "standard",
                "review",
                "ready",
                None,
            ));
            rows.push(queue_row(
                &format!("triage-{i}"),
                "standard",
                "triage",
                "ready",
                None,
            ));
        }
        rows
    }

    /// B's last run before the stall: opened 11:40Z, closed 12:52Z.
    fn last_run_row() -> Json {
        json!({
            "id": "run-last", "kind": "agent-run", "status": "closed",
            "metadata": {"packet": "item-earlier", "agent": B, "opened_at": "2026-10-19T11:40:00Z"},
            "steps": [
                {"id": "c", "spec_slug": "claimed", "status": "completed",
                 "completed_at": "2026-10-19T11:40:00Z"},
                {"id": "b", "spec_slug": "building", "status": "completed",
                 "completed_at": "2026-10-19T12:52:00Z"},
            ],
        })
    }

    fn session_row() -> Json {
        json!({
            "id": "eaf1cfac-session", "kind": "work-session", "status": "open",
            "metadata": {"actor": B, "host": "boss-dev-0", "started_at": "2026-10-18T15:50:00Z",
                         HEARTBEAT: "2026-10-19T12:52:30Z"},
        })
    }

    fn listing(rows: Vec<Json>) -> Json {
        let n = rows.len();
        json!({"data": rows, "total": n})
    }

    fn route(path: &str, pairs: &[(&str, &str)]) -> &'static str {
        Box::leak(format!("{path}?{}", query(pairs)).into_boxed_str())
    }

    /// The record as the jobs API would answer it AT `now`: the run
    /// read under `step_completed_since` holds the last run only when a
    /// step of it completed at or after the cutoff, as the server
    /// filters; the open-alarm read holds whatever this replay filed.
    struct Record {
        queue: Vec<Json>,
        queue_truncated: bool,
        runs: Vec<Json>,
        open_runs: Vec<Json>,
        alarms: Vec<Json>,
        sessions: Vec<Json>,
        wait_targets: Vec<(&'static str, Json)>,
        first_observed: Option<DateTime<Utc>>,
        original_wait: Option<Json>,
        receipt_patch: Option<fn(&mut Json)>,
    }

    impl Record {
        fn measured() -> Self {
            Record {
                queue: measured_queue(),
                queue_truncated: false,
                runs: vec![last_run_row()],
                open_runs: vec![],
                alarms: vec![],
                sessions: vec![session_row()],
                wait_targets: vec![],
                first_observed: None,
                original_wait: None,
                receipt_patch: None,
            }
        }

        async fn serve(&self, now: DateTime<Utc>) -> listing_stub::Stub {
            let cutoff = now - Duration::minutes(30);
            let moved: Vec<Json> = self
                .runs
                .iter()
                .filter(|r| last_moved(r, None).is_some_and(|t| t >= cutoff))
                .cloned()
                .collect();
            let mut answers: Vec<(&'static str, Json)> =
                vec![("/api/agents", listing(agents_rows()))];
            // Recovery reads the whole alarm and movement since its episode,
            // rather than mistaking today's thirty-minute window for history.
            for alarm in &self.alarms {
                answers.push((
                    Box::leak(format!("/api/jobs/{}", text(alarm, "id")).into_boxed_str()),
                    alarm.clone(),
                ));
                let since = alarm
                    .pointer("/metadata/last_seen")
                    .or_else(|| alarm.pointer("/metadata/measured_at"))
                    .and_then(Json::as_str)
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|t| t.with_timezone(&Utc));
                if let Some(since) = since {
                    for who in [B, B_ALIAS] {
                        let moved: Vec<Json> = self
                            .runs
                            .iter()
                            .filter(|r| {
                                r.pointer("/metadata/agent").and_then(Json::as_str) == Some(who)
                                    && last_moved(r, None).is_some_and(|t| t >= since)
                            })
                            .cloned()
                            .collect();
                        answers.push((
                            route(
                                "/api/jobs",
                                &[
                                    ("kind", RUN_KIND),
                                    ("metadata", &containment(RUN_AGENT, who)),
                                    ("step_completed_since", &zulu(since)),
                                ],
                            ),
                            listing(moved),
                        ));
                    }
                }
            }
            for who in [B, B_ALIAS, "agent-claude", "claude@algedonic.dev"] {
                let mine = |rows: &[Json], key: &str| -> Vec<Json> {
                    rows.iter()
                        .filter(|r| {
                            r.pointer(&format!("/metadata/{key}"))
                                .and_then(Json::as_str)
                                == Some(who)
                        })
                        .cloned()
                        .collect()
                };
                let queue: Vec<Json> = self
                    .queue
                    .iter()
                    .filter(|r| r.pointer("/step/assignee_id").and_then(Json::as_str) == Some(who))
                    .cloned()
                    .collect();
                answers.push((route("/api/jobs/assignments", &[("assignee_id", who)]), {
                    let mut body = listing(queue);
                    body["truncated"] = json!(self.queue_truncated);
                    body
                }));
                answers.push((
                    route(
                        "/api/jobs",
                        &[
                            ("kind", RUN_KIND),
                            ("metadata", &containment(RUN_AGENT, who)),
                            ("step_completed_since", &zulu(cutoff)),
                        ],
                    ),
                    listing(mine(&moved, RUN_AGENT)),
                ));
                answers.push((
                    route(
                        "/api/jobs",
                        &[
                            ("kind", RUN_KIND),
                            ("metadata", &containment(RUN_AGENT, who)),
                            ("order", "newest"),
                        ],
                    ),
                    listing(mine(&self.runs, RUN_AGENT)),
                ));
                answers.push((
                    route(
                        "/api/jobs",
                        &[
                            ("kind", SESSION_KIND),
                            ("status", "open"),
                            ("metadata", &containment(SESSION_ACTOR, who)),
                        ],
                    ),
                    listing(mine(&self.sessions, SESSION_ACTOR)),
                ));
            }
            answers.push((
                route("/api/jobs", &[("kind", RUN_KIND), ("status", "open")]),
                listing(self.open_runs.clone()),
            ));
            answers.push((
                route(
                    "/api/jobs",
                    &[
                        ("kind", "backlog-item"),
                        ("status", "open"),
                        ("metadata_has", ACTOR_KEY),
                    ],
                ),
                listing_stub::backlog_listing(&self.alarms, Some(ACTOR_KEY), None),
            ));
            answers.extend(self.wait_targets.clone());
            for row in &self.queue {
                let Some(wait) = row.pointer("/step/metadata/waiting_on") else {
                    continue;
                };
                let Ok(packet) = text(row, "job_id").parse::<uuid::Uuid>() else {
                    continue;
                };
                let step = row
                    .pointer("/step/id")
                    .and_then(Json::as_str)
                    .unwrap()
                    .parse::<uuid::Uuid>()
                    .unwrap();
                let stamp = boss_core::publisher::EventStamp::new(
                    "jobs",
                    boss_core::actor::ActorId::Automation(format!(
                        "rule:{}",
                        ctx("2026-10-19T13:40:00Z").rule_name
                    )),
                )
                .with_timestamp(self.first_observed.unwrap_or(now - Duration::minutes(1)));
                let receipt = boss_jobs::first_record::FirstRecord::new(
                    boss_core::job::JobId::from_uuid(packet),
                    boss_core::job::StepId::from_uuid(step),
                    WAIT_RECORD,
                    self.original_wait.as_ref().unwrap_or(wait),
                    &stamp,
                    uuid::Uuid::new_v4(),
                );
                let mut receipt = json!(receipt);
                if let Some(patch) = self.receipt_patch {
                    patch(&mut receipt);
                }
                answers.push((
                    Box::leak(
                        format!("/api/jobs/{packet}/steps/{step}/records/{WAIT_RECORD}")
                            .into_boxed_str(),
                    ),
                    receipt,
                ));
            }
            listing_stub::serve(answers).await
        }
    }

    fn handler(stub: &listing_stub::Stub) -> Arc<JobsIdleActorWatch> {
        JobsIdleActorWatch::new(
            stub.base.clone(),
            stub.base.clone(),
            Arc::new(boss_core::platform_owner::Fixed("emp-owner".into())),
            Arc::new(boss_people_client::AlwaysExistsPeople),
            Arc::new(boss_clock_client::FixedClockClient::new(
                boss_clock_client::ClockNow {
                    now: at("2026-10-19T13:40:00Z"),
                    simulated: false,
                    epoch_start: None,
                    epoch_end: None,
                    paused: false,
                    restart_in_progress: false,
                    warp_factor: None,
                },
            )),
        )
    }

    /// One tick against the record as it stands at `now`: what it wrote
    /// to the JOBS API. The owner's inbox message rides beside every
    /// filing and every open alarm (35dabc3d) and is pinned by its own
    /// tests below, so the filing judgements here read only the filings.
    async fn tick(record: &Record, now: &str) -> Vec<(String, Json)> {
        let stub = record.serve(at(now)).await;
        handler(&stub).invoke(&args(), &ctx(now)).await.unwrap();
        stub.sent()
            .into_iter()
            .filter(|(path, _)| path != MESSAGE_SEND)
            .collect()
    }

    const MESSAGE_SEND: &str = "POST /api/messages/send";

    fn idle_alarm() -> Json {
        json!({"id":"idle-alarm", "kind":"backlog-item", "status":"open",
            "owner_id":"emp-owner", "priority":"urgent", "title":"IDLE",
            "metadata":{ACTOR_KEY:B,"scope":SCOPE,"measured_at":"2026-10-19T13:40:00Z"},
            "steps":[{"id":"idle-triage","spec_slug":"triage","status":"ready","metadata":{}}]})
    }

    #[tokio::test]
    async fn a_full_queue_cannot_be_read_as_recovery() {
        let mut record = Record::measured();
        record.alarms = vec![idle_alarm()];
        record.queue = (0..QUEUE_LIMIT)
            .map(|i| queue_row(&format!("standard-{i}"), "standard", "build", "ready", None))
            .collect();
        let stub = record.serve(at("2026-10-19T15:00:00Z")).await;
        let result = handler(&stub)
            .invoke(&args(), &ctx("2026-10-19T15:00:00Z"))
            .await;
        assert!(
            result.is_err(),
            "a page ceiling is unknown, not nominations gone"
        );
        assert!(stub.sent().iter().all(|(p, _)| p == MESSAGE_SEND));
    }

    /// Landed review c2eb4153 F1 (595e32f6): a cut queue withholds only
    /// the no-nominations witness. Run movement needs no queue, so an
    /// actor whose queue fills the page still recovers through it, and the
    /// note names the movement, never nominations gone.
    #[tokio::test]
    async fn a_cut_queue_still_recovers_through_movement() {
        let mut record = Record::measured();
        record.alarms = vec![idle_alarm()];
        record.queue = (0..QUEUE_LIMIT)
            .map(|i| queue_row(&format!("standard-{i}"), "standard", "build", "ready", None))
            .collect();
        let mut resumed = last_run_row();
        resumed["steps"][1]["completed_at"] = json!("2026-10-19T14:00:00Z");
        record.runs = vec![resumed];
        let sent = tick(&record, "2026-10-19T15:00:00Z").await;
        assert_eq!(sent.len(), 2, "the hold note and its lowering: {sent:?}");
        assert_eq!(sent[0].0, "PATCH /api/jobs/idle-alarm/metadata");
        assert_eq!(sent[0].1["recovered_at"], "2026-10-19T15:00:00+00:00");
        let recovery = sent[0].1["recovery"].as_str().unwrap();
        assert!(recovery.contains("agent-run movement"), "{recovery}");
        assert!(!recovery.contains("no actionable"), "{recovery}");
        assert_eq!(sent[1].0, "PUT /api/jobs/idle-alarm/priority");

        // The same cut queue, truncated rather than full, recovers too.
        record.queue.clear();
        record.queue_truncated = true;
        let sent = tick(&record, "2026-10-19T15:00:00Z").await;
        assert_eq!(sent.len(), 2, "{sent:?}");
        assert_eq!(sent[0].0, "PATCH /api/jobs/idle-alarm/metadata");
    }

    #[tokio::test]
    async fn a_short_but_truncated_queue_is_also_unknown() {
        let mut record = Record::measured();
        record.alarms = vec![idle_alarm()];
        record.queue.clear();
        record.queue_truncated = true;
        let stub = record.serve(at("2026-10-19T15:00:00Z")).await;
        assert!(
            handler(&stub)
                .invoke(&args(), &ctx("2026-10-19T15:00:00Z"))
                .await
                .is_err()
        );
        assert!(stub.sent().iter().all(|(p, _)| p == MESSAGE_SEND));
    }

    #[tokio::test]
    async fn an_unknown_queue_does_not_hide_another_actors_idle_alarm() {
        let mut record = Record::measured();
        record.alarms = vec![idle_alarm()];
        record.queue = (0..QUEUE_LIMIT)
            .map(|i| queue_row(&format!("standard-{i}"), "standard", "build", "ready", None))
            .collect();
        let mut other = queue_row(
            "other-urgent",
            "urgent",
            "build",
            "ready",
            Some("2026-10-18T12:00:00Z"),
        );
        other["step"]["assignee_id"] = json!("agent-claude");
        other["step"]["metadata"][NOMINATION]["assignee_id"] = json!("agent-claude");
        record.queue.push(other);
        let stub = record.serve(at("2026-10-19T15:00:00Z")).await;
        assert!(
            handler(&stub)
                .invoke(&args(), &ctx("2026-10-19T15:00:00Z"))
                .await
                .is_err()
        );
        let sent = stub.sent();
        assert!(
            sent.iter()
                .any(|(p, b)| p == "POST /api/jobs" && b["metadata"][ACTOR_KEY] == "agent-claude"),
            "{sent:?}"
        );
        assert!(
            sent.iter()
                .all(|(p, _)| p != "PATCH /api/jobs/idle-alarm/metadata")
        );
    }

    #[tokio::test]
    async fn a_visible_idle_nomination_is_evidence_even_when_the_queue_is_incomplete() {
        let mut record = Record::measured();
        record.queue_truncated = true;
        let stub = record.serve(at("2026-10-19T15:00:00Z")).await;
        handler(&stub)
            .invoke(&args(), &ctx("2026-10-19T15:00:00Z"))
            .await
            .unwrap();
        assert!(
            stub.sent()
                .iter()
                .any(|(p, b)| p == "POST /api/jobs" && b["metadata"][ACTOR_KEY] == B)
        );
    }

    #[tokio::test]
    async fn an_active_alarm_triage_is_never_completed_from_under_its_executor() {
        let mut record = Record::measured();
        record.queue.clear();
        let mut alarm = idle_alarm();
        alarm["steps"][0]["status"] = json!("active");
        alarm["steps"][0]["assignee_id"] = json!("emp-owner");
        alarm["metadata"]["recovered_at"] = json!("2026-10-19T14:00:00Z");
        alarm["metadata"]["recovery"] = json!("RECOVERED");
        record.alarms = vec![alarm];
        let sent = tick(&record, "2026-10-26T15:00:00Z").await;
        assert!(
            sent.iter()
                .all(|(p, _)| p != "PUT /api/jobs/idle-alarm/steps/idle-triage"),
            "{sent:?}"
        );
        record.alarms[0]["metadata"]["recovered_at"] = Json::Null;
        record.alarms[0]["metadata"]["recovery"] = Json::Null;
        let sent = tick(&record, "2026-10-26T15:00:00Z").await;
        assert!(
            sent.iter()
                .any(|(p, b)| p == "PATCH /api/jobs/idle-alarm/metadata"
                    && b["recovery"]
                        .as_str()
                        .unwrap()
                        .contains("`triage` is active")),
            "{sent:?}"
        );
        assert!(
            sent.iter()
                .all(|(p, _)| p != "PUT /api/jobs/idle-alarm/steps/idle-triage"),
            "{sent:?}"
        );
    }

    #[tokio::test]
    async fn an_open_run_keeps_recovery_clear_without_recent_step_completions() {
        let mut record = Record::measured();
        let mut alarm = idle_alarm();
        alarm["metadata"]["recovered_at"] = json!("2026-10-19T14:00:00Z");
        alarm["metadata"]["recovery"] = json!("RECOVERED");
        record.alarms = vec![alarm];
        let mut run = last_run_row();
        run["status"] = json!("open");
        run["steps"][1]["status"] = json!("active");
        record.open_runs = vec![run];
        let sent = tick(&record, "2026-10-26T15:00:00Z").await;
        assert!(
            sent.iter()
                .any(|(p, _)| p == "PUT /api/jobs/idle-alarm/steps/idle-triage"),
            "{sent:?}"
        );
        assert!(sent.iter().all(|(p, _)| p != "POST /api/jobs"));
    }

    #[tokio::test]
    async fn a_recovery_hold_ends_on_an_active_idle_alarm_without_completing_it() {
        let mut record = Record::measured();
        record.queue.clear();
        let mut alarm = idle_alarm();
        alarm["metadata"]["recovered_at"] = json!("2026-10-19T14:00:00Z");
        alarm["metadata"]["held_days"] = json!(7);
        alarm["steps"][0]["status"] = json!("active");
        record.alarms = vec![alarm];
        let sent = tick(&record, "2026-10-19T15:00:00Z").await;
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].0, "PATCH /api/jobs/idle-alarm/metadata");
        assert_eq!(sent[0].1.get("held_days"), Some(&Json::Null));
        assert!(
            sent[0].1["recovery"]
                .as_str()
                .unwrap()
                .contains("HOLD ENDED")
        );
    }

    #[tokio::test]
    async fn resumed_work_holds_the_alarm_instead_of_closing_or_filing_it() {
        let mut record = Record::measured();
        record.alarms = vec![idle_alarm()];
        let mut resumed = last_run_row();
        resumed["steps"][1]["completed_at"] = json!("2026-10-19T14:00:00Z");
        record.runs = vec![resumed];
        // Even a tick long after the movement catches the original recovery.
        let sent = tick(&record, "2026-10-19T15:00:00Z").await;
        // The hold note, then the hold's lowering (595e32f6).
        assert_eq!(sent.len(), 2, "{sent:?}");
        assert_eq!(sent[0].0, "PATCH /api/jobs/idle-alarm/metadata");
        assert_eq!(sent[0].1["recovered_at"], "2026-10-19T15:00:00+00:00");
        assert!(sent[0].1["recovery"].as_str().unwrap().contains("run"));
        assert_eq!(sent[1].0, "PUT /api/jobs/idle-alarm/priority");
    }

    #[tokio::test]
    async fn nominations_gone_start_one_hold_and_only_a_quiet_window_withdraws() {
        let mut record = Record::measured();
        record.queue.clear();
        record.alarms = vec![idle_alarm()];
        let sent = tick(&record, "2026-10-19T15:00:00Z").await;
        assert_eq!(sent.len(), 2, "the hold note and its lowering: {sent:?}");
        landed(&mut record.alarms[0], &sent);
        assert!(tick(&record, "2026-10-20T15:00:00Z").await.is_empty());
        let sent = tick(&record, "2026-10-26T15:00:00Z").await;
        assert!(
            sent.iter()
                .any(|(p, b)| p == "PUT /api/jobs/idle-alarm/steps/idle-triage"
                    && b["status"] == "completed"),
            "{sent:?}"
        );
        assert!(sent.iter().all(|(p, _)| p != "POST /api/jobs"));
    }

    /// What the stand-in API would hold after `sent` landed on `alarm`:
    /// each metadata merge, and each priority move as the door records it.
    fn landed(alarm: &mut Json, sent: &[(String, Json)]) {
        let id = text(alarm, "id").to_string();
        for (path, body) in sent {
            if *path == format!("PATCH /api/jobs/{id}/metadata") {
                *alarm = super::super::common::with_note(alarm, body);
            } else if *path == format!("PUT /api/jobs/{id}/priority") {
                let entry = json!({"from": alarm["priority"], "to": body["priority"],
                    "by": "automation:dispatcher", "why": body["why"], "at": "2026-10-19T15:00:01Z"});
                let mut changes = alarm["metadata"]["priority_changes"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                changes.push(entry);
                alarm["metadata"]["priority_changes"] = json!(changes);
                alarm["priority"] = body["priority"].clone();
            }
        }
    }

    /// 595e32f6 part 3, end to end: a held idle alarm leaves the pull —
    /// lowered to scheduled through the priority door once its hold note
    /// landed — a later tick inside the window writes nothing, and the
    /// relapse that withdraws the note brings the priority back.
    #[tokio::test]
    async fn a_held_alarm_leaves_the_pull_and_a_relapse_brings_it_back() {
        let mut record = Record::measured();
        record.queue.clear();
        record.alarms = vec![idle_alarm()];
        let sent = tick(&record, "2026-10-19T15:00:00Z").await;
        let paths: Vec<&str> = sent.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(
            paths,
            [
                "PATCH /api/jobs/idle-alarm/metadata",
                "PUT /api/jobs/idle-alarm/priority"
            ],
            "the note first, so the lowering's guard reads the hold it lowers for"
        );
        assert_eq!(sent[1].1["priority"], 100);
        assert_eq!(sent[1].1["expected"]["priority"], 800);
        landed(&mut record.alarms[0], &sent);

        assert!(
            tick(&record, "2026-10-20T15:00:00Z").await.is_empty(),
            "held and already lowered: nothing to write"
        );

        record.queue = measured_queue();
        let sent = tick(&record, "2026-10-20T16:00:00Z").await;
        assert!(
            sent.iter()
                .any(|(p, b)| p == "PATCH /api/jobs/idle-alarm/metadata"
                    && b["recovered_at"].is_null()),
            "{sent:?}"
        );
        let restored = sent
            .iter()
            .find(|(p, _)| p == "PUT /api/jobs/idle-alarm/priority")
            .unwrap_or_else(|| panic!("a relapse restores the priority: {sent:?}"));
        assert_eq!(restored.1["priority"], 800);
        assert_eq!(restored.1["expected"]["priority"], 100);
        assert!(sent.iter().all(|(p, _)| p != "POST /api/jobs"));
    }

    /// The whole tick, message and failure included.
    async fn dark_tick(
        record: &Record,
        now: &str,
        dark: &str,
    ) -> (listing_stub::Stub, HandlerError) {
        let stub = record.serve(at(now)).await;
        stub.refuse(dark);
        let err = handler(&stub)
            .invoke(&args(), &ctx(now))
            .await
            .expect_err("a refused write is the tick's failure");
        (stub, err)
    }

    /// agent-claude holds a late urgent nomination of its own.
    fn claude_is_idle_too(record: &mut Record) {
        let mut other = queue_row(
            "other-urgent",
            "urgent",
            "build",
            "ready",
            Some("2026-10-18T12:00:00Z"),
        );
        other["step"]["assignee_id"] = json!("agent-claude");
        other["step"]["metadata"][NOMINATION]["assignee_id"] = json!("agent-claude");
        record.queue.push(other);
    }

    fn filed_for(stub: &listing_stub::Stub, actor: &str) -> bool {
        stub.sent()
            .iter()
            .any(|(p, b)| p == "POST /api/jobs" && b["metadata"][ACTOR_KEY] == actor)
    }

    /// EVERY PASS OWES THE PRIORITY (backlog 394ad4b9): a relapse whose
    /// note write landed and whose restore failed leaves a live alarm at
    /// scheduled, out of the pull. The raise is skipped from then on
    /// (the alarm records the condition) and the actor is still idle, so
    /// the next tick restores it on its own — and one actor's failed
    /// restore stops no other actor's alarm.
    #[tokio::test]
    async fn a_failed_restore_is_retried_while_the_actor_stays_idle() {
        let mut record = Record::measured();
        record.queue.clear();
        record.alarms = vec![idle_alarm()];
        let sent = tick(&record, "2026-10-19T15:00:00Z").await;
        landed(&mut record.alarms[0], &sent);
        assert_eq!(record.alarms[0]["priority"], 100);

        record.queue = measured_queue();
        claude_is_idle_too(&mut record);
        let priority = "PUT /api/jobs/idle-alarm/priority";
        let (stub, err) = dark_tick(&record, "2026-10-20T16:00:00Z", priority).await;
        assert!(err.to_string().contains("/priority"), "{err}");
        assert!(filed_for(&stub, "agent-claude"), "{:?}", stub.sent());
        landed(&mut record.alarms[0], &stub.sent());
        assert!(record.alarms[0]["metadata"].get("recovered_at").is_none());
        assert_eq!(record.alarms[0]["priority"], 100);

        let sent = tick(&record, "2026-10-20T16:05:00Z").await;
        let restored = sent
            .iter()
            .find(|(p, _)| p == priority)
            .unwrap_or_else(|| panic!("the next pass restores the priority: {sent:?}"));
        assert_eq!(restored.1["priority"], 800);
        assert!(
            sent.iter()
                .all(|(p, _)| p != "PATCH /api/jobs/idle-alarm/metadata"),
            "{sent:?}"
        );
        landed(&mut record.alarms[0], &sent);
        let sent = tick(&record, "2026-10-20T16:10:00Z").await;
        assert!(sent.iter().all(|(p, _)| p != priority), "{sent:?}");
    }

    /// FILING OWES NOTHING TO THE MESSAGES SERVICE (backlog 7805b035): an
    /// open alarm's failed message stops neither another actor's filing
    /// nor the open alarm's own recovery, and the failure is returned.
    #[tokio::test]
    async fn a_failed_message_stops_no_filing_and_no_recovery() {
        let mut record = Record::measured();
        record.queue.clear();
        record.alarms = vec![idle_alarm()];
        claude_is_idle_too(&mut record);
        let (stub, err) = dark_tick(&record, "2026-10-19T15:00:00Z", MESSAGE_SEND).await;
        assert!(
            matches!(err, HandlerError::Downstream(ref m) if m.contains("/api/messages/send")),
            "{err}"
        );
        assert!(filed_for(&stub, "agent-claude"), "{:?}", stub.writes());
        assert!(
            stub.sent()
                .iter()
                .any(|(p, b)| p == "PATCH /api/jobs/idle-alarm/metadata"
                    && b["recovered_at"].is_string()),
            "{:?}",
            stub.sent()
        );
    }

    /// A new alarm's own failed message stops no later actor's filing.
    #[tokio::test]
    async fn a_new_alarms_failed_message_stops_no_later_filing() {
        let mut record = Record::measured();
        claude_is_idle_too(&mut record);
        let (stub, _) = dark_tick(&record, "2026-10-19T13:40:00Z", MESSAGE_SEND).await;
        assert!(
            filed_for(&stub, B) && filed_for(&stub, "agent-claude"),
            "{:?}",
            stub.writes()
        );
    }

    /// An alarm held before this car landed was never lowered: the next
    /// pass that reads it held lowers it, and a hold that ends because
    /// work took the item restores what it lowered.
    #[tokio::test]
    async fn a_hold_already_running_is_lowered_and_its_end_restores_it() {
        let mut record = Record::measured();
        record.queue.clear();
        let mut alarm = idle_alarm();
        alarm["metadata"]["recovered_at"] = json!("2026-10-19T14:00:00+00:00");
        alarm["metadata"]["held_days"] = json!(7);
        alarm["metadata"]["recovery"] = json!("RECOVERED — HELD OPEN");
        record.alarms = vec![alarm];
        let sent = tick(&record, "2026-10-19T15:00:00Z").await;
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].0, "PUT /api/jobs/idle-alarm/priority");
        assert_eq!(sent[0].1["priority"], 100);
        landed(&mut record.alarms[0], &sent);

        record.alarms[0]["steps"][0]["status"] = json!("active");
        let sent = tick(&record, "2026-10-19T16:00:00Z").await;
        let paths: Vec<&str> = sent.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(
            paths,
            [
                "PATCH /api/jobs/idle-alarm/metadata",
                "PUT /api/jobs/idle-alarm/priority"
            ]
        );
        assert!(
            sent[0].1["recovery"]
                .as_str()
                .unwrap()
                .contains("HOLD ENDED")
        );
        assert_eq!(sent[1].1["priority"], 800);
    }

    #[tokio::test]
    async fn a_relapse_appends_to_the_held_alarm_and_withdraws_its_note() {
        let mut record = Record::measured();
        let mut alarm = idle_alarm();
        alarm["metadata"]["recovered_at"] = json!("2026-10-19T14:00:00Z");
        alarm["metadata"]["recovery"] = json!("RECOVERED");
        record.alarms = vec![alarm];
        let sent = tick(&record, "2026-10-19T15:00:00Z").await;
        assert!(
            sent.iter()
                .any(|(p, b)| p == "PATCH /api/jobs/idle-alarm/metadata"
                    && b["recovered_at"].is_null()),
            "{sent:?}"
        );
        assert!(sent.iter().all(|(p, _)| p != "POST /api/jobs"));
    }

    /// The alarm is assigned to nobody, so the platform owner is told
    /// directly (backlog 35dabc3d): the filing is followed by one
    /// `direct` message to the owner, keyed on the alarm the jobs API
    /// minted, and an OPEN alarm re-sends only that message, under the
    /// same id, which the messages store collapses.
    #[tokio::test]
    async fn an_alarm_tells_its_owner_and_an_open_one_only_resends() {
        let mut record = Record::measured();
        let stub = record.serve(at("2026-10-19T13:40:00Z")).await;
        handler(&stub)
            .invoke(&args(), &ctx("2026-10-19T13:40:00Z"))
            .await
            .unwrap();
        let sent = stub.sent();
        assert_eq!(sent.len(), 2, "one alarm and one message: {sent:?}");
        assert_eq!(sent[0].0, "POST /api/jobs");
        assert_eq!(sent[1].0, MESSAGE_SEND);
        let msg = &sent[1].1;
        assert_eq!(msg["kind"], "direct");
        assert_eq!(msg["recipient_id"], "emp-owner");
        assert_eq!(msg["sender_id"], "automation:dispatcher");
        assert_eq!(
            msg["id"],
            format!("{SCOPE}:stub-created:emp-owner"),
            "one id per alarm and recipient"
        );
        assert_eq!(msg["subject"], sent[0].1["title"]);
        assert_eq!(msg["entity_ref"]["entity_id"], "stub-created");

        let mut alarm = sent[0].1.clone();
        alarm["id"] = json!("al-1");
        record.alarms.push(alarm);
        let stub = record.serve(at("2026-10-19T13:45:00Z")).await;
        handler(&stub)
            .invoke(&args(), &ctx("2026-10-19T13:45:00Z"))
            .await
            .unwrap();
        let sent = stub.sent();
        assert_eq!(stub.writes(), vec![MESSAGE_SEND], "{sent:?}");
        assert_eq!(sent[0].1["id"], format!("{SCOPE}:al-1:emp-owner"));
    }

    // -- the declaration -------------------------------------------------

    #[test]
    fn the_declaration_is_a_priority_scope_and_a_positive_minutes_bound() {
        let ok = b();
        assert_eq!(
            ok.priorities,
            BTreeSet::from(["emergency".to_string(), "urgent".to_string()])
        );
        assert_eq!(ok.idle_minutes, 30);
        for bad in [Value::Int(0), Value::Int(-5), Value::String("30".into())] {
            let mut a = args();
            a[1].1 = bad.clone();
            assert!(bounds(&a).unwrap_err().contains("idle_minutes"), "{bad:?}");
        }
        assert!(bounds(&args()[..1]).unwrap_err().contains("idle_minutes"));
        for bad in ["", " , ", "urgnet"] {
            let mut a = args();
            a[0].1 = Value::String(bad.into());
            assert!(bounds(&a).unwrap_err().contains("priorities"), "{bad:?}");
        }
    }

    // -- the pure reads --------------------------------------------------

    /// Only READY steps of a watched priority on the actor's spellings,
    /// oldest nomination first.
    #[test]
    fn the_held_work_is_the_ready_urgent_nominations_oldest_first() {
        let mut rows = measured_queue();
        rows.push(queue_row("claimed", "urgent", "build", "active", None));
        let held = nominations(&rows, &actor_b(), &b());
        let order: Vec<&str> = held.iter().map(|n| &n.packet[..8]).collect();
        assert_eq!(order, ["3e2c8ddc", "870dbfe4", "bbc13a4e", "f17627b6"]);
        let urgent = boss_core::priority::word(boss_core::job::Priority::Urgent)
            .expect("urgent is a stored word");
        assert!(
            held.iter()
                .all(|n| n.priority == urgent && n.slug == "build")
        );
        assert_eq!(held[0].nominated_at, Some(at("2026-10-18T03:28:00Z")));
        assert_eq!(
            held[0].nominated_by.as_deref(),
            Some("claude@algedonic.dev")
        );
        let standard_only: Vec<Json> = rows
            .into_iter()
            .filter(|r| r["priority"] == "standard")
            .collect();
        assert!(nominations(&standard_only, &actor_b(), &b()).is_empty());
    }

    /// Readers first (design 67f17da0 D3, 2026-12-08): the same queue
    /// served with each priority as its NUMBER holds the same work,
    /// spelt the same, so the alarm's body does not change when the
    /// wire does. As a string read, the numbers matched no watched
    /// priority and an idle actor's urgent work went unalarmed.
    #[test]
    fn a_served_priority_number_holds_the_same_work_spelt_the_same() {
        let as_numbers: Vec<Json> = measured_queue()
            .into_iter()
            .map(|mut r| {
                let p: boss_core::job::Priority =
                    serde_json::from_value(r["priority"].clone()).expect("a stored word");
                r["priority"] = json!(p.number());
                r
            })
            .collect();
        assert!(as_numbers.iter().all(|r| r["priority"].is_u64()));
        assert_eq!(
            nominations(&as_numbers, &actor_b(), &b()),
            nominations(&measured_queue(), &actor_b(), &b())
        );
    }

    /// The declaration names a BAND (backlog 9ca42fe5, design 67f17da0
    /// D3; review 6108c1ac A4, 2026-12-17): `urgent,emergency` is the
    /// Critical band they both migrate to, so a nomination on a packet
    /// typed anywhere in it — 750, 850 — is held work like one at 800,
    /// spelt as the number it is. Matched as words, an idle actor holding
    /// only such work was never alarmed. The band's own name declares the
    /// same scope.
    #[test]
    fn a_priority_anywhere_in_the_critical_band_is_watched() {
        let queued = |p: Json| {
            let mut rows = measured_queue();
            rows.retain(|r| r["priority"] != "standard");
            for r in &mut rows {
                r["priority"] = p.clone();
            }
            rows
        };
        let held = |declared: &str, p: Json| {
            let mut a = args();
            a[0].1 = Value::String(declared.into());
            nominations(&queued(p), &actor_b(), &bounds(&a).expect("reads"))
        };
        let at_800 = held("urgent,emergency", json!(800)).len();
        assert!(at_800 > 0, "the measured queue holds urgent work");
        for declared in ["urgent,emergency", "critical"] {
            for p in [json!(700), json!(750), json!(850), json!(1000)] {
                let got = held(declared, p.clone());
                assert_eq!(got.len(), at_800, "{declared}: {p}");
                // Spelt for the alarm as served: the number itself.
                let spelt = p.to_string();
                assert!(got.iter().all(|n| n.priority == spelt), "{declared}: {p}");
            }
            for p in [json!(699), json!(500), json!(200), json!("standard")] {
                assert!(held(declared, p.clone()).is_empty(), "{declared}: {p}");
            }
        }
    }

    // -- the measured shape, replayed --------------------------------------

    #[test]
    fn active_v2_args_bound_both_targets_without_publishing_v3() {
        let mut args = args();
        args.retain(|(key, _)| key != "wait_minutes");
        args.push(("person_wait_minutes".into(), Value::Int(1440)));
        let legacy = bounds(&args).unwrap();
        assert_eq!(legacy.wait_minutes, None);
        let first = at("2026-10-19T13:00:00Z");
        for target in ["person", "packet"] {
            let value = json!({"on":target,"id":"target","since":first,"why":"dependency"});
            let wait = WaitingOn::parse(&value).unwrap();
            let original = json!({"waiting_on":value,"observed_at":first});
            assert!(wait.observed_active(&original, first + Duration::minutes(1439), &legacy));
            assert!(!wait.observed_active(&original, first + Duration::minutes(1440), &legacy));
            args.retain(|(key, _)| key != "person_wait_minutes");
            assert!(
                !wait.observed_active(&original, first, &bounds(&args).unwrap()),
                "v1 has no declared wait bound"
            );
            args.push(("person_wait_minutes".into(), Value::Int(1440)));
        }
    }

    fn person_record() -> Record {
        let mut record = Record::measured();
        for row in &mut record.queue {
            row["step"]["metadata"]["waiting_on"] = json!({"on":"person","id":"emp-david","since":"2026-10-19T13:00:00Z","why":"decision"});
        }
        record
    }

    #[tokio::test]
    async fn a_restarted_watch_alarms_rewrites_and_expired_originals() {
        let now = "2026-10-19T13:40:00Z";
        let mut record = person_record();
        record.original_wait = Some(record.queue[0]["step"]["metadata"]["waiting_on"].clone());
        for row in &mut record.queue {
            row["step"]["metadata"]["waiting_on"]["since"] = json!("2026-10-19T13:35:00Z");
        }
        for _restart in 0..2 {
            let alarm = tick(&record, now).await;
            assert_eq!(
                alarm[0].1["metadata"]["nominations"]
                    .as_array()
                    .unwrap()
                    .len(),
                4
            );
        }
        record.original_wait = None;
        record.first_observed = Some(at(now) - Duration::minutes(1440));
        assert_eq!(
            tick(&record, now).await.len(),
            1,
            "rewritten since cannot renew server firstseen"
        );
    }

    #[tokio::test]
    async fn untrusted_or_corrupt_original_receipts_never_suppress() {
        let cases: [(&str, fn(&mut Json)); 9] = [
            ("actor", |r| r["actor"] = json!("emp-david")),
            ("packet", |r| r["job_id"] = json!(uuid::Uuid::nil())),
            ("step", |r| r["step_id"] = json!(uuid::Uuid::nil())),
            ("key", |r| r["key"] = json!("other")),
            ("event", |r| r["event_id"] = json!(uuid::Uuid::nil())),
            ("canonical", |r| r["canonical"] = json!([])),
            ("digest", |r| r["digest"] = json!("false")),
            ("scalar", |r| r["value_json"] = json!("null")),
            ("future", |r| {
                r["recorded_at"] = json!("2026-10-20T13:40:00Z")
            }),
        ];
        assert!(
            tick(&person_record(), "2026-10-19T13:40:00Z")
                .await
                .is_empty()
        );
        for (name, patch) in cases {
            let mut record = person_record();
            record.receipt_patch = Some(patch);
            assert_eq!(
                tick(&record, "2026-10-19T13:40:00Z").await.len(),
                1,
                "{name}"
            );
        }
    }

    #[tokio::test]
    async fn missing_and_unread_person_registry_entries_remain_actionable() {
        let record = person_record();
        let people: [Arc<dyn boss_people_client::PeopleClient>; 2] = [
            Arc::new(boss_people_client::FakePeopleClient::new()),
            Arc::new(boss_people_client::UnreachablePeopleClient),
        ];
        for people in people {
            let stub = record.serve(at("2026-10-19T13:40:00Z")).await;
            let mut observer = handler(&stub);
            Arc::get_mut(&mut observer).unwrap().people = people;
            observer
                .invoke(&args(), &ctx("2026-10-19T13:40:00Z"))
                .await
                .unwrap();
            let filed = stub.sent().into_iter().filter(|(p, _)| p != MESSAGE_SEND);
            assert_eq!(filed.count(), 1);
        }
    }

    #[tokio::test]
    async fn a_server_observation_after_tick_uses_the_injected_observation_clock() {
        let now = at("2026-10-19T13:40:00Z");
        let mut record = Record::measured();
        record.first_observed = Some(now + Duration::seconds(2));
        for row in &mut record.queue {
            row["step"]["metadata"]["waiting_on"] =
                json!({"on":"person","id":"emp-david","since":now,"why":"decision"});
        }
        let stub = record.serve(now + Duration::seconds(2)).await;
        let observer = JobsIdleActorWatch::new(
            stub.base.clone(),
            stub.base.clone(),
            Arc::new(boss_core::platform_owner::Fixed("emp-owner".into())),
            Arc::new(boss_people_client::FakePeopleClient::new().with_employee("emp-david")),
            Arc::new(boss_clock_client::FixedClockClient::new(
                boss_clock_client::ClockNow {
                    now: now + Duration::seconds(3),
                    simulated: false,
                    epoch_start: None,
                    epoch_end: None,
                    paused: false,
                    restart_in_progress: false,
                    warp_factor: None,
                },
            )),
        );
        observer
            .invoke(&args(), &ctx("2026-10-19T13:40:00Z"))
            .await
            .unwrap();
        assert!(
            stub.sent().is_empty(),
            "the server receipt follows the tick, not the observation clock"
        );
    }

    #[test]
    fn immutable_observation_bounds_every_wait_and_detects_rewrites() {
        let first = at("2026-10-19T13:00:00Z");
        let mut declared = b();
        declared.person_wait_minutes = Some(60);
        declared.wait_minutes = Some(60);
        for target in ["person", "packet"] {
            let value = json!({"on":target,"id":"target","since":first,"why":"dependency"});
            let wait = WaitingOn::parse(&value).unwrap();
            let observed = json!({"waiting_on":value,"observed_at":first});
            assert!(wait.observed_active(&observed, first + Duration::minutes(59), &declared));
            assert!(!wait.observed_active(&observed, first + Duration::minutes(60), &declared));
            let mut rewritten = value.clone();
            rewritten["since"] = json!(first + Duration::minutes(50));
            assert!(!WaitingOn::parse(&rewritten).unwrap().observed_active(
                &observed,
                first + Duration::minutes(59),
                &declared
            ));
            rewritten = value;
            rewritten["why"] = json!("new explanation");
            assert!(!WaitingOn::parse(&rewritten).unwrap().observed_active(
                &observed,
                first + Duration::minutes(59),
                &declared
            ));
        }
    }

    #[tokio::test]
    async fn a_packet_cannot_suppress_its_own_nomination() {
        let mut record = Record::measured();
        let row = &mut record.queue[0];
        let id = row["job_id"].as_str().unwrap().to_string();
        row["step"]["metadata"]["waiting_on"] = json!({
            "on":"packet", "id":id, "since":"2026-10-19T13:00:00Z", "why":"self",
        });
        let path: &'static str = Box::leak(format!("/api/jobs/{id}").into_boxed_str());
        record
            .wait_targets
            .push((path, json!({"id":id,"status":"open","kind":"backlog-item"})));
        let alarm = tick(&record, "2026-10-19T13:40:00Z").await;
        assert_eq!(
            alarm[0].1["metadata"]["nominations"]
                .as_array()
                .unwrap()
                .len(),
            4
        );
    }

    #[tokio::test]
    async fn current_person_waits_do_not_repeat_the_idle_alarm() {
        let now = at("2026-10-19T13:40:00Z");
        let mut record = Record::measured();
        for row in &mut record.queue {
            row["step"]["metadata"]["waiting_on"] = json!({
                "on": "person", "id": "emp-david", "since": "2026-10-19T13:00:00Z",
                "why": "David chooses the capacity before this nominated build can proceed",
            });
        }
        let stub = record.serve(now).await;
        let mut declared = args();
        declared.push(("person_wait_minutes".into(), Value::Int(1440)));
        handler(&stub)
            .invoke(&declared, &ctx("2026-10-19T13:40:00Z"))
            .await
            .unwrap();
        assert!(
            stub.writes().is_empty(),
            "a current declared person wait is not an idle actor: {:?}",
            stub.sent()
        );
    }

    #[test]
    fn waiting_on_is_a_typed_step_declaration_with_a_finite_person_bound() {
        let now = at("2026-10-19T13:40:00Z");
        let wait = json!({"on":"person", "id":"emp-david", "since":"2026-10-18T13:40:01Z", "why":"capacity choice"});
        let mut exact = wait.clone();
        exact["since"] = json!("2026-10-18T13:40:00Z");
        let mut expired = wait.clone();
        expired["since"] = json!("2026-10-18T13:39:59Z");
        let cases = [
            ("under person bound", wait.clone(), Some(1440), false, true),
            (
                "v1 has no person suppression",
                wait.clone(),
                None,
                false,
                false,
            ),
            ("exact person bound", exact, Some(1440), false, false),
            ("expired person bound", expired, Some(1440), false, false),
        ];
        for (label, value, bound, open, expected) in cases {
            let mut declared = b();
            declared.wait_minutes = None;
            declared.person_wait_minutes = bound;
            assert_eq!(
                WaitingOn::parse(&value).is_some_and(|w| (w.on == WaitTarget::Person || open)
                    && w.observed_active(
                        &json!({"waiting_on":value,"observed_at":w.since}),
                        now,
                        &declared
                    )),
                expected,
                "{label}"
            );
        }
        let mut declared = b();
        declared.person_wait_minutes = Some(1440);
        for (key, value) in [
            ("on", json!("unknown")),
            ("on", json!(7)),
            ("id", json!("  ")),
            ("why", json!("")),
            ("since", json!("bad")),
            ("since", json!("2026-10-20T13:40:00Z")),
        ] {
            let mut invalid = wait.clone();
            invalid[key] = value;
            assert!(
                !WaitingOn::parse(&invalid).is_some_and(|w| w.observed_active(
                    &json!({"waiting_on":invalid,"observed_at":w.since}),
                    now,
                    &declared
                )),
                "{invalid}"
            );
        }
        for key in ["on", "id", "since", "why"] {
            let mut invalid = wait.clone();
            invalid.as_object_mut().unwrap().remove(key);
            assert!(WaitingOn::parse(&invalid).is_none(), "missing {key}");
        }
        let packet = json!({"on":"packet", "id":"closed-or-open", "since":"2020-01-01T00:00:00Z", "why":"wait for landing"});
        assert!(
            !WaitingOn::parse(&packet).unwrap().observed_active(
                &json!({"waiting_on":packet,"observed_at":"2020-01-01T00:00:00Z"}),
                now,
                &declared
            ),
            "an open packet cannot outlive its immutable first-observation bound"
        );
        for value in [
            Value::Int(0),
            Value::Int(-1),
            Value::Int(i64::MAX),
            Value::String("1440".into()),
        ] {
            let mut args = args();
            args.push(("person_wait_minutes".into(), value));
            assert!(bounds(&args).unwrap_err().contains("person_wait_minutes"));
        }
    }

    #[tokio::test]
    async fn packet_waits_read_the_named_target_and_never_hide_other_ready_work() {
        const ID: &str = "11111111-0000-4000-8000-000000000001";
        const PATH: &str = "/api/jobs/11111111-0000-4000-8000-000000000001";
        let mut record = Record::measured();
        for row in &mut record.queue {
            row["step"]["metadata"]["waiting_on"] = json!({
                "on":"packet", "id":ID, "since":"2020-01-01T00:00:00Z", "why":"the named car must land",
            });
        }
        record.wait_targets = vec![(
            PATH,
            json!({"id":ID, "status":"open", "kind":"ship-a-change"}),
        )];
        assert!(tick(&record, "2026-10-19T13:40:00Z").await.is_empty());
        record.queue[0]["step"]["metadata"]["waiting_on"] = Json::Null;
        let mixed = tick(&record, "2026-10-19T13:40:00Z").await;
        assert_eq!(mixed.len(), 1);
        assert_eq!(
            mixed[0].1["metadata"]["nominations"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            mixed[0].1["metadata"]["oldest_nomination"],
            record.queue[0]["job_id"]
        );
        for target in [
            json!({"id":ID,"status":"open","kind":"work-session"}),
            json!({"id":ID,"status":"closed"}),
            json!({"status":"open"}),
            json!({"id":"other","status":"open"}),
        ] {
            record.wait_targets = vec![(PATH, target)];
            let alarm = tick(&record, "2026-10-19T13:40:00Z").await;
            assert_eq!(
                alarm[0].1["metadata"]["nominations"]
                    .as_array()
                    .unwrap()
                    .len(),
                4
            );
        }
        record.wait_targets.clear(); // real HTTP404 is an unread target, not permission to suppress.
        assert_eq!(
            tick(&record, "2026-10-19T13:40:00Z").await[0].1["metadata"]["nominations"]
                .as_array()
                .unwrap()
                .len(),
            4
        );
    }

    /// THE FINISH LINE. A replay of 2026-10-19 12:52Z to 13:40Z, one
    /// tick every five minutes as the shipped rule fires: silent while
    /// the last run's close is inside the thirty minutes, ONE alarm at
    /// the first tick past it, and nothing after, because the alarm it
    /// filed is open. The alarm names agent-claude-b and every held
    /// nomination, f17627b6 among them, the last run, and the session's
    /// last prompt.
    #[tokio::test]
    async fn a_replay_of_the_measured_stall_files_exactly_one_alarm() {
        let mut record = Record::measured();
        let mut filed: Vec<(String, Json)> = Vec::new();
        let mut minute = 55;
        while minute <= 100 {
            let now = format!("2026-10-19T{:02}:{:02}:00Z", 12 + minute / 60, minute % 60);
            let sent = tick(&record, &now).await;
            for (path, body) in &sent {
                assert_eq!(path, "POST /api/jobs");
                let mut row = body.clone();
                row["id"] = json!(format!("alarm-{now}"));
                record.alarms.push(row);
                filed.push((now.clone(), body.clone()));
            }
            minute += 5;
        }
        assert_eq!(filed.len(), 1, "{filed:#?}");
        let (when, body) = &filed[0];
        assert_eq!(when, "2026-10-19T13:25:00Z", "first tick past 12:52Z + 30m");
        assert_eq!(body["kind"], "backlog-item");
        assert_eq!(body["priority"], "critical");
        assert_eq!(body["owner_id"], "emp-owner");
        assert!(
            body.get("assignee_id").is_none(),
            "never routed to the idle actor"
        );
        let m = &body["metadata"];
        assert_eq!(m[ACTOR_KEY], B);
        assert_eq!(m["scope"], SCOPE);
        assert_eq!(m["input_channel"], "telemetry/monitoring");
        assert_eq!(m["nominations"].as_array().unwrap().len(), 4);
        assert_eq!(
            m["oldest_nomination"],
            "3e2c8ddc-0000-4000-8000-000000000004"
        );
        assert_eq!(m["last_run"]["id"], "run-last");
        assert_eq!(m["silent_since"], "2026-10-19T12:52:00+00:00");
        assert_eq!(m["silent_minutes"], 33);
        assert_eq!(m["session"]["id"], "eaf1cfac-session");
        assert_eq!(m["session"][HEARTBEAT], "2026-10-19T12:52:30+00:00");
        let detail = m["detail"].as_str().unwrap();
        for named in [
            B, "f17627b6", "870dbfe4", "bbc13a4e", "3e2c8ddc", "run-last", "eaf1cfac",
        ] {
            assert!(detail.contains(named), "the alarm names {named}: {detail}");
        }
        let title = body["title"].as_str().unwrap();
        assert!(title.contains(B) && title.contains("33m"), "{title}");
    }

    /// Closing the alarm re-arms: the same stall read with the alarm
    /// closed files again.
    #[tokio::test]
    async fn a_closed_alarm_re_arms_the_watch() {
        let mut record = Record::measured();
        record.alarms.push(json!({
            "id": "al-1", "status": "open", "metadata": {"scope": SCOPE, ACTOR_KEY: B},
        }));
        assert!(
            tick(&record, "2026-10-19T13:40:00Z").await.is_empty(),
            "held by the open alarm"
        );
        record.alarms[0]["status"] = json!("closed");
        assert_eq!(
            tick(&record, "2026-10-19T13:40:00Z").await.len(),
            1,
            "closed: re-armed"
        );
    }

    /// Silent while ANY run of the actor is open, under any spelling.
    #[tokio::test]
    async fn an_open_run_holds_the_watch_silent() {
        for spelling in [B, B_ALIAS] {
            let mut record = Record::measured();
            record.open_runs = vec![json!({
                "id": "run-open", "kind": "agent-run", "status": "open",
                "metadata": {"packet": "anything", "agent": spelling},
            })];
            assert!(
                tick(&record, "2026-10-19T13:40:00Z").await.is_empty(),
                "{spelling}"
            );
        }
    }

    /// Silent when no urgent nomination is ready: standard work only,
    /// or the urgent build already claimed (the urgent-item watch's).
    #[tokio::test]
    async fn no_ready_urgent_nomination_is_silence() {
        let mut record = Record::measured();
        record.queue.retain(|r| r["priority"] == "standard");
        assert!(tick(&record, "2026-10-19T13:40:00Z").await.is_empty());
        let mut record = Record::measured();
        let urgent = boss_core::priority::word(boss_core::job::Priority::Urgent)
            .expect("urgent is a stored word");
        for r in record.queue.iter_mut().filter(|r| r["priority"] == urgent) {
            r["step"]["status"] = json!("active");
        }
        assert!(tick(&record, "2026-10-19T13:40:00Z").await.is_empty());
    }

    #[tokio::test]
    async fn an_assigned_maintenance_outcome_or_human_only_act_is_not_idle_work() {
        let mut record = Record::measured();
        let nomination = Some("2026-10-18T20:30:00Z");
        let mut aborted = queue_row("maintenance", "urgent", "aborted", "ready", nomination);
        aborted["workflow"] = json!("node-maintenance-window");
        aborted["step"]["kind"] = json!("outcome");
        aborted["step"]["metadata"]["outcome_kind"] = json!("withdrawn");
        let mut hands_on = queue_row("maintenance", "urgent", "hands-on", "ready", nomination);
        hands_on["workflow"] = json!("node-maintenance-window");
        hands_on["step"]["kind"] = json!("task");
        hands_on["step"]["metadata"]["human_only"] = json!(true);
        record.queue = vec![aborted, hands_on];
        let now = "2026-10-19T13:40:00Z";
        assert!(tick(&record, now).await.is_empty());

        let mut build = queue_row("buildable", "urgent", "build", "ready", nomination);
        build["step"]["kind"] = json!("task");
        build["step"]["metadata"]["human_only"] = json!(false);
        record.queue.push(build);
        let sent = tick(&record, now).await;
        assert_eq!(sent[0].0, "POST /api/jobs");
        let held = sent[0].1["metadata"]["nominations"].as_array().unwrap();
        assert_eq!(held.len(), 1, "{held:?}");
        assert_eq!(held[0]["packet"], "buildable");
    }

    /// A run that moved inside the bound holds it, even when it is not
    /// the newest-admitted run.
    #[tokio::test]
    async fn a_run_that_moved_inside_the_bound_holds_the_watch() {
        let mut record = Record::measured();
        let mut late = last_run_row();
        late["id"] = json!("run-older-closed-late");
        late["steps"][1]["completed_at"] = json!("2026-10-19T13:20:00Z");
        record.runs.push(late);
        assert!(tick(&record, "2026-10-19T13:40:00Z").await.is_empty());
    }

    /// No open session is named as the cause, not skipped.
    #[tokio::test]
    async fn an_actor_with_no_open_session_is_named_as_such() {
        let mut record = Record::measured();
        record.sessions.clear();
        let sent = tick(&record, "2026-10-19T13:40:00Z").await;
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1["metadata"]["session"], Json::Null);
        assert!(
            sent[0].1["metadata"]["detail"]
                .as_str()
                .unwrap()
                .contains("NO open work-session")
        );
    }

    #[tokio::test]
    async fn an_empty_agents_registry_is_refused_not_read_as_no_agents() {
        let stub = listing_stub::serve(vec![("/api/agents", listing_stub::empty_listing())]).await;
        let err = handler(&stub)
            .invoke(&args(), &ctx("2026-10-19T13:40:00Z"))
            .await
            .unwrap_err();
        assert!(
            matches!(err, HandlerError::Permanent(ref m) if m.contains("agents")),
            "{err}"
        );
        assert!(stub.writes().is_empty());
    }

    #[tokio::test]
    async fn a_firing_without_an_instant_is_a_permanent_refusal() {
        let stub = listing_stub::serve(vec![]).await;
        let mut c = ctx("2026-10-19T13:40:00Z");
        c.event_payload = json!({"_day": "2026-10-19"});
        let err = handler(&stub).invoke(&args(), &c).await.unwrap_err();
        assert!(
            matches!(err, HandlerError::Permanent(ref m) if m.contains("_at")),
            "{err}"
        );
    }

    /// The shipped row: urgent and emergency, thirty minutes, on a
    /// cadence of minutes (a daily or hourly tick would let the stall
    /// run past its bound by most of the window).
    #[test]
    fn the_shipped_rule_watches_urgent_and_emergency_for_thirty_minutes() {
        let raw =
            boss_dispatcher::rules::registry::parse_raw_path(boss_testing::dispatcher_rules_dir())
                .expect("parse the shipped rule registry");
        let rule = raw
            .rules
            .iter()
            .find(|r| r.do_steps.iter().any(|d| d.handler == HANDLER))
            .expect("a shipped rule invokes this handler");
        let args: Vec<(String, Value)> = rule
            .do_steps
            .iter()
            .flat_map(|d| d.args.iter())
            .map(|(k, v)| {
                let v = v.trim();
                let value = match v.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                    Some(s) => Value::String(s.to_string()),
                    None => Value::Int(v.parse().unwrap_or(-1)),
                };
                (k.clone(), value)
            })
            .collect();
        let declared = bounds(&args).unwrap_or_else(|e| panic!("{}: {e}", rule.name));
        assert_eq!(
            declared.priorities,
            BTreeSet::from(["critical".to_string()])
        );
        assert_eq!(declared.idle_minutes, 30);
        assert_eq!(declared.wait_minutes, Some(1440));
        assert_eq!(declared.refile, Some(Duration::hours(24)));
        // The hold is the row's declaration, not a default it inherits
        // unread (landed review c2eb4153 F2, 595e32f6).
        assert!(
            args.iter()
                .any(|(k, _)| k == super::super::common::HOLD_DAYS),
            "{}: declares no hold_days",
            rule.name
        );
        assert_eq!(declared.hold_window, Duration::days(7));
        let cadence = rule.schedule.as_ref().map(|s| s.cadence);
        assert!(
            matches!(
                cadence,
                Some(boss_dispatcher::rules::registry::Cadence::EveryNMinutes(n)) if n <= 10
            ),
            "{}: {cadence:?} — the bound is minutes, so the tick must be",
            rule.name
        );
    }

    #[test]
    fn the_handler_is_registered_under_its_name() {
        let h = JobsIdleActorWatch::new(
            "http://unused",
            "http://unused",
            Arc::new(boss_core::platform_owner::Fixed("emp-owner".into())),
            Arc::new(boss_people_client::AlwaysExistsPeople),
            Arc::new(boss_clock_client::WallClockClient),
        );
        assert_eq!(h.name(), HANDLER);
        assert!(
            crate::cascade::handler_emits().contains_key(HANDLER),
            "the cascade table knows what this handler emits"
        );
        assert!(
            crate::cascade::handler_emits()[HANDLER]
                .contains(&boss_jobs::events::STEP_FIRST_RECORDED),
            "the immutable observation is a real emitted fact"
        );
    }

    #[tokio::test]
    async fn d894_contract_own_alarm_is_not_some_other_actors_work() {
        let mut record = Record::measured();
        record.queue = vec![queue_row("own-alarm", "urgent", "triage", "ready", None)];
        record.alarms = vec![
            json!({"id":"own-alarm","status":"open","metadata":{"scope":SCOPE,ACTOR_KEY:"agent-claude"}}),
        ];
        assert!(
            tick(&record, "2026-10-19T13:40:00Z").await.is_empty(),
            "an alarm from this watch cannot become a new nomination"
        );
        record.alarms.clear();
        assert_eq!(
            tick(&record, "2026-10-19T13:40:00Z").await.len(),
            1,
            "a genuine directly assigned urgent item still alarms without a nomination stamp"
        );
    }

    /// The packets of the record's watched nominations, oldest first.
    fn packets(record: &Record) -> Vec<String> {
        nominations(&record.queue, &actor_b(), &b())
            .into_iter()
            .map(|n| n.packet)
            .collect()
    }

    fn path(id: &str) -> &'static str {
        Box::leak(format!("/api/jobs/{id}").into_boxed_str())
    }

    /// Serve each of `ids` as an open item whose JOB carries `metadata`.
    fn items(ids: &[String], metadata: &Json) -> Vec<(&'static str, Json)> {
        ids.iter()
            .map(|id| {
                (
                    path(id),
                    json!({"id": id, "kind": "backlog-item", "status": "open",
                           "metadata": metadata}),
                )
            })
            .collect()
    }

    const TICK: &str = "2026-10-19T13:40:00Z";

    /// How many nominations the one alarm of a tick names; zero when the
    /// tick filed none.
    async fn held(record: &Record) -> usize {
        let sent = tick(record, TICK).await;
        assert!(sent.len() <= 1, "{sent:?}");
        sent.first().map_or(0, |(_, b)| {
            b["metadata"]["nominations"].as_array().unwrap().len()
        })
    }

    /// A NOMINATION WAITS ON ITS PACKET'S OWN BLOCK TOO (backlog e83a95c6).
    /// Measured 2026-12-01: of the four nominations alarmed for agent-codex
    /// three times in 35 minutes, 78cf1eba and 325608c5 stood behind a
    /// `boss block`, which is the JOB's `waiting_on`, and this watch read
    /// the step's alone. The block counts while its blocker is open, and
    /// the nomination counts again at the first tick after it closes —
    /// whether or not the edge was cleared. Every read that does not show
    /// an open blocker leaves the nomination counted.
    #[tokio::test]
    async fn a_block_on_the_packet_is_not_idle_work_until_its_blocker_closes() {
        const ON: &str = "22222222-0000-4000-8000-000000000002";
        let mut record = Record::measured();
        let ids = packets(&record);
        assert_eq!(ids.len(), 4);
        let board = |metadata: Json, blocker: Option<Json>| {
            let mut answers = items(&ids, &metadata);
            answers.extend(blocker.map(|b| (path(ON), b)));
            answers
        };
        let whole = json!({"waiting_on": ON});
        let open = json!({"id": ON, "kind": "backlog-item", "status": "open"});
        record.wait_targets = board(whole.clone(), Some(open.clone()));
        assert_eq!(held(&record).await, 0, "all four wait on an open packet");

        // One of the four does not wait: it alone is the idle work.
        let mut mixed = board(whole.clone(), Some(open.clone()));
        mixed[0].1["metadata"] = json!({"waiting_on": ""});
        record.wait_targets = mixed;
        assert_eq!(held(&record).await, 1);

        for (blocker, why) in [
            (
                Some(json!({"id": ON, "kind": "backlog-item", "status": "closed"})),
                "closed",
            ),
            (None, "unread (404)"),
            (
                Some(json!({"id": "other", "kind": "x", "status": "open"})),
                "another row",
            ),
            (
                Some(json!({"id": ON, "kind": "work-session", "status": "open"})),
                "a session",
            ),
            (Some(json!({"data": [open.clone()], "total": 1})), "no row"),
        ] {
            record.wait_targets = board(whole.clone(), blocker);
            assert_eq!(held(&record).await, 4, "blocker {why}");
        }

        // A packet that names itself waits on nothing.
        record.wait_targets = items(&ids[..1], &json!({"waiting_on": ids[0]}));
        assert_eq!(held(&record).await, 4);

        // A block on ONE STEP ends when that step does, its packet still open.
        let step = json!({"waiting_on": ON, "waiting_on_step": "merged"});
        for (status, want) in [
            ("pending", 0),
            ("ready", 0),
            ("active", 0),
            ("completed", 4),
            ("skipped", 4),
        ] {
            let mut on = open.clone();
            on["steps"] = json!([{"spec_slug": "merged", "status": status}]);
            record.wait_targets = board(step.clone(), Some(on));
            assert_eq!(held(&record).await, want, "its step is {status}");
        }
        record.wait_targets = board(step, Some(open));
        assert_eq!(held(&record).await, 4, "the blocker has no such step");
    }

    /// The open alarm reads the same judgement: every nomination blocked is
    /// no idle work, and a block that could not be read is no recovery.
    #[tokio::test]
    async fn an_open_alarm_recovers_on_blocked_work_and_never_on_an_unread_block() {
        const ON: &str = "22222222-0000-4000-8000-000000000002";
        let mut record = Record::measured();
        record.alarms = vec![idle_alarm()];
        let ids = packets(&record);
        let blocked = items(&ids, &json!({"waiting_on": ON}));
        record.wait_targets = blocked.clone();
        assert!(
            tick(&record, TICK).await.is_empty(),
            "the blocker was not read, so nothing recovered"
        );
        record.wait_targets.push((
            path(ON),
            json!({"id": ON, "kind": "backlog-item", "status": "open"}),
        ));
        let sent = tick(&record, TICK).await;
        assert!(
            sent.iter()
                .any(|(_, b)| b.get("recovered_at").is_some_and(|v| !v.is_null())),
            "{sent:?}"
        );
    }

    const CARS: &str = "/api/jobs?kind=ship-a-change&status=open";
    const CAR: &str = "81955a61-0000-4000-8000-000000000001";

    /// A green car standing at its review that answers `item` whole.
    fn car(item: &str) -> Json {
        json!({
            "id": CAR, "kind": "ship-a-change", "status": "open",
            "metadata": {"branch": "feat/its-fix", "backlog_item": item},
            "steps": [
                {"spec_slug": "gate", "status": "completed"},
                {"spec_slug": "review", "status": "active", "metadata": {"hold_sha": "b".repeat(40)}},
            ],
        })
    }

    /// AN ITEM WHOSE FIX IS IN AN OPEN CAR IS NOT IDLE WORK (backlog
    /// e83a95c6, scope_note_carried_work): a closed run's claim is handed
    /// back while its car stands in review (item 70192032), so the build
    /// reads ready with nothing left to start. What is still owed stays
    /// counted: a car returned for changes, one that has not passed its
    /// gate, one that answers only part, and cars that could not be read.
    #[tokio::test]
    async fn a_build_whose_fix_is_in_an_open_car_is_not_idle_work() {
        let mut record = Record::measured();
        let item = packets(&record)[0].clone();
        record.queue.retain(|r| r["job_id"] == json!(item));
        let board = |car: Json| vec![(CARS, listing(vec![car.clone()])), (path(CAR), car)];

        record.wait_targets = board(car(&item));
        assert_eq!(held(&record).await, 0, "in review");
        let mut bundled = car("another");
        bundled["metadata"]["also_answers"] = json!([item]);
        record.wait_targets = board(bundled);
        assert_eq!(held(&record).await, 0, "a bundle member");

        let with = |key: &str, value: Json| {
            let mut c = car(&item);
            c[key] = value;
            c
        };
        let mut part = car(&item);
        part["metadata"] = json!({"branch": "feat/a-piece", "partial_item": item});
        let mut red = car(&item);
        red["metadata"]["base_regate"] = json!({"head": "h1",
            "red": {"gate_run": "g1", "head": "h1", "returned": true, "verdict": "failed"}});
        for (c, why) in [
            (with("status", json!("closed")), "closed"),
            (
                with("steps", json!([{"spec_slug": "gate", "status": "ready"}])),
                "has not passed its gate",
            ),
            (with("steps", json!([])), "shows no gate"),
            (part, "answers part of it"),
            (red, "returned for a dock red"),
            (car("another"), "answers another item"),
        ] {
            record.wait_targets = board(c);
            assert_eq!(held(&record).await, 1, "a car that {why}");
        }
        record.wait_targets = vec![(CARS, json!({"total": 1}))];
        assert_eq!(held(&record).await, 1, "cars unread");
        record.wait_targets.clear();
        assert_eq!(held(&record).await, 1, "cars unread (404)");

        // Only the build is the car's: the item's other steps are not.
        record.wait_targets = board(car(&item));
        record.queue[0]["step"]["spec_slug"] = json!("prove-delivery");
        assert_eq!(held(&record).await, 1);
    }

    /// A CHANGES verdict returned the build to its nominee: the car is open
    /// and the repair is the idle work (74515a2c, alarmed 2026-12-15). Once
    /// the repaired head is the one held, the same note is history.
    #[tokio::test]
    async fn a_car_returned_for_changes_is_idle_work_until_its_repair_is_in() {
        let mut record = Record::measured();
        let item = packets(&record)[0].clone();
        record.queue.retain(|r| r["job_id"] == json!(item));
        let note = |car: &str, head: &str| json!({"car": car, "head": head, "review": "r1"});
        let (old, new) = ("a".repeat(40), "b".repeat(40));
        record.wait_targets = vec![(CARS, listing(vec![car(&item)])), (path(CAR), car(&item))];
        record.queue[0]["step"]["metadata"]["returned_for_changes"] = note(CAR, &new);
        assert_eq!(held(&record).await, 1, "the held head is the one refused");
        record.queue[0]["step"]["metadata"]["returned_for_changes"] = note(CAR, &old);
        assert_eq!(held(&record).await, 0, "the repair is in");
        record.queue[0]["step"]["metadata"]["returned_for_changes"] = note("another-car", &new);
        assert_eq!(held(&record).await, 0, "another car's note");
        // The car could not be read whole, so the repair may be owed.
        record.queue[0]["step"]["metadata"]["returned_for_changes"] = note(CAR, &old);
        record.wait_targets.pop();
        assert_eq!(held(&record).await, 1, "unread");
    }

    const CLOSED: &str = "/api/jobs?kind=backlog-item&status=closed&metadata_has=idle_actor";

    /// The alarm a tick filed, closed at `at`.
    fn closed(body: &Json, at: &str) -> Json {
        let mut row = body.clone();
        row["id"] = json!("8d2c735a-closed");
        row["status"] = json!("closed");
        row["metadata"]["closed_at"] = json!(at);
        row
    }

    /// A CLOSED ALARM ANSWERS FOR THE SET IT NAMED, INSIDE ITS BOUND
    /// (backlog e83a95c6). Measured 2026-12-01: d61c5d9d filed 15:50Z and
    /// closed 15:59:56Z, 8d2c735a filed 16:00Z and closed 16:16Z, 2c745669
    /// filed 16:20Z, one held set in all three. The bound is the rule's
    /// `refile_hours`; a set that changed, an alarm the machine had read
    /// recovered, a bound that passed and a read that failed each file.
    #[tokio::test]
    async fn a_closed_alarm_is_not_refiled_for_the_same_set_inside_its_bound() {
        let mut record = Record::measured();
        let filed = tick(&record, TICK).await.remove(0).1;
        let answered = |row: Json| vec![(CLOSED, listing(vec![row]))];

        // Closed AFTER this tick's instant too: 465fac00 closed 06:04:38Z
        // while the 06:00Z firing was still running.
        for at in [
            "2026-10-19T13:35:00Z",
            "2026-10-19T13:44:38Z",
            "2026-10-18T13:41:00Z",
        ] {
            record.wait_targets = answered(closed(&filed, at));
            assert_eq!(held(&record).await, 0, "closed {at}");
        }

        record.wait_targets = answered(closed(&filed, "2026-10-18T13:40:00Z"));
        assert_eq!(held(&record).await, 4, "the bound passed");
        for (key, value, why) in [
            ("closed_at", Json::Null, "no closing instant"),
            ("held_set", Json::Null, "an alarm that recorded no set"),
            (
                "recovered_at",
                json!("2026-10-19T13:30:00Z"),
                "it had recovered",
            ),
            (ACTOR_KEY, json!("agent-codex"), "another actor's"),
        ] {
            let mut row = closed(&filed, "2026-10-19T13:35:00Z");
            row["metadata"][key] = value;
            record.wait_targets = answered(row);
            assert_eq!(held(&record).await, 4, "{why}");
        }
        record.wait_targets = vec![(CLOSED, json!({"total": 1}))];
        assert_eq!(held(&record).await, 4, "the closed alarms were not read");

        // The newest close answers, not an older one with the same set.
        let mut other = closed(&filed, "2026-10-19T13:36:00Z");
        other["metadata"]["held_set"] = json!("another set");
        record.wait_targets = vec![(
            CLOSED,
            listing(vec![closed(&filed, "2026-10-19T13:35:00Z"), other]),
        )];
        assert_eq!(held(&record).await, 4);
    }

    /// A changed held set alarms again at once: one gone, one added, one
    /// nominated anew, and one whose block closed.
    #[tokio::test]
    async fn a_changed_held_set_alarms_again_inside_the_bound() {
        const ON: &str = "22222222-0000-4000-8000-000000000002";
        let mut record = Record::measured();
        let ids = packets(&record);
        let blocked = |status: &str| {
            let mut answers = items(&ids[..1], &json!({"waiting_on": ON}));
            answers.push((
                path(ON),
                json!({"id": ON, "kind": "backlog-item", "status": status}),
            ));
            answers
        };
        record.wait_targets = blocked("open");
        let filed = tick(&record, TICK).await.remove(0).1;
        assert_eq!(
            filed["metadata"]["nominations"].as_array().unwrap().len(),
            3
        );
        let answer = (
            CLOSED,
            listing(vec![closed(&filed, "2026-10-19T13:35:00Z")]),
        );
        let with = |mut answers: Vec<(&'static str, Json)>| {
            answers.push(answer.clone());
            answers
        };
        record.wait_targets = with(blocked("open"));
        assert_eq!(held(&record).await, 0, "the same three");
        record.wait_targets = with(blocked("closed"));
        assert_eq!(held(&record).await, 4, "its block closed");

        record.wait_targets = with(blocked("open"));
        let same = record.queue.clone();
        record.queue.retain(|r| r["job_id"] != json!(ids[1]));
        assert_eq!(held(&record).await, 2, "one gone");
        record.queue = same;
        let row = record
            .queue
            .iter_mut()
            .find(|r| r["job_id"] == json!(ids[1]))
            .unwrap();
        row["step"]["metadata"][NOMINATION]["at"] = json!("2026-10-19T13:00:00Z");
        assert_eq!(held(&record).await, 3, "one nominated anew");
    }

    /// A rule row that declares no bound files as it did before: the bound
    /// is the row's to state, never a default.
    #[tokio::test]
    async fn a_row_with_no_refile_bound_files_on_every_close() {
        let mut record = Record::measured();
        let filed = tick(&record, TICK).await.remove(0).1;
        record.wait_targets = vec![(
            CLOSED,
            listing(vec![closed(&filed, "2026-10-19T13:35:00Z")]),
        )];
        let stub = record.serve(at(TICK)).await;
        let mut bare = args();
        bare.retain(|(k, _)| k != "refile_hours");
        handler(&stub).invoke(&bare, &ctx(TICK)).await.unwrap();
        assert!(stub.writes().contains(&"POST /api/jobs".to_string()));
    }
}
