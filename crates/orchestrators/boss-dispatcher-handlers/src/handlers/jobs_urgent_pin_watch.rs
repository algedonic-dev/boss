//! `jobs.urgent_pin_watch`: an urgent step that stands READY on an agent
//! past a bound with no run is an alarm, and the row that fires it also
//! declares which of urgent-first's exits are open (backlog 3eb1d84d).
//!
//! THE CASE. From about 19:40Z on 2026-11-29 to 02:56Z on 11-30 the
//! builder's only urgent item, 8132a435, stood ready with its gate red
//! (f7ddb3e3) and nobody repairing it. `boss dispatch` refused every
//! other build URGENT FIRST while four builder slots stood free, and
//! nothing said so. Two faults, so two halves: the door yields past an
//! urgent item nobody can start now (boss-cli `urgent_first`), and an
//! urgent nomination that stands unstarted past a bound is an alarm
//! whether or not the door passed it. The second half is what makes the
//! first one safe: an exit with no alarm is a silent pin turned into a
//! silent skip.
//!
//! ONE ROW, TWO READERS (designs 232036e3 order 2 and 43dae74a's
//! config_form: conditions and bound are configuration rows). `boss
//! dispatch` reads `yields` off the row's live ACTIVE version, and this
//! handler reads the bound, so a change to either is one publish of one
//! row through `POST /api/dispatcher/rules`, with no deploy. The words
//! `yields` may hold are [`Exit`], one definition for both readers, and
//! a word neither knows is refused by both.
//!
//! WHAT A PIN IS: a `ready` step on an open packet of a watched kind and
//! priority, assigned to an id the agents registry names, that no open
//! agent-run carries. It has stood since the later of its recorded ready
//! flip (the queue-age lens) and the nomination that gave it to its
//! holder. A recorded wait, a red gate and a person's move are pins too,
//! each named with its reason: they are why the item is not moving, not
//! a reason to say nothing.
//!
//! AN UNOWNED STEP IS A PIN TOO (backlog 8756ed61; design 374a5dac
//! decision 1, 2026-12-12): a ready step of agent work (it carries the
//! protocol's `agent_profile` block) that nobody holds, standing since its
//! ready flip, named unowned. Measured 2026-12-12 ~20:30Z: 25 of 31 open
//! urgent items stood ready with no assignee, the oldest from 11-22, and
//! this watch saw none of them, because
//! `an-urgent-item-is-released-when-unrun-and-rescoped-when-long` hands an
//! unrun urgent claim back to nobody after 6 h. That release stays: freeing
//! a dead claim is right, and it no longer hides the step from here.
//!
//! ONE ALARM PER STATION, AND IT FOLLOWS THE NEWEST PIN. The episode is
//! the pin that crossed the bound last, so a new one is appended to the
//! open alarm instead of filing a second, and `pins` is kept current.
//! An alarm per item would be urgent packets this same door counts. A
//! reading with no pin past the bound holds the alarm open RECOVERED for
//! the rule's window (`alarm_item::Recovery`).
//!
//! A CAR ALREADY CARRIES IT, AND THE LINE SAYS SO (backlog e83a95c6). A
//! closed run's claim is handed back while its car stands in review, so
//! the build reads ready with nothing to start, and the line said "the
//! record names no reason; start it, or lower it". It stays a pin and
//! names the open car (`open_work`).
//!
//! A CLOSED ALARM ANSWERS FOR THE PINS IT NAMED, inside the rule's
//! `refile_hours` (`alarm_item::answered`; the same item: 465fac00 closed
//! 2026-12-14 06:04:38Z and was back as a82e6944 at 06:05:11Z). The set is
//! the pins somebody could start: one that waits on an open packet or
//! stands in an open car's hands is listed and not in it, so its wait
//! ending or its car going away changes the set. While `refile_same_percent`
//! of the pins standing now were named at the close, the closed alarm still
//! answers (backlog 62304379): a board of 25 that moved by two is the board
//! somebody has just answered, and each refile was an urgent item that held
//! its seat's other starts.
//!
//! It files and never routes: no step is claimed, released, unnamed or
//! reordered here.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use boss_dispatcher::rules::expr::Value;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext, arg, arg_string};
use boss_jobs::channels::InputChannel;
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Map, Value as Json, json};

use super::alarm_item::{self, Held, Occurrence, Recovery};
use super::common::{
    api_client, declared_band, empty_roster_refusal, get_json, hold_window, in_declared_bands,
    jobs_where_slim, open_jobs_of_kind, owner_for_filing, rows_or_refuse, with_lane,
};
use super::jobs_agent_step_overdue::agent_identities;
use super::jobs_changes_return_the_build::text;
use super::open_work::{Carried, OpenWork, changes_note, names};

/// The handler's registered name.
pub const HANDLER: &str = "jobs.urgent_pin_watch";

/// The shipped row both readers take their configuration from.
pub const RULE: &str = "an-urgent-item-nobody-starts-is-alarmed";

/// The arg naming the exits that are open, comma-separated.
pub const YIELDS: &str = "yields";

/// The alarm's dedup key: the station it is filed for.
pub const STATION_KEY: &str = "urgent_pin_station";

/// Where the red rule (`a-red-gate-returns-the-build-to-its-station`)
/// records the red it returned a build for.
pub const RETURNED_FOR_RED: &str = "returned_for_red";

const QUEUE_AGE: &str = "/api/jobs/queue-age";

/// The most pins one alarm lists; `pinned` counts them all.
const PINS_LISTED: usize = 20;

/// A condition urgent-first may yield past. What is NOT here is not
/// configuration: a step another door already refuses (an open run, a
/// car carrying the item, a landed answer, a declared wait, no agent
/// block) is never startable whatever a row says, and a row that said
/// otherwise would name work the next door refuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Exit {
    /// The build's newest gate is a recorded red nobody is repairing.
    RedGate,
    /// Only a person can move the step.
    HumanOnly,
}

impl Exit {
    pub const ALL: [Exit; 2] = [Exit::RedGate, Exit::HumanOnly];

    pub fn word(self) -> &'static str {
        match self {
            Exit::RedGate => "red-gate",
            Exit::HumanOnly => "human-only",
        }
    }
}

/// The exits `declared` opens. An empty list opens none; a word that is
/// not an exit refuses the whole list, so a misspelling is loud rather
/// than an exit silently shut or opened.
pub fn exits(declared: &str) -> Result<BTreeSet<Exit>, String> {
    declared
        .split(',')
        .map(str::trim)
        .filter(|w| !w.is_empty())
        .map(|w| {
            Exit::ALL
                .into_iter()
                .find(|e| e.word() == w)
                .ok_or_else(|| {
                    format!(
                        "`{YIELDS}` names `{w}`, which is not an urgent-first exit ({})",
                        Exit::ALL.map(Exit::word).join(", ")
                    )
                })
        })
        .collect()
}

/// The rule's declaration.
#[derive(Debug, Clone, PartialEq)]
struct Config {
    station: String,
    kinds: BTreeSet<String>,
    priorities: BTreeSet<String>,
    bound: TimeDelta,
    /// How long a closed alarm answers for the pins it named.
    refile: Option<TimeDelta>,
    /// How much of what stands now it must have named to answer.
    same_percent: Option<u64>,
}

/// Parse the rule's args. Each is required, and a malformed one refuses
/// by name. `yields` is the door's, and it is judged here so a row the
/// door cannot read is refused where a machine runs it hourly, not only
/// at the next dispatch.
fn config(args: &[(String, Value)]) -> Result<Config, String> {
    let words = |name: &str| -> Result<BTreeSet<String>, String> {
        let said = arg_string(args, name).map_err(|e| e.to_string())?;
        let words: BTreeSet<String> = said
            .split(',')
            .map(str::trim)
            .filter(|w| !w.is_empty())
            .map(str::to_string)
            .collect();
        match words.is_empty() {
            true => Err(format!(
                "`{name}` names nothing, so the watch would read nothing"
            )),
            false => Ok(words),
        }
    };
    let priorities = words("priorities")?;
    if let Some(bad) = priorities.iter().find(|p| declared_band(p).is_none()) {
        return Err(format!(
            "`priorities` names `{bad}`, which is neither a priority band nor a word one \
             absorbs, so it would match no packet"
        ));
    }
    let bound = match arg(args, "pinned_hours") {
        Some(Value::Int(hours)) if *hours > 0 => TimeDelta::try_hours(*hours),
        _ => None,
    }
    .ok_or("`pinned_hours` must be a positive whole number of hours")?;
    exits(arg_string(args, YIELDS).map_err(|e| e.to_string())?)?;
    let station = arg_string(args, "station").map_err(|e| e.to_string())?;
    if station.trim().is_empty() {
        return Err("`station` must name the alarm's seat".into());
    }
    Ok(Config {
        station: station.to_string(),
        kinds: words("kinds")?,
        priorities,
        bound,
        refile: alarm_item::refile_bound(args)?,
        same_percent: alarm_item::refile_same_percent(args)?,
    })
}

fn parse_time(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

/// Is `step` agent work nobody holds: no assignee, and the agent block a
/// protocol's agent spec projects onto its steps
/// (`boss_jobs::agent_spec::PROFILE_KEY`)? A step without that block is
/// no agent's to start — a person's decision, a trigger — so it is not
/// an unowned pin.
fn unowned_agent_step(step: &Json) -> bool {
    text(step, "/assignee_id").trim().is_empty()
        && step
            .pointer(&format!("/metadata/{}", boss_jobs::agent_spec::PROFILE_KEY))
            .is_some_and(|p| !p.is_null())
}

/// The ready steps of `packet` an agent holds, or agent work nobody
/// holds (backlog 8756ed61: the 6 h release rule hands an unrun urgent
/// claim back to nobody, which took it out of this watch's view).
fn agent_ready<'a>(
    packet: &'a Json,
    agents: &'a BTreeSet<String>,
) -> impl Iterator<Item = &'a Json> + 'a {
    packet
        .get("steps")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter(move |s| {
            text(s, "/status") == "ready"
                && (agents.contains(text(s, "/assignee_id")) || unowned_agent_step(s))
        })
}

/// Might `row`, as the SLIM listing serves it, hold a pin: a ready step
/// an agent holds or nobody holds? The slim listing carries no step
/// `metadata` (boss-jobs http/jobs.rs `SLIM_STEP_DROPS`), so the
/// `agent_profile` test of [`agent_ready`] cannot be asked of it, and
/// asked anyway it answered no for every unowned step: the watch never
/// read one full row, and the unowned arm never fired in production
/// (review b2d2cc3a F1, 2026-12-12: 0 of 5500 listed steps carried
/// metadata while 11 urgent items stood ready and unowned past 6 h).
/// This only chooses which packets are read whole; [`pins`] judges the
/// full row.
fn may_hold_a_pin(row: &Json, agents: &BTreeSet<String>) -> bool {
    row.get("steps")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .any(|s| {
            let held = text(s, "/assignee_id").trim();
            text(s, "/status") == "ready" && (held.is_empty() || agents.contains(held))
        })
}

/// How an alarm line names a pin's holder.
fn holder(assignee: &str) -> &str {
    match assignee {
        "" => "nobody (unowned)",
        held => held,
    }
}

/// Is `row` a packet this watch reads: open, real, of a watched priority,
/// and not one of its own alarms? The priority is read as served, word or
/// number (design 67f17da0 D3; review c60157e0 F1: read as a string, an
/// urgent packet served 800 was not watched), and matched by the BAND its
/// number falls in, so a Critical packet typed 750 is watched like an
/// urgent one (review 6108c1ac A4, `common::in_declared_bands`).
fn watched(row: &Json, c: &Config) -> bool {
    text(row, "/status") == "open"
        && text(row, "/partition") == "real"
        && in_declared_bands(&row["priority"], &c.priorities)
        && row.pointer(&format!("/metadata/{STATION_KEY}")).is_none()
}

/// One urgent step standing unstarted on an agent past the bound.
#[derive(Debug, Clone, PartialEq)]
struct Pin {
    packet: String,
    step: String,
    slug: String,
    assignee: String,
    since: DateTime<Utc>,
    why: String,
    /// `why` only says the step is to be started or repaired: nothing on
    /// the record says it waits.
    startable: bool,
}

impl Pin {
    /// What makes this pin the same one at the next reading, `None` for
    /// one somebody else is moving: its step, since when it has stood, and
    /// the wait its own step declares.
    async fn member(&self, packet: &Json, step: &Json, work: &OpenWork<'_>) -> Option<String> {
        use boss_jobs::step_wait::{Declaration, Target};
        if work.blocked(packet).await {
            return None;
        }
        let wait = step
            .pointer("/metadata/waiting_on")
            .and_then(Declaration::parse);
        if let Some(wait) = wait
            .as_ref()
            .filter(|w| w.on == Target::Packet && !names(&w.id, &self.packet))
            && work.open_packet(&wait.id).await.is_some()
        {
            return None;
        }
        Some(format!(
            "{}@{} {}",
            self.step,
            self.since.to_rfc3339(),
            wait.map(|w| w.id).unwrap_or_default()
        ))
    }
}

/// Name on each pin the open car that carries its build, and answer the
/// pins somebody could start ([`alarm_item::Held`]).
async fn with_open_work(pinned: &mut [Pin], packets: &[Json], work: &OpenWork<'_>) -> Vec<String> {
    let mut held = Vec::new();
    for pin in pinned {
        let Some((packet, step)) = packets.iter().find_map(|p| {
            let steps = p.get("steps").and_then(Json::as_array)?;
            let step = steps.iter().find(|s| text(s, "/id") == pin.step)?;
            (text(p, "/id") == pin.packet).then_some((p, step))
        }) else {
            // Every pin was read off one of these packets; one that is not
            // found is held, never dropped from the set.
            held.push(pin.step.clone());
            continue;
        };
        let carried = work
            .carried(&pin.packet, &pin.slug, &changes_note(step))
            .await;
        let in_hand = matches!(carried, Some(Carried::InHand(_)));
        match carried {
            None => {}
            Some(Carried::InHand(car)) if pin.startable => pin.why = car,
            Some(Carried::InHand(car) | Carried::Owed(car)) => {
                pin.why = format!("{}; {car}", pin.why);
            }
            Some(Carried::Unread) => {
                pin.why = format!("{}; the open cars could not be read", pin.why);
            }
        }
        if !in_hand {
            held.extend(pin.member(packet, step, work).await);
        }
    }
    held
}

/// Why the record says the step is not moving, in the words the alarm
/// prints, and whether that leaves it somebody's to start: a step with no
/// recorded reason, or a red nobody has repaired.
fn recorded_why(packet: &Json, step: &Json) -> (String, bool) {
    let metadata = step.get("metadata").unwrap_or(&Json::Null);
    if let Some(on) = packet.get("metadata").and_then(boss_jobs::block::describe) {
        return (format!("waits on {on} (metadata.waiting_on)"), false);
    }
    if boss_jobs::human_only::declared(metadata) {
        return ("its step is human_only".into(), false);
    }
    if let Some(wait) = metadata
        .get("waiting_on")
        .and_then(boss_jobs::step_wait::Declaration::parse)
    {
        return (
            format!("its step waits on {}", alarm_item::clip(&wait.id, 80)),
            false,
        );
    }
    // A station pull claimed it and a door refused it on a fact about the
    // step or its packet (boss_jobs::step_release::PULL_REFUSED): the
    // refusal's first line says why, e.g. its fix is already on main as a
    // car open for its proof (review b2d2cc3a F2: e4fdfd80, 2026-12-12).
    // Still a pin: the item is not moving, and the alarm says why.
    if let Some(released) = metadata
        .get(boss_jobs::step_release::KEY)
        .filter(|r| r.get(boss_jobs::step_release::PULL_REFUSED) == Some(&Json::Bool(true)))
    {
        let why = text(released, "/why").lines().next().unwrap_or("").trim();
        if !why.is_empty() {
            return (
                format!("a pull refused it: {}", alarm_item::clip(why, 240)),
                false,
            );
        }
    }
    let why = match text(metadata, &format!("/{RETURNED_FOR_RED}/gate_run/id")) {
        "" => "the record names no reason; start it, or lower it".into(),
        gate => format!("gate-run {gate} is red and nobody has repaired it"),
    };
    (why, true)
}

/// The pins past the bound, oldest first. PURE. `rows` is the whole
/// queue-age lens: a held step it does not date at the same status is an
/// error naming the step, because an undated wait is neither late nor
/// on time.
fn pins(
    packets: &[Json],
    runs: &[Json],
    rows: &[Json],
    agents: &BTreeSet<String>,
    c: &Config,
    now: DateTime<Utc>,
) -> Result<Vec<Pin>, String> {
    let dated: BTreeMap<&str, &Json> = rows.iter().map(|r| (text(r, "/step_id"), r)).collect();
    let mut out = Vec::new();
    for packet in packets.iter().filter(|p| watched(p, c)) {
        let id = text(packet, "/id");
        for step in agent_ready(packet, agents) {
            let slug = text(step, "/spec_slug");
            if runs
                .iter()
                .any(|r| text(r, "/metadata/packet") == id && text(r, "/metadata/step") == slug)
            {
                continue;
            }
            let step_id = text(step, "/id");
            let row = dated.get(step_id);
            // Taken between the two reads: started, so not a pin.
            if row.is_some_and(|r| text(r, "/job_id") == id && text(r, "/status") == "active") {
                continue;
            }
            let flipped = row
                .filter(|r| {
                    !step_id.is_empty()
                        && text(r, "/job_id") == id
                        && text(r, "/status") == "ready"
                        && r.get("exact") == Some(&Json::Bool(true))
                })
                .and_then(|r| parse_time(text(r, "/since")))
                .ok_or_else(|| {
                    format!("{QUEUE_AGE} did not date ready step {step_id} (`{slug}`) of {id}")
                })?;
            let assignee = text(step, "/assignee_id");
            // An unowned step has no holder's nomination: it stands from
            // its ready flip.
            let nominated = step
                .pointer("/metadata/nomination_requested")
                .filter(|n| !assignee.is_empty() && text(n, "/assignee_id") == assignee)
                .and_then(|n| parse_time(text(n, "/at")));
            let since = nominated.map_or(flipped, |at| at.max(flipped));
            if now - since > c.bound {
                let (why, startable) = recorded_why(packet, step);
                out.push(Pin {
                    packet: id.to_string(),
                    step: step_id.to_string(),
                    slug: slug.to_string(),
                    assignee: assignee.to_string(),
                    since,
                    why,
                    startable,
                });
            }
        }
    }
    out.sort_unstable_by(|a, b| (a.since, &a.step).cmp(&(b.since, &b.step)));
    Ok(out)
}

pub struct JobsUrgentPinWatch {
    client: boss_core::machine_token::Client,
    jobs_base: String,
    owner: Arc<dyn boss_core::platform_owner::PlatformOwner>,
}

impl JobsUrgentPinWatch {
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
}

#[async_trait]
impl Handler for JobsUrgentPinWatch {
    fn name(&self) -> &'static str {
        HANDLER
    }

    async fn invoke(
        &self,
        args: &[(String, Value)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let rule = ctx.rule_name.as_str();
        let base = self.jobs_base.trim_end_matches('/');
        let c = config(args).map_err(HandlerError::Permanent)?;
        let window = hold_window(args).map_err(HandlerError::Permanent)?;
        let now = parse_time(text(&ctx.event_payload, "/_at")).ok_or_else(|| {
            HandlerError::Permanent(format!("{HANDLER} needs the sub-day firing's _at"))
        })?;

        let listing = get_json(&self.client, &format!("{base}/api/agents"), rule).await?;
        let agents: Vec<Json> =
            rows_or_refuse(&listing, "GET /api/agents").map_err(HandlerError::Downstream)?;
        let agents = agent_identities(&agents);
        if agents.is_empty() {
            return Err(empty_roster_refusal(
                HANDLER,
                "agents",
                "every instance runs at least one registered agent, and an empty read is a dark \
                 or narrowed registry: judging it would read every nomination as a person's",
            ));
        }

        let mut read = 0usize;
        let mut packets = Vec::new();
        for kind in &c.kinds {
            let rows = jobs_where_slim(
                &self.client,
                base,
                &format!("kind={kind}&status=open"),
                rule,
            )
            .await?;
            read += rows.len();
            for row in rows
                .iter()
                .filter(|r| watched(r, &c) && may_hold_a_pin(r, &agents))
            {
                let id = text(row, "/id");
                packets.push(
                    super::common::get_row(&self.client, &format!("{base}/api/jobs/{id}"), rule)
                        .await?,
                );
            }
        }
        let mut pinned = match packets.is_empty() {
            true => Vec::new(),
            false => {
                let runs = open_jobs_of_kind(&self.client, base, "agent-run", rule).await?;
                let lens = get_json(&self.client, &format!("{base}{QUEUE_AGE}"), rule).await?;
                let rows: Vec<Json> =
                    rows_or_refuse(&lens, QUEUE_AGE).map_err(HandlerError::Downstream)?;
                if lens.get("total").and_then(Json::as_u64) != Some(rows.len() as u64) {
                    return Err(HandlerError::Downstream(format!(
                        "{QUEUE_AGE} total does not match the {} rows it returned",
                        rows.len()
                    )));
                }
                pins(&packets, &runs, &rows, &agents, &c, now).map_err(HandlerError::Downstream)?
            }
        };

        let alarms = jobs_where_slim(
            &self.client,
            base,
            &format!("kind=backlog-item&status=open&metadata_has={STATION_KEY}"),
            rule,
        )
        .await?;
        let open = alarm_item::open_item(&alarms, STATION_KEY, &c.station);
        let work = OpenWork::new(&self.client, base, rule);
        let held = Held::mostly(
            with_open_work(&mut pinned, &packets, &work).await,
            c.same_percent,
        );
        let Some(newest) = pinned.last() else {
            // An open board that read empty is no reading of clear: a
            // denied read answers zero rows too (rule 21 class 2).
            let Some(alarm) = open.filter(|_| read > 0) else {
                return Ok(());
            };
            let evidence = format!(
                "At {}, no watched step stood ready on an agent, or on nobody, past the {} second \
                 bound with no run: {read} open packet(s) read.",
                now.to_rfc3339(),
                c.bound.num_seconds(),
            );
            return Recovery {
                client: &self.client,
                base,
                handler: HANDLER,
                key: STATION_KEY,
                rule,
            }
            .note(alarm, &evidence, now, window)
            .await;
        };

        if open.is_none()
            && alarm_item::is_answered(
                &self.client,
                base,
                STATION_KEY,
                &c.station,
                &held,
                now,
                c.refile,
                rule,
            )
            .await
        {
            return Ok(());
        }

        let lines: Vec<String> = pinned
            .iter()
            .rev()
            .take(PINS_LISTED)
            .map(|p| {
                format!(
                    "{} `{}` on {} since {}: {}",
                    &p.packet[..p.packet.len().min(8)],
                    p.slug,
                    holder(&p.assignee),
                    p.since.to_rfc3339(),
                    p.why
                )
            })
            .collect();
        let detail = format!(
            "At {}, {} urgent step(s) had stood ready on an agent, or on nobody, past the {} \
             second bound with no run, newest first: {}",
            now.to_rfc3339(),
            pinned.len(),
            c.bound.num_seconds(),
            lines.join("; "),
        );
        let occurrence = Occurrence::new(now.to_rfc3339(), &detail).in_episode(format!(
            "{}@{}",
            newest.step,
            newest.since.to_rfc3339()
        ));
        // Kept current on the open alarm; a tick that read the same pins
        // writes nothing.
        let named = json!({
            "pinned": pinned.len(),
            "pins": lines,
            alarm_item::HELD_SET: held.set,
            alarm_item::HELD_MEMBERS: held.recorded(),
        });
        let mut refresh: Map<String, Json> = named.as_object().cloned().unwrap_or_default();
        if open.is_some_and(|item| alarm_item::is_new_occurrence(item, &occurrence)) {
            refresh.insert("detail".into(), json!(detail));
        }
        let mut metadata = json!({
            "area": "dispatcher",
            "scope": "urgent-pin",
            STATION_KEY: c.station,
            "bound_seconds": c.bound.num_seconds(),
            "detail": detail,
        });
        if let (Some(m), Json::Object(named)) = (metadata.as_object_mut(), named) {
            m.extend(named);
        }
        let body = json!({
            "kind": "backlog-item",
            "title": "URGENT PINNED: urgent work stands ready, on an agent or unowned, past its bound with no run",
            "subject": {"subject_kind": "custom", "id": c.station},
            "owner_id": owner_for_filing(self.owner.as_ref(), rule).await,
            "priority": "critical",
            "status": "open",
            "tags": [],
            "metadata": with_lane(metadata, InputChannel::Telemetry),
        });
        alarm_item::raise(&self.client, base, open, body, &occurrence, refresh, rule).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::common::RECOVERED_AT;
    use super::super::listing_stub;
    use super::*;

    const NOW: &str = "2026-11-30T03:00:00Z";
    const ITEM: &str = "8132a435-0000-4000-8000-000000000001";
    const OPEN: &str = "/api/jobs?kind=backlog-item&status=open&full=false";
    const ALARMS: &str = "/api/jobs?kind=backlog-item&status=open&metadata_has=urgent_pin_station";
    const RUNS: &str = "/api/jobs?kind=agent-run&status=open";

    fn at(s: &str) -> DateTime<Utc> {
        parse_time(s).expect("an instant")
    }

    /// The measured pin: 8132a435's build, returned to ready for red gate
    /// f7ddb3e3 at 09:00Z on 11-29 and nominated to Codex.
    fn pinned_item() -> Json {
        json!({
            "id": ITEM, "kind": "backlog-item", "status": "open", "priority": "urgent",
            "partition": "real", "metadata": {},
            "steps": [{
                "id": "build-1", "spec_slug": "build", "status": "ready",
                "assignee_id": "agent-codex",
                "metadata": {
                    "nomination_requested": {"assignee_id": "agent-codex", "at": "2026-11-29T16:09:00Z"},
                    "returned_for_red": {"gate_run": {"id": "f7ddb3e3"}},
                },
            }],
        })
    }

    fn age(step: &str, since: &str) -> Json {
        json!({"step_id": step, "job_id": ITEM, "status": "ready", "since": since, "exact": true})
    }

    fn listing(rows: Vec<Json>) -> Json {
        json!({"data": rows, "total": rows.len()})
    }

    /// The open listing as the jobs API serves it at `full=false`: each
    /// step without `metadata` and `fields`, marked slim
    /// (`boss_jobs` http/jobs.rs `SLIM_STEP_DROPS`). Review b2d2cc3a F1,
    /// 2026-12-12: served whole here, the stub let the unowned arm read
    /// `agent_profile` off the listing, so its test passed while in
    /// production the watch dropped every unowned packet before its full
    /// row was read.
    fn slim(mut row: Json) -> Json {
        for step in row["steps"].as_array_mut().into_iter().flatten() {
            if let Some(step) = step.as_object_mut() {
                step.remove("metadata");
                step.remove("fields");
                step.insert(boss_core::job::SLIM_STEP_MARKER.into(), Json::Bool(true));
            }
        }
        row
    }

    fn open_listing(rows: Vec<Json>) -> Json {
        listing(rows.into_iter().map(slim).collect())
    }

    fn agents() -> Json {
        listing(vec![
            json!({"id": "agent-codex", "aliases": ["codex@algedonic.dev"]}),
        ])
    }

    fn args() -> Vec<(String, Value)> {
        let s = |v: &str| Value::String(v.into());
        vec![
            ("station".into(), s("algedonic")),
            ("kinds".into(), s("backlog-item")),
            ("priorities".into(), s("urgent,emergency")),
            ("pinned_hours".into(), Value::Int(6)),
            ("refile_hours".into(), Value::Int(24)),
            ("refile_same_percent".into(), Value::Int(75)),
            (YIELDS.into(), s("red-gate,human-only")),
        ]
    }

    fn ctx() -> InvocationContext {
        InvocationContext {
            event_timestamp: None,
            rule_name: RULE.into(),
            triggering_event_id: format!("clock-tick:{NOW}"),
            triggering_topic: "clock.tick".into(),
            event_payload: json!({"_at": NOW}),
        }
    }

    async fn fired(
        answers: Vec<(&'static str, Json)>,
    ) -> (Result<(), HandlerError>, Vec<(String, Json)>) {
        let stub = listing_stub::serve(answers).await;
        let got = JobsUrgentPinWatch::new(
            stub.base.clone(),
            Arc::new(boss_core::platform_owner::Fixed("emp-owner".into())),
        )
        .invoke(&args(), &ctx())
        .await;
        (got, stub.sent())
    }

    fn judged(packet: Json, runs: &[Json], since: &str) -> Vec<Pin> {
        let c = config(&args()).unwrap();
        let agents = BTreeSet::from(["agent-codex".to_string()]);
        pins(
            &[packet],
            runs,
            &[age("build-1", since)],
            &agents,
            &c,
            at(NOW),
        )
        .unwrap()
    }

    /// Readers first (design 67f17da0 D3; review c60157e0 F1, 2026-12-09):
    /// a packet served with its priority as the NUMBER is watched exactly
    /// as when served the stored word, and judged a pin the same. Read as
    /// a string, `800` matched no declared priority, so an urgent pin
    /// went unwatched and the alarm could read the pin as recovered.
    #[test]
    fn a_served_priority_number_is_watched_as_its_word() {
        let c = config(&args()).unwrap();
        let served = |p: Json| {
            let mut row = pinned_item();
            row["priority"] = p;
            row
        };
        assert!(watched(&served(json!("urgent")), &c));
        assert!(watched(&served(json!(800)), &c));
        assert!(watched(&served(json!(900)), &c));
        assert!(!watched(&served(json!(200)), &c));
        assert!(!watched(&served(json!(650)), &c));
        assert!(!watched(&served(json!("800")), &c));
        assert!(!watched(&served(Json::Null), &c));
        assert_eq!(
            judged(served(json!(800)), &[], "2026-11-29T09:00:00Z"),
            judged(pinned_item(), &[], "2026-11-29T09:00:00Z")
        );
        assert!(!judged(pinned_item(), &[], "2026-11-29T09:00:00Z").is_empty());
    }

    /// The declaration names a BAND (backlog 9ca42fe5, design 67f17da0
    /// D3; review 6108c1ac A4, 2026-12-17): `urgent,emergency` is the
    /// Critical band they both migrate to, so a packet typed anywhere in
    /// it — 750, 850 — is watched and judged a pin like 800. Matched as
    /// words, a Critical packet stored at 750 could stand unstarted on an
    /// agent with no alarm. The band's own name declares the same scope.
    #[test]
    fn a_priority_anywhere_in_the_critical_band_is_watched() {
        let served = |p: Json| {
            let mut row = pinned_item();
            row["priority"] = p;
            row
        };
        for declared in ["urgent,emergency", "critical"] {
            let mut a = args();
            a.retain(|(k, _)| k != "priorities");
            a.push(("priorities".into(), Value::String(declared.into())));
            let c = config(&a).expect("the declaration reads");
            for p in [json!(700), json!(750), json!(850), json!(1000)] {
                assert!(watched(&served(p.clone()), &c), "{declared}: {p}");
            }
            for p in [json!(699), json!(500), json!(200), json!("standard")] {
                assert!(!watched(&served(p.clone()), &c), "{declared}: {p}");
            }
        }
        assert_eq!(
            judged(served(json!(750)), &[], "2026-11-29T09:00:00Z"),
            judged(served(json!(800)), &[], "2026-11-29T09:00:00Z")
        );
    }

    /// THE SHIPPED ROW is the one both readers take, and it opens the two
    /// exits design 43dae74a decided.
    #[test]
    fn the_shipped_row_declares_the_exits_and_the_bound() {
        let path = boss_testing::repo_root().join(format!("infra/dispatcher/rules/{RULE}.toml"));
        let src = std::fs::read_to_string(path).expect("the rule file ships");
        let rules = boss_dispatcher::rules::registry::parse_raw(&src)
            .expect("the rule parses")
            .rules;
        let [rule] = rules.as_slice() else {
            panic!("one rule: {rules:?}")
        };
        assert_eq!(rule.name, RULE);
        let [step] = rule.do_steps.as_slice() else {
            panic!("one step")
        };
        assert_eq!(step.handler, HANDLER);
        let args: Vec<(String, Value)> = step
            .args
            .iter()
            .map(|(k, v)| {
                let boss_dispatcher::rules::expr::Expr::Literal(v) =
                    boss_dispatcher::rules::expr::parse(v).expect("parses")
                else {
                    panic!("{k} is a literal")
                };
                (k.clone(), v)
            })
            .collect();
        let c = config(&args).expect("the handler reads the row it ships with");
        assert_eq!(c.bound, TimeDelta::hours(6));
        assert_eq!(c.refile, Some(TimeDelta::hours(24)));
        assert_eq!(c.same_percent, Some(75));
        assert_eq!(c.priorities, BTreeSet::from(["critical".to_string()]));
        // The shipped selection watches the measured pin when it is
        // served as the NUMBER its word migrates to (review c60157e0 F1).
        for served in [json!("urgent"), json!(800), json!(900)] {
            let mut row = pinned_item();
            row["priority"] = served.clone();
            assert!(watched(&row, &c), "{served}");
        }
        assert_eq!(
            exits(arg_string(&args, YIELDS).unwrap()).unwrap(),
            BTreeSet::from(Exit::ALL)
        );
    }

    #[test]
    fn a_word_that_is_not_an_exit_refuses_the_list() {
        assert_eq!(exits(""), Ok(BTreeSet::new()), "no exit is a choice");
        assert_eq!(exits(" red-gate ,"), Ok(BTreeSet::from([Exit::RedGate])));
        let why = exits("red-gate,redgate").expect_err("a misspelling");
        assert!(
            why.contains("`redgate`") && why.contains("human-only"),
            "{why}"
        );
        for (key, value) in [
            (YIELDS, Value::String("parked".into())),
            ("pinned_hours", Value::Int(0)),
            ("priorities", Value::String("urgnet".into())),
            ("kinds", Value::String(" ".into())),
            ("station", Value::String("".into())),
        ] {
            let mut bad = args();
            bad.retain(|(k, _)| k != key);
            assert!(config(&bad).is_err(), "{key} is required");
            bad.push((key.into(), value));
            assert!(config(&bad).is_err(), "{key} is judged");
        }
    }

    /// The bound counts from the later of the ready flip and the holder's
    /// own nomination, and an open run is not a pin.
    #[test]
    fn a_pin_stands_from_its_nomination_and_never_under_a_run() {
        let got = judged(pinned_item(), &[], "2026-11-29T09:00:00Z");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].since, at("2026-11-29T16:09:00Z"));
        assert!(
            got[0].why.contains("gate-run f7ddb3e3 is red"),
            "{:?}",
            got[0]
        );

        let mut renamed = pinned_item();
        renamed["steps"][0]["metadata"]["nomination_requested"]["at"] =
            json!("2026-11-30T00:00:00Z");
        assert!(judged(renamed, &[], "2026-11-29T09:00:00Z").is_empty());

        // Claimed between the packet's read and the lens's.
        let mut taken = age("build-1", "2026-11-29T09:00:00Z");
        taken["status"] = json!("active");
        let agents = BTreeSet::from(["agent-codex".to_string()]);
        let c = config(&args()).unwrap();
        assert_eq!(
            pins(&[pinned_item()], &[], &[taken], &agents, &c, at(NOW)),
            Ok(vec![])
        );

        let run = json!({"metadata": {"packet": ITEM, "step": "build"}});
        assert!(judged(pinned_item(), &[run], "2026-11-29T09:00:00Z").is_empty());

        for (key, value) in [
            ("priority", json!("standard")),
            ("partition", json!("simulated")),
            ("status", json!("closed")),
            ("metadata", json!({STATION_KEY: "algedonic"})),
        ] {
            let mut other = pinned_item();
            other[key] = value;
            assert!(
                judged(other, &[], "2026-11-29T09:00:00Z").is_empty(),
                "{key}"
            );
        }
        let mut persons = pinned_item();
        persons["steps"][0]["assignee_id"] = json!("emp-david");
        assert!(judged(persons, &[], "2026-11-29T09:00:00Z").is_empty());
    }

    /// AN UNOWNED URGENT STEP IS A PIN TOO (backlog 8756ed61; design
    /// 374a5dac decision 1). Measured 2026-12-12 ~20:30Z: 25 of 31 open
    /// urgent items stood ready with no assignee, the oldest from 11-22,
    /// and this watch counted none of them, because the 6 h release rule
    /// (an-urgent-item-is-released-when-unrun-and-rescoped-when-long)
    /// hands an unrun claim back to nobody. A ready agent step nobody
    /// holds counts from its ready flip and is named unowned; a ready step
    /// that is no agent's work (no `agent_profile`, a person's decision)
    /// is not.
    #[test]
    fn an_unowned_agent_step_past_the_bound_is_a_pin_named_unowned() {
        let mut unowned = pinned_item();
        unowned["steps"][0]["assignee_id"] = Json::Null;
        unowned["steps"][0]["metadata"] = json!({"agent_profile": "builder"});
        let got = judged(unowned.clone(), &[], "2026-11-29T09:00:00Z");
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].assignee, "");
        assert_eq!(got[0].since, at("2026-11-29T09:00:00Z"));
        assert!(got[0].why.contains("no reason"), "{:?}", got[0]);
        assert!(
            judged(unowned.clone(), &[], "2026-11-29T22:00:00Z").is_empty(),
            "inside the bound"
        );
        let run = json!({"metadata": {"packet": ITEM, "step": "build"}});
        assert!(judged(unowned.clone(), &[run], "2026-11-29T09:00:00Z").is_empty());
        let mut empty = unowned.clone();
        empty["steps"][0]["assignee_id"] = json!("");
        assert_eq!(judged(empty, &[], "2026-11-29T09:00:00Z").len(), 1);
        let mut persons = unowned;
        persons["steps"][0]["metadata"] = json!({"audience": {"role": "founder"}});
        assert!(
            judged(persons, &[], "2026-11-29T09:00:00Z").is_empty(),
            "no agent's work"
        );
    }

    #[tokio::test]
    async fn an_unowned_pin_files_the_alarm_naming_it_unowned() {
        let mut unowned = pinned_item();
        unowned["steps"][0]["assignee_id"] = Json::Null;
        unowned["steps"][0]["metadata"] = json!({"agent_profile": "builder"});
        let (got, sent) = fired(vec![
            (ALARMS, listing(vec![])),
            ("/api/agents", agents()),
            (OPEN, open_listing(vec![unowned.clone()])),
            ("/api/jobs/8132a435-0000-4000-8000-000000000001", unowned),
            (RUNS, listing(vec![])),
            (
                QUEUE_AGE,
                listing(vec![age("build-1", "2026-11-29T09:00:00Z")]),
            ),
        ])
        .await;
        got.unwrap();
        assert_eq!(sent.len(), 1, "{sent:?}");
        let filed = &sent[0].1;
        assert_eq!(filed["metadata"]["pinned"], 1);
        let detail = filed["metadata"]["detail"].as_str().unwrap();
        assert!(
            detail.contains("8132a435") && detail.contains("unowned"),
            "{detail}"
        );
    }

    /// A step a station pull claimed and a door refused carries that
    /// refusal on its release record, and the pin names it (review
    /// b2d2cc3a F2, 2026-12-12). Measured: e4fdfd80's `build` stood ready
    /// and unowned with `released.pull_refused` saying its fix was already
    /// on main as car 9e639ebf, open for its proof; the alarm told the
    /// reader to start work dispatch refuses.
    #[test]
    fn a_pull_refusal_on_record_is_the_pins_reason() {
        let mut refused = pinned_item();
        refused["steps"][0]["assignee_id"] = Json::Null;
        refused["steps"][0]["metadata"] = json!({
            "agent_profile": "builder",
            "released": {
                "at": "2026-11-29T10:00:00Z", "from": "agent-claude-b", "pull_refused": true,
                "why": "boss dispatch claimed `build` and refused before its run was created, so no run was filed: this packet's fix is ALREADY ON MAIN: car 9e639ebf merged at e522b3c5c1f9.\n  Dispatching it spends an agent run re-deriving landed work.",
            },
        });
        let got = judged(refused.clone(), &[], "2026-11-29T09:00:00Z");
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0].why.starts_with("a pull refused it: ")
                && got[0].why.contains("ALREADY ON MAIN: car 9e639ebf")
                && !got[0].why.contains("re-deriving"),
            "the refusal's first line: {:?}",
            got[0].why
        );
        // A release that was not a pull's refused hand-back names nothing new.
        refused["steps"][0]["metadata"]["released"]["pull_refused"] = json!(false);
        assert!(
            judged(refused, &[], "2026-11-29T09:00:00Z")[0]
                .why
                .contains("no reason")
        );
    }

    /// Every recorded reason is a pin WITH its reason, never a silence.
    #[test]
    fn a_wait_and_a_persons_move_are_pins_that_say_so() {
        let mut waits = pinned_item();
        waits["metadata"] = json!({"waiting_on": "edb8f5e6-0000-4000-8000-000000000009"});
        assert_eq!(
            judged(waits, &[], "2026-11-29T09:00:00Z")[0].why,
            "waits on edb8f5e6 (metadata.waiting_on)"
        );
        let mut human = pinned_item();
        human["steps"][0]["metadata"] = json!({"human_only": true});
        assert_eq!(
            judged(human, &[], "2026-11-29T09:00:00Z")[0].why,
            "its step is human_only"
        );
        let mut person = pinned_item();
        person["steps"][0]["metadata"] = json!({"waiting_on": {
            "on": "person", "id": "emp-david", "since": "2026-11-29T00:00:00Z", "why": "his passkey"}});
        assert_eq!(
            judged(person, &[], "2026-11-29T09:00:00Z")[0].why,
            "its step waits on emp-david"
        );
        let mut bare = pinned_item();
        bare["steps"][0]["metadata"] = json!({});
        assert!(
            judged(bare, &[], "2026-11-29T09:00:00Z")[0]
                .why
                .contains("no reason")
        );
    }

    #[tokio::test]
    async fn the_measured_pin_files_one_alarm_and_the_same_reading_writes_nothing_more() {
        let board = || {
            vec![
                ("/api/agents", agents()),
                (OPEN, open_listing(vec![pinned_item()])),
                (ALARMS, listing(vec![])),
                (
                    "/api/jobs/8132a435-0000-4000-8000-000000000001",
                    pinned_item(),
                ),
                (RUNS, listing(vec![])),
                (
                    QUEUE_AGE,
                    listing(vec![age("build-1", "2026-11-29T09:00:00Z")]),
                ),
            ]
        };
        // The alarm read is the more specific route, so it is listed first.
        let with_alarms = |alarms: Json| {
            let mut answers = vec![(ALARMS, alarms)];
            answers.extend(board().into_iter().filter(|(p, _)| *p != ALARMS));
            answers
        };
        let (got, sent) = fired(with_alarms(listing(vec![]))).await;
        got.unwrap();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].0, "POST /api/jobs");
        let filed = &sent[0].1;
        assert_eq!(filed["priority"], "critical");
        assert_eq!(filed["metadata"][STATION_KEY], "algedonic");
        assert_eq!(filed["metadata"]["pinned"], 1);
        assert_eq!(filed["metadata"]["input_channel"], "telemetry/monitoring");
        let detail = filed["metadata"]["detail"].as_str().unwrap();
        assert!(
            detail.contains("8132a435") && detail.contains("agent-codex") && detail.contains("red"),
            "the alarm carries its cause: {detail}"
        );

        let mut open = filed.clone();
        open["id"] = json!("alarm-1");
        let (got, sent) = fired(with_alarms(listing(vec![open]))).await;
        got.unwrap();
        assert!(sent.is_empty(), "the same pins: {sent:?}");
    }

    /// The condition cleared: the alarm is held RECOVERED. An open board
    /// that read empty is not that reading.
    #[tokio::test]
    async fn no_pin_past_the_bound_recovers_the_alarm_and_an_empty_board_does_not() {
        let alarm = || {
            json!({"id": "alarm-1", "status": "open", "priority": "urgent",
                "metadata": {STATION_KEY: "algedonic"},
                "steps": [{"id": "alarm-triage", "spec_slug": "triage", "status": "ready"}]})
        };
        let mut started = pinned_item();
        started["steps"][0]["status"] = json!("active");
        for (rows, wrote) in [(vec![started], true), (vec![], false)] {
            let (got, sent) = fired(vec![
                (ALARMS, listing(vec![alarm()])),
                ("/api/agents", agents()),
                (OPEN, open_listing(rows)),
                ("/api/jobs/alarm-1", alarm()),
            ])
            .await;
            got.unwrap();
            assert_eq!(!sent.is_empty(), wrote, "{sent:?}");
            if wrote {
                assert_eq!(sent[0].0, "PATCH /api/jobs/alarm-1/metadata");
                assert!(sent[0].1.get(RECOVERED_AT).is_some(), "{sent:?}");
            }
        }
    }

    /// A read that cannot be trusted files nothing: an undated step, a cut
    /// lens, and an agents registry that answered nobody.
    #[tokio::test]
    async fn an_untrusted_read_refuses_and_files_nothing() {
        let cut = json!({"data": [age("build-1", "2026-11-29T09:00:00Z")], "total": 2});
        for (agents, lens) in [
            (agents(), listing(vec![])),
            (agents(), cut),
            (listing(vec![]), listing(vec![])),
        ] {
            let (got, sent) = fired(vec![
                (ALARMS, listing(vec![])),
                ("/api/agents", agents),
                (OPEN, open_listing(vec![pinned_item()])),
                (
                    "/api/jobs/8132a435-0000-4000-8000-000000000001",
                    pinned_item(),
                ),
                (RUNS, listing(vec![])),
                (QUEUE_AGE, lens),
            ])
            .await;
            assert!(got.is_err());
            assert!(sent.is_empty(), "{sent:?}");
        }
    }

    const ITEM_ROW: &str = "/api/jobs/8132a435-0000-4000-8000-000000000001";
    const CARS: &str = "/api/jobs?kind=ship-a-change&status=open";
    const CLOSED: &str =
        "/api/jobs?kind=backlog-item&status=closed&metadata_has=urgent_pin_station";

    /// The measured board around `item`, with `extra` answers read first.
    fn board(item: &Json, extra: Vec<(&'static str, Json)>) -> Vec<(&'static str, Json)> {
        let mut answers = extra;
        answers.extend([
            (ALARMS, listing(vec![])),
            ("/api/agents", agents()),
            (OPEN, open_listing(vec![item.clone()])),
            (ITEM_ROW, item.clone()),
            (RUNS, listing(vec![])),
            (
                QUEUE_AGE,
                listing(vec![age("build-1", "2026-11-29T09:00:00Z")]),
            ),
        ]);
        answers
    }

    /// The one alarm a firing files, or `None`.
    async fn alarm(item: &Json, extra: Vec<(&'static str, Json)>) -> Option<Json> {
        let (got, sent) = fired(board(item, extra)).await;
        got.unwrap();
        assert!(sent.len() <= 1, "{sent:?}");
        sent.into_iter().next().map(|(path, body)| {
            assert_eq!(path, "POST /api/jobs");
            body
        })
    }

    fn line(filed: Option<Json>) -> String {
        filed.expect("the pin still alarms")["metadata"]["pins"][0]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn car(id: &str, branch: &str, key: &str, steps: Json) -> Json {
        json!({"id": id, "kind": "ship-a-change", "status": "open",
               "metadata": {"branch": branch, key: ITEM}, "steps": steps})
    }

    /// THE PIN LINE NAMES THE OPEN CAR (backlog e83a95c6,
    /// scope_note_carried_work): a build whose claim was handed back while
    /// its car stands in review said "the record names no reason; start it,
    /// or lower it", and dispatch refuses to start it. The pin still
    /// alarms, and a board of cars that could not be read is said.
    #[tokio::test]
    async fn a_pin_an_open_car_carries_names_that_car() {
        let mut bare = pinned_item();
        bare["steps"][0]["metadata"] = json!({});
        let review = json!([{"spec_slug": "gate", "status": "completed"},
                            {"spec_slug": "review", "status": "active"}]);
        let cars = |rows: Vec<Json>| vec![(CARS, listing(rows))];
        let whole = car(
            "81955a61-car",
            "feat/its-fix",
            "backlog_item",
            review.clone(),
        );

        let said = line(alarm(&bare, cars(vec![whole.clone()])).await);
        assert!(
            said.contains("81955a61") && said.contains("feat/its-fix") && said.contains("`review`"),
            "{said}"
        );
        assert!(!said.contains("no reason"), "{said}");

        // A wait the record names is kept, and the car beside it.
        let mut waits = bare.clone();
        waits["metadata"] = json!({"waiting_on": "edb8f5e6-0000-4000-8000-000000000009"});
        let said = line(alarm(&waits, cars(vec![whole])).await);
        assert!(
            said.contains("waits on edb8f5e6") && said.contains("81955a61"),
            "{said}"
        );

        // What is still to start keeps its instruction, and names the car.
        let part = car("e915c950-car", "feat/a-piece", "partial_item", review);
        let young = car(
            "a33f5af8-car",
            "feat/young",
            "backlog_item",
            json!([{"spec_slug": "gate", "status": "ready"}]),
        );
        for (c, id) in [(part, "e915c950"), (young, "a33f5af8")] {
            let said = line(alarm(&bare, cars(vec![c])).await);
            assert!(said.contains("no reason") && said.contains(id), "{said}");
        }
        let said = line(alarm(&bare, cars(vec![])).await);
        assert!(
            said.contains("no reason") && !said.contains("car"),
            "{said}"
        );
        let said = line(alarm(&bare, vec![]).await);
        assert!(
            said.contains("no reason") && said.contains("could not be read"),
            "{said}"
        );
    }

    fn closed(filed: &Json, at: &str) -> Json {
        let mut row = filed.clone();
        row["id"] = json!("465fac00-closed");
        row["status"] = json!("closed");
        row["metadata"]["closed_at"] = json!(at);
        row
    }

    /// A CLOSED PIN ALARM ANSWERS FOR THE PINS IT NAMED (backlog e83a95c6,
    /// scope_note_pin_alarm_refiles): 465fac00 closed at 06:04:38Z on
    /// 2026-12-14, inside the 06:00Z firing, and a82e6944 was filed at
    /// 06:05:11Z.
    #[tokio::test]
    async fn a_closed_pin_alarm_is_not_refiled_for_the_same_pins_inside_its_bound() {
        let item = pinned_item();
        let cars = (CARS, listing(vec![]));
        let filed = alarm(&item, vec![cars.clone()]).await.expect("files");
        let after = |row: Json| vec![cars.clone(), (CLOSED, listing(vec![row]))];
        for at in [
            "2026-11-30T02:50:00Z",
            "2026-11-30T03:04:38Z",
            "2026-11-29T03:01:00Z",
        ] {
            assert!(
                alarm(&item, after(closed(&filed, at))).await.is_none(),
                "closed {at}"
            );
        }
        assert!(
            alarm(&item, after(closed(&filed, "2026-11-29T03:00:00Z")))
                .await
                .is_some(),
            "the bound passed"
        );
        for (key, value) in [
            ("held_set", Json::Null),
            ("closed_at", Json::Null),
            ("recovered_at", json!("2026-11-30T02:00:00Z")),
            (STATION_KEY, json!("another")),
        ] {
            let mut row = closed(&filed, "2026-11-30T02:50:00Z");
            if key == alarm_item::HELD_SET {
                // An alarm from before either record names no set at all.
                row["metadata"][alarm_item::HELD_MEMBERS] = Json::Null;
            }
            row["metadata"][key] = value;
            assert!(alarm(&item, after(row)).await.is_some(), "{key}");
        }
        // An open row the server answered beside the closed ones is none.
        let mut open = closed(&filed, "2026-11-30T02:50:00Z");
        open["status"] = json!("open");
        assert!(alarm(&item, after(open)).await.is_some());
        assert!(
            alarm(&item, vec![cars, (CLOSED, json!({"total": 1}))])
                .await
                .is_some(),
            "the closed alarms were not read"
        );
    }

    /// A BOARD THAT MOVED BY ONE PIN IN FOUR IS THE BOARD SOMEBODY ANSWERED,
    /// AND BY TWO IS NOT (backlog 62304379): c3ce7c16 was filed 17 minutes
    /// after 97506cca closed, over about 25 pins of which two had moved.
    #[tokio::test]
    async fn a_closed_pin_alarm_answers_for_mostly_the_same_pins() {
        let filed = |steps: [&'static str; 4], extra: Vec<(&'static str, Json)>| async move {
            let mut item = pinned_item();
            let one = item["steps"][0].clone();
            item["steps"] = steps
                .iter()
                .map(|id| {
                    let mut step = one.clone();
                    step["id"] = json!(id);
                    step
                })
                .collect();
            let ages = steps.map(|id| age(id, "2026-11-29T09:00:00Z")).to_vec();
            let mut answers = vec![(CARS, listing(vec![])), (QUEUE_AGE, listing(ages))];
            answers.extend(extra);
            alarm(&item, answers).await
        };
        let first = filed(["build-1", "build-2", "build-3", "build-4"], vec![])
            .await
            .expect("files");
        assert_eq!(first["metadata"]["pinned"], 4);
        let recorded = first["metadata"][alarm_item::HELD_MEMBERS].as_array();
        assert_eq!(recorded.map(Vec::len), Some(4));
        let answer = |row: Json| vec![(CLOSED, listing(vec![row]))];
        let row = closed(&first, "2026-11-30T02:50:00Z");
        let one_moved = ["build-1", "build-2", "build-3", "build-5"];
        assert!(filed(one_moved, answer(row.clone())).await.is_none());
        let two_moved = ["build-1", "build-2", "build-5", "build-6"];
        assert!(filed(two_moved, answer(row.clone())).await.is_some());
        // The day still ends it, and an alarm from before the members were
        // recorded answers only for the very same set.
        let old = closed(&first, "2026-11-29T03:00:00Z");
        assert!(filed(one_moved, answer(old)).await.is_some());
        let mut bare = row;
        bare["metadata"][alarm_item::HELD_MEMBERS] = Json::Null;
        assert!(filed(one_moved, answer(bare)).await.is_some());
    }

    /// The set is the pins somebody could start. A block that closes and a
    /// car that goes away each put a pin back in it, and that alarms again
    /// at once; so does a pin that stood down and came back.
    #[tokio::test]
    async fn a_pin_freed_after_the_close_alarms_again_inside_the_bound() {
        const ON: &str = "edb8f5e6-0000-4000-8000-000000000009";
        const BLOCKER: &str = "/api/jobs/edb8f5e6-0000-4000-8000-000000000009";
        let blocker = |status: &str| {
            (
                BLOCKER,
                json!({"id": ON, "kind": "backlog-item", "status": status}),
            )
        };
        let none = || (CARS, listing(vec![]));
        let when = "2026-11-30T02:50:00Z";
        let answer = |filed: &Json| (CLOSED, listing(vec![closed(filed, when)]));

        let mut job = pinned_item();
        job["metadata"] = json!({"waiting_on": ON});
        let mut step = pinned_item();
        step["steps"][0]["metadata"]["waiting_on"] = json!({
            "on": "packet", "id": ON, "since": "2026-11-29T00:00:00Z", "why": "its car must land"});
        for waits in [job, step] {
            let filed = alarm(&waits, vec![none(), blocker("open")])
                .await
                .expect("files");
            let again = |b: Option<(&'static str, Json)>| {
                let mut extra = vec![none(), answer(&filed)];
                extra.extend(b);
                alarm(&waits, extra)
            };
            assert!(again(Some(blocker("open"))).await.is_none(), "still waits");
            assert!(
                again(Some(blocker("closed"))).await.is_some(),
                "its block closed"
            );
            assert!(again(None).await.is_some(), "its block was not read");
        }

        let item = pinned_item();
        let whole = car(
            "81955a61-car",
            "feat/its-fix",
            "backlog_item",
            json!([{"spec_slug": "gate", "status": "completed"}]),
        );
        let carried = || (CARS, listing(vec![whole.clone()]));
        let filed = alarm(&item, vec![carried()]).await.expect("files");
        assert!(
            alarm(&item, vec![carried(), answer(&filed)])
                .await
                .is_none()
        );
        assert!(
            alarm(&item, vec![none(), answer(&filed)]).await.is_some(),
            "the car went away"
        );
        assert!(
            alarm(&item, vec![answer(&filed)]).await.is_some(),
            "the cars were not read"
        );

        let filed = alarm(&item, vec![none()]).await.expect("files");
        let mut again = item;
        again["steps"][0]["metadata"]["nomination_requested"]["at"] = json!("2026-11-29T18:00:00Z");
        assert!(
            alarm(&again, vec![none(), answer(&filed)]).await.is_some(),
            "nominated anew"
        );
    }
}
