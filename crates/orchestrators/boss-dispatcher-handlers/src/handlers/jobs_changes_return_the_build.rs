//! `jobs.changes_return_the_build` — a reviewer's CHANGES verdict on a
//! car returns its item's `build` step to the car's BUILDER SEAT at once,
//! as its repair (backlog c2b21676, part 2 of eb86a174 "the factory
//! routes stranded work itself"; the seat since be65f8ef).
//!
//! WHY. A CHANGES verdict woke only `jobs.release_on_review`, whose door
//! refuses it and records the refusal on the car's review step. The
//! item's build stayed ACTIVE on the actor that had dispatched it, naming
//! a builder run that had already landed on its green, so the repair the
//! door admits (`boss dispatch <item>` reads a current CHANGES as the
//! car's REPAIR and briefs its findings verbatim) waited for a conductor
//! to read the car. Measured 2026-11-15 20:04Z: review run cc5a878a
//! asked for changes on car 1d5379b5, and item 76f89301's build stood
//! active on agent-claude, its run e5191d86 closed.
//!
//! THE BUILDER'S SEAT, AT ONCE (be65f8ef, design 077a05c6 §4 #1, decided
//! by David 2026-12-12). Until this the step went back to `ready` and
//! nobody's, for whichever builder pulled it next: a separate repair
//! dispatch. Measured over the 61 CHANGES cars landed in the week to
//! 2026-12-12: CHANGES → repair run starts, median 50 min, p90 8.8 h,
//! 287 h in all; car 6b373b45 waited 6.8 h; and on 2026-12-12 20:12Z 47
//! returned builds stood ready and nobody's, four of them returned in the
//! last day and unpulled 7 to 24 h (triage 536f17c7). Now the step is
//! NOMINATED to the car's builder seat in the same firing: the car's
//! latest editor (`boss_jobs::eligibility::latest_editor_of` — the agent
//! of the run the car's `agent_run` names, else `built_by`), in the
//! agents registry's own spelling ([`builder_seat`]). A pull seat takes a
//! step nominated to it where it stands (`boss dispatch --next`), and the
//! station queue ranks a returned repair ahead of fresh work. The write
//! is the conditional nomination door (`nominate-if-unassigned`, as
//! `jobs.nominate_station_seat` and `jobs.nominate_car_reviewer` write
//! it): a step someone took or named first is theirs, never overwritten.
//! A builder no registry row names is no seat: the build stays at its
//! station, nobody's, and the note says why (`unnominated`). So is a
//! registry that names no seat at all — a read it refuses, or an empty
//! one, which [`read_agents`] refuses for good ([`read_roster`], review
//! 1245c9c4 F1): the roster only names the seat, so the release, the note
//! and the sweep's alarm never wait on it, and the hourly sweep nominates
//! the noted build once the registry reads again.
//!
//! WHY THIS IS NOT THE MATCHMAKER BACK (`the_dispatcher_nominates_nobody`,
//! e1eaf72b). It nominates one step, the build a CHANGES verdict returns,
//! to the one seat that built the car it repairs — no capability pick,
//! no hash — records why, and writes no `automatic_assignment` key; the
//! step's role still decides who may claim it.
//!
//! THE REPAIR DOOR'S FACTS, read before anything is written
//! ([`owed_item`]): the car is open and its review has not been released,
//! the verdict is from that step's reviewer of record (the run it names,
//! else the run its claim was freed from) and not the car's builder run, it read the
//! head a review binding stands at when one exists, and the car answers an item as
//! `backlog_item` or `partial_item`, the links the repair door follows.
//! Head selection and the released-review guard are shared with
//! that door. An unbound candidate records `requires_forge_head_check`:
//! this handler has observed no forge head and grants no repair authority.
//! At claim the door judges it at the head the car's green vouches for,
//! else at the forge read twice, and refuses a stale candidate.
//!
//! THE WRITES ([`plan`]). An ACTIVE build whose run edge names no open
//! run is RELEASED (`jobs_reclaim_abandoned_step::release_put`), judged
//! against the edge as read so a repair dispatched in between is left
//! as it stands; then NOMINATED to the builder seat; then the
//! [`NOTE_KEY`] note lands through the step merge door. A READY build is
//! nominated and noted. The release goes FIRST and the note LAST, so a
//! note on the step says the release landed: an ACTIVE step already
//! carrying this review's note was taken AFTER the return, and is never
//! released again; a release whose note failed to land is finished by a
//! redelivery, which finds the step ready and writes the note. A noted
//! build still READY and nobody's — a nomination refused or lost, or a
//! return made before the seat — gets the nomination alone
//! ([`Plan::Nominate`]); the hourly sweep (`jobs.changes_repair_watch`)
//! finds it there. A refused nomination never fails the return: it is
//! logged, the note lands naming no seat, and the sweep tries again.
//!
//! A SPENT RECORD (review 72d0c9c8 F1, 2026-12-13). The nomination door
//! refuses (409) on any build carrying a `nomination_requested` record,
//! holder or not, and neither the claim nor the release takes one off.
//! So this return's own round-1 nomination, once its seat had claimed
//! the build, kept that seat out of round 2, and a hand's earlier
//! nomination did the same on round 1: the build stood ready and
//! nobody's. Measured by that review: 155 of 553 cars with a CHANGES had
//! one at two or more heads, and 8 of 19 open cars in review had a build
//! already carrying a record. So a return takes a SPENT record off
//! through the merge door, judged on the record as read, keeping it
//! under [`SPENT_KEY`], before it nominates. On a release it is spent
//! whoever it names: a claim followed it and that run has closed; it
//! comes off BEFORE the release, judged on the run edge too, so a lost
//! write leaves a step still ACTIVE for the redelivery to release. On a
//! waiting build it is spent only when it no longer stands ([`standing`]):
//! the one reading in `step_release::standing_nomination`, shared with the
//! jobs API (backlog 6b33e3d6). A later hand release (`released`) spends
//! it, and so does a later record of a claim that ended — the reclaim
//! handler's release records, the urgent watch's `released_unrun`, and
//! the rest of `step_release::CLAIM_ENDED_RECORDS`. That second half is
//! review a470cb30 F3
//! (2026-12-14): main's fifteen-minute sweep (3fba6b32, item 70192032)
//! now sets a closed run's build under a backlog_item car back to ready
//! before most verdicts arrive, so the common case reaches this waiting
//! path, and a used record read as standing kept the builder out on every
//! round. Such a record counts only when it names the claim it released
//! (`step_release::claim_ended_at`, backlog 36ff8331): a dock
//! red on a build already waiting writes the same key and released
//! nothing. One that stands is a hand's fresh
//! intent, dated after every release, never erased, and the note names
//! it. A waiting build its seat already holds — the nomination
//! landed and the writer died before the note — is noted as nominated
//! (F3), and one someone else holds names that holder.
//!
//! WHAT IT LEAVES, logged and unwritten: a car not owed the repair
//! (each fact names itself), an item or build not open, and a build
//! whose run edge names an OPEN run — a repair already running, or the
//! builder's own run not yet reported (the reviewer run's later writes,
//! its report and its landing, fire the rule again).

use super::common::{
    Judged, dispatcher_actor_header, dispatcher_reader_header, empty_roster_refusal, get_json,
    rows_or_refuse, sim_origin_value, write_json, write_json_expecting,
};
use super::jobs_reclaim_abandoned_step::release_put;
use super::jobs_release_on_review::refuses_for_good;
use super::jobs_return_stranded_review::{canonical, run_builder};
use async_trait::async_trait;
use boss_dispatcher::rules::expr::Value as ArgValue;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext};
use boss_jobs::car_release;
use boss_jobs::eligibility::{RunFact, latest_editor_of};
use serde_json::{Map, Value as Json, json};
use std::sync::Arc;

/// The handler's registered name.
pub const HANDLER: &str = "jobs.changes_return_the_build";

/// Where the return's evidence lands on the item's build step — not the
/// reclaim's `reclaimed`, the hand verb's `released`, the urgent watch's
/// `released_unrun` or the stranded-review return's
/// `returned_to_station`, so a reader can tell which door moved it.
/// One definition, in boss-jobs, because the station queue reads it to
/// rank a returned repair ahead of fresh work (backlog 205ce78a).
pub const NOTE_KEY: &str = boss_jobs::station_queue::RETURNED_FOR_CHANGES;

/// The item's step a car is built on (`backlog-item.toml`'s `build`).
const ITEM_BUILD_SLUG: &str = "build";

/// The run edge `boss dispatch` writes on the step it dispatches.
pub(crate) const EDGE_KEY: &str = "agent_run";

/// The most of a nomination's refusal the return note and repair watch keep.
const UNNOMINATED_CHARS: usize = 300;

fn bounded_nomination_reason(reason: &str) -> String {
    let mut chars = reason.chars();
    let mut bounded: String = chars.by_ref().take(UNNOMINATED_CHARS).collect();
    if chars.next().is_some() {
        bounded.pop();
        bounded.push('…');
    }
    bounded
}

/// The record `boss step nominate` and the nomination door leave beside
/// the holder they write, in the jobs API's own spelling.
const NOMINATION_KEY: &str = boss_jobs::human_only::NOMINATION_KEY;

/// Where a SPENT nomination record goes when a return takes it off
/// (module doc, A SPENT RECORD): one slot beside the step, replaced by
/// the next, so a hand's `why` is kept and nothing grows. The record it
/// holds is the door's, bounded at 4096 bytes.
pub(crate) const SPENT_KEY: &str = "spent_nomination";

pub(crate) fn text<'a>(v: &'a Json, pointer: &str) -> &'a str {
    v.pointer(pointer)
        .and_then(Json::as_str)
        .map(str::trim)
        .unwrap_or_default()
}

pub(crate) fn short(id: &str) -> &str {
    &id[..8.min(id.len())]
}

pub(crate) use boss_jobs::changes_alarm_retirement::{Changes, changes_of};

/// PURE: the item whose build is owed the repair of `car` on `changes`,
/// by the facts the repair door stands on (module doc); `Err` names the
/// fact that failed.
pub(crate) fn owed_item(car: &Json, changes: &Changes) -> Result<String, String> {
    let id = short(text(car, "/id"));
    let status = text(car, "/status");
    if status != "open" {
        return Err(format!("car {id} is {status:?}, not open"));
    }
    // The door's first fact (`changes_review` in the CLI's dispatch asks
    // it): the review step is still open, so the car stands at the dock.
    // A CHANGES landing after boarding was routed here and then refused
    // at the door (review d109ceeb N1).
    car_release::holdable(car)?;
    if boss_jobs::car::released_review(car).is_some() {
        return Err(format!(
            "car {id}'s review was released, so no review repair is owed"
        ));
    }
    // THE REVIEWER OF RECORD, NOT ONLY THE STEP'S CURRENT RUN (backlog
    // ab1b663a). A CHANGES stands on the run the review step names now or,
    // once that claim is freed, on `released.from_run`
    // (`car_release::verdict_stands`, backlog 091ed832), and the repair
    // door reads the same run (`review_of_this_car` in the CLI). Asked of
    // the current run alone, car 360f2842 stood twelve hours at review
    // 8f590dfb's CHANGES after its claim was freed, alarmed "not returned
    // … dispatched to (none)", and waited for nobody. A step freed from
    // another run, or from none, still returns nothing.
    let run = changes.run.as_str();
    let of_record = car_release::reviewer_of_record(car);
    if !of_record.is_some_and(|r| r.eq_ignore_ascii_case(run)) {
        return Err(format!(
            "run {} is not the reviewer of record of car {id}'s review step ({})",
            short(run),
            of_record.map_or("none", short)
        ));
    }
    if car_release::builder_run(car) == Some(run) {
        return Err(format!("run {} built car {id}", short(run)));
    }
    if let boss_jobs::car::RepairHead::Held(held_at) = boss_jobs::car::repair_head(car)
        && held_at != changes.head
    {
        return Err(format!(
            "the verdict read {}, and car {id}'s hold stands at {} — the repair is in and owes a \
             review",
            short(&changes.head),
            short(held_at)
        ));
    }
    // The closing edge, else the piece's (backlog 390f9e55): a car built
    // for part of an item is owed its repair as much as the last car is.
    let item = [boss_jobs::car::BACKLOG_ITEM, boss_jobs::car::PARTIAL_ITEM]
        .into_iter()
        .map(|key| text(car, &format!("/metadata/{key}")))
        .find(|item| !item.is_empty())
        .unwrap_or_default();
    if item.is_empty() {
        return Err(format!(
            "car {id} names no `{}` or `{}`, the links the repair door follows",
            boss_jobs::car::BACKLOG_ITEM,
            boss_jobs::car::PARTIAL_ITEM
        ));
    }
    Ok(item.to_string())
}

/// PURE: the car's builder SEAT — its latest editor as the claim door
/// reads it (`latest_editor_of`: `run_agent`, the agent of the run the
/// car's `agent_run` names, else `built_by`), as the agents registry
/// spells it. `Err` says why no seat can be named: no editor recorded,
/// or one no registry row ties to (a seat is a row; nominating a bare
/// login would name an actor no pull answers for).
pub(crate) fn builder_seat(
    car: &Json,
    run_agent: Option<&str>,
    agents: &[Json],
) -> Result<String, String> {
    let md = car.get("metadata").unwrap_or(&Json::Null);
    let Some(editor) = latest_editor_of(md, RunFact::Read(run_agent)) else {
        return Err(format!(
            "car {} records no builder: its run names no agent and it carries no `built_by`",
            short(text(car, "/id"))
        ));
    };
    let seat = canonical(agents, editor.actor);
    if !agents.iter().any(|a| text(a, "/id") == seat) {
        return Err(format!(
            "its builder {} ({}) is no agents-registry row, so no seat can hold the repair",
            editor.actor,
            editor.source.as_str()
        ));
    }
    Ok(seat)
}

/// The agents registry, for [`builder_seat`]. An empty read is refused,
/// never "no seats": read so, every repair would stay at its station.
pub(crate) async fn read_agents(
    client: &boss_core::machine_token::Client,
    base: &str,
    rule: &str,
) -> Result<Vec<Json>, HandlerError> {
    let body = get_json(client, &format!("{base}/api/agents"), rule).await?;
    let agents: Vec<Json> =
        rows_or_refuse(&body, "GET /api/agents").map_err(HandlerError::Downstream)?;
    if agents.is_empty() {
        return Err(empty_roster_refusal(
            HANDLER,
            "agents",
            "every instance runs at least one registered agent, and an empty read is a dark or \
             narrowed registry — read so, no CHANGES would go back to the seat that built its car",
        ));
    }
    Ok(agents)
}

/// The registry as a seat resolution's input (review 1245c9c4 F1,
/// 2026-12-13). [`read_agents`] refuses a read that cannot name a seat,
/// and rightly — but a refusal here is the reason no seat was resolved,
/// never a stop before the return: read first and propagated, an empty
/// registry dead-lettered the verdict's firing and stopped the hourly
/// sweep before both its return and its UNREPAIRED CHANGES alarm, while
/// the return before be65f8ef reached its release without the roster.
/// `Err` carries the refusal, named, for the note's `unnominated`.
pub(crate) async fn read_roster(
    client: &boss_core::machine_token::Client,
    base: &str,
    rule: &str,
) -> Result<Vec<Json>, String> {
    read_agents(client, base, rule).await.map_err(|e| {
        format!("the agents registry named no seat, so no builder seat was resolved: {e}")
    })
}

/// Whom a return nominates, read off `roster` ([`read_roster`]): the
/// car's builder seat and its record, or why nobody is.
pub(crate) async fn nominee_of(
    client: &boss_core::machine_token::Client,
    base: &str,
    car: &Json,
    roster: &Result<Vec<Json>, String>,
    changes: &Changes,
    rule: &str,
    at: Option<&str>,
) -> Nominee {
    let agents = roster.as_ref().map_err(Clone::clone)?;
    let seat = seat_of(client, base, car, agents).await?;
    let record = nomination_record(&seat, changes, rule, at);
    Ok((seat, record))
}

/// The car's builder seat, reading the builder run the car names. A run
/// that cannot be read is no fact about its agent, and the run edge is
/// the stronger reading (design efb0e44d D6), so it names no seat rather
/// than fall back to `built_by`; a run the record does not hold (404)
/// leaves `built_by`, as `latest_editor_of` reads it.
pub(crate) async fn seat_of(
    client: &boss_core::machine_token::Client,
    base: &str,
    car: &Json,
    agents: &[Json],
) -> Result<String, String> {
    let run = match car_release::builder_run(car) {
        Some(id) => read_job(client, base, id)
            .await
            .map_err(|e| format!("its builder run {} could not be read: {e}", short(id)))?,
        None => None,
    };
    let agent = run.as_ref().and_then(|r| {
        Some(text(r, "/metadata/agent"))
            .filter(|a| !a.is_empty())
            .or_else(|| run_builder(r))
    });
    builder_seat(car, agent, agents)
}

/// PURE: the `nomination_requested` record, in `boss step nominate`'s
/// shape — who, why, by which rule, and when (the firing's instant,
/// absent rather than invented). Every field is short and fixed in size,
/// well inside the door's 4096-byte bound.
pub(crate) fn nomination_record(
    seat: &str,
    changes: &Changes,
    rule: &str,
    at: Option<&str>,
) -> Json {
    let mut record = json!({
        "assignee_id": seat,
        "why": format!(
            "review run {} asked for changes on car {} at {}: the repair goes back to the seat \
             that built it, at once (rule {rule}; backlog be65f8ef, design 077a05c6)",
            short(&changes.run),
            short(&changes.car),
            short(&changes.head),
        ),
        "by": format!("rule:{rule}"),
    });
    if let Some(at) = at {
        record["at"] = json!(at);
    }
    record
}

/// Whom a return nominates: the seat, and the record the door stores —
/// or why nobody is, for the note.
pub(crate) type Nominee = Result<(String, Json), String>;

/// `POST …/nominate-if-unassigned`: `Ok(true)` when the nomination
/// landed, `Ok(false)` when the door answered that someone holds the step
/// (`automatic_assignment_superseded`), `Err` for any other answer. A
/// caller logs the `Err` and carries on: a refused nomination never
/// undoes or blocks the return.
pub(crate) async fn nominate(
    client: &boss_core::machine_token::Client,
    base: &str,
    item_id: &str,
    step_id: &str,
    record: &Json,
    rule: &str,
) -> Result<bool, String> {
    let url = format!("{base}/api/jobs/{item_id}/steps/{step_id}/nominate-if-unassigned");
    let resp = client
        .post(&url)
        .header("x-boss-user", dispatcher_actor_header(rule))
        .header("x-sim-origin", sim_origin_value())
        .json(record)
        .send()
        .await
        .map_err(|e| format!("POST {url}: {e}"))?;
    let status = resp.status();
    if status.is_success() {
        return Ok(true);
    }
    let body = resp.text().await.unwrap_or_default();
    if status == reqwest::StatusCode::CONFLICT
        && serde_json::from_str::<Json>(&body)
            .is_ok_and(|b| b["code"] == boss_jobs::step_release::AUTOMATIC_ASSIGNMENT_SUPERSEDED)
    {
        return Ok(false);
    }
    Err(format!("POST {url} returned {status}: {body}"))
}

/// What the rule does with the item's build step.
#[derive(Debug, PartialEq)]
pub(crate) enum Plan<'a> {
    /// Not this rule's to move, with why.
    Leave(String),
    /// Already at its station: the note, and the nomination when the
    /// return carries one.
    Note(&'a Json),
    /// Held: release it, unless its run edge names an open run.
    Release {
        step: &'a Json,
        edge: Option<&'a str>,
    },
    /// Returned for this verdict already, and still READY and nobody's:
    /// the nomination alone (module doc, THE WRITES).
    Nominate(&'a Json),
}

/// PURE: does `step` already carry this verdict's note?
pub(crate) fn noted(step: &Json, changes: &Changes) -> bool {
    let note = format!("/metadata/{NOTE_KEY}");
    step.pointer(&note)
        .is_some_and(|n| text(n, "/review") == changes.run && text(n, "/head") == changes.head)
}

/// PURE: the item's `build` step, the one a car is built on.
pub(crate) fn build_step(item: &Json) -> Option<&Json> {
    item.get("steps")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .find(|s| text(s, "/spec_slug") == ITEM_BUILD_SLUG)
}

/// PURE: the plan for `item`'s build on `changes` (module doc): the
/// shared plan, and one case of its own — a build this verdict already
/// returned that still stands READY and nobody's is owed its nomination.
pub(crate) fn plan<'a>(item: &'a Json, changes: &Changes) -> Plan<'a> {
    match plan_by(item, |step| noted(step, changes)) {
        Plan::Leave(why) => match build_step(item) {
            Some(step)
                if text(item, "/status") == "open"
                    && text(step, "/status") == "ready"
                    && text(step, "/assignee_id").is_empty()
                    && noted(step, changes) =>
            {
                Plan::Nominate(step)
            }
            _ => Plan::Leave(why),
        },
        other => other,
    }
}

/// PURE: the plan for `item`'s build, where `done` says whether the step
/// already carries THIS return's note — the one fact that differs between
/// the returns that share it (a CHANGES verdict here, a dock red in
/// `jobs_dock_red_returns_the_build`, backlog 8f3d731a).
pub(crate) fn plan_by<'a>(item: &'a Json, done: impl Fn(&Json) -> bool) -> Plan<'a> {
    let id = short(text(item, "/id"));
    let status = text(item, "/status");
    if status != "open" {
        return Plan::Leave(format!("item {id} is {status:?}, not open"));
    }
    let Some(step) = build_step(item) else {
        return Plan::Leave(format!("item {id} has no `{ITEM_BUILD_SLUG}` step"));
    };
    let done = done(step);
    match text(step, "/status") {
        "ready" if done => Plan::Leave("already returned for this verdict".into()),
        "ready" => Plan::Note(step),
        // The note follows the release, so a held step carrying it was
        // taken after the return: that holder's, never released again.
        "active" if done => Plan::Leave(
            "returned for this verdict, and claimed again since: the holder's to answer".into(),
        ),
        "active" => Plan::Release {
            step,
            edge: Some(text(step, &format!("/metadata/{EDGE_KEY}"))).filter(|e| !e.is_empty()),
        },
        other => Plan::Leave(format!("item {id}'s build is {other:?}, not open")),
    }
}

/// PURE: the merge that records the return on the item's build step.
/// The review's findings stay on the review run, the one place they are
/// written; the repair brief prints them.
/// `nominated` is the seat the nomination landed for, or why none did
/// (no seat, the door refused, or someone holds the step).
pub(crate) fn note_body(
    car: &Json,
    item: &str,
    changes: &Changes,
    released: Option<&str>,
    nominated: Result<&str, &str>,
    at: Option<&str>,
    rule: &str,
) -> Json {
    let builder_run = car_release::builder_run(car);
    let built_by = Some(text(car, "/metadata/built_by")).filter(|b| !b.is_empty());
    let whose = match nominated {
        Ok(seat) => format!("back with {seat}, the seat that built the car, as its repair"),
        Err(_) => "back at its station as a repair candidate, not nominated to the seat that \
                   built the car (see `unnominated`)"
            .to_string(),
    };
    json!({ NOTE_KEY: {
        "review": changes.run,
        "car": text(car, "/id"),
        "branch": text(car, "/metadata/branch"),
        "head": changes.head,
        "requires_forge_head_check": matches!(boss_jobs::car::repair_head(car), boss_jobs::car::RepairHead::NeedsForge),
        "builder_run": builder_run,
        "built_by": built_by,
        "released": released,
        "nominated": nominated.ok(),
        // A door's answer can carry a body: bounded, so the note cannot
        // grow with what a server said.
        "unnominated": nominated.err().map(bounded_nomination_reason),
        "at": at,
        "rule": rule,
        "why": format!(
            "review run {} asked for changes on car {} at {}, so this build is {whose}: \
             `boss dispatch {item}` rechecks the review binding, \
             else the head the car's green vouches for, else the current forge head, before \
             admitting its REPAIR on its own branch; \
             the brief carries the review's findings verbatim (built by {})",
            short(&changes.run),
            short(text(car, "/id")),
            short(&changes.head),
            built_by.or(builder_run).unwrap_or("an unrecorded builder"),
        ),
    }})
}

pub struct JobsChangesReturnTheBuild {
    client: boss_core::machine_token::Client,
    jobs_base: String,
}

impl JobsChangesReturnTheBuild {
    pub fn new(jobs_base: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            client: crate::handlers::common::api_client(),
            jobs_base: jobs_base.into(),
        })
    }

    fn base(&self) -> &str {
        self.jobs_base.trim_end_matches('/')
    }
}

/// `GET {jobs}/api/jobs/{id}` as the dispatcher's reader: the row, or
/// `None` for a 404 (the packet is gone). A refusal for good is
/// permanent; anything else not 2xx is retried.
pub(crate) async fn read_job(
    client: &boss_core::machine_token::Client,
    base: &str,
    id: &str,
) -> Result<Option<Json>, HandlerError> {
    let url = format!("{base}/api/jobs/{id}");
    let resp = client
        .get(&url)
        .header("x-boss-user", dispatcher_reader_header())
        .header("x-sim-origin", sim_origin_value())
        .send()
        .await
        .map_err(|e| HandlerError::Downstream(format!("GET {url}: {e}")))?;
    let status = resp.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !status.is_success() {
        let said = format!(
            "GET {url} returned {status}: {}",
            resp.text().await.unwrap_or_default()
        );
        return Err(if refuses_for_good(status) {
            HandlerError::Permanent(said)
        } else {
            HandlerError::Downstream(said)
        });
    }
    let body = resp
        .json()
        .await
        .map_err(|e| HandlerError::Downstream(format!("GET {url} is not JSON: {e}")))?;
    // A 200 that is not a job is a bad answer, never "the job" (backlog
    // 602640e1); only the 404 above means absent.
    super::common::row_or_refuse(body, &format!("GET {url}"))
        .map(Some)
        .map_err(HandlerError::Downstream)
}

/// PURE: what a WAITING build as read already says about `seat`'s
/// nomination, when that settles it with no write (review 72d0c9c8 F3):
/// a holder — the seat itself when the nomination landed and the writer
/// died before its note, so the redelivery notes it as landed, never as
/// "someone took it first" about the rule's own nominee — or a STANDING
/// nomination ([`standing`]: no later release, and no later record of a
/// claim that ended), a hand's intent this return never erases or
/// overrules.
/// `None`: nothing settles it, and the door is asked.
pub(crate) fn as_it_stands(step: &Json, seat: &str) -> Option<Result<String, String>> {
    let holder = text(step, "/assignee_id").trim();
    if !holder.is_empty() {
        return Some(if holder == seat {
            Ok(seat.to_string())
        } else {
            Err(format!("{holder} holds it"))
        });
    }
    let md = step.get("metadata").unwrap_or(&Json::Null);
    standing(md).map(|actor| {
        Err(format!(
            "a standing nomination of {actor} is on it, an intent this return never erases"
        ))
    })
}

/// PURE: the actor `metadata`'s nomination record still names as an
/// intent, or `None` when it is used: the jobs API's own reading
/// (`step_release::standing_nomination`), which knows every record that
/// ends a claim (review a470cb30 F3; backlogs 36ff8331, 6b33e3d6).
pub(crate) fn standing(metadata: &Json) -> Option<&str> {
    boss_jobs::step_release::standing_nomination(metadata, NOMINATION_KEY)
}

/// PURE: the nomination record on `step` that a return takes off as
/// SPENT before it nominates (module doc, A SPENT RECORD), or `None`
/// when there is none or it still stands. `releasing`: the step is
/// ACTIVE on a run that has closed, so a claim followed the record and
/// its work is over — spent, whoever it named. A waiting step's record
/// is spent only when it no longer stands ([`standing`]): a later hand
/// release, or a later record of a claim that ended.
pub(crate) fn spent_record(step: &Json, releasing: bool) -> Option<&Json> {
    let md = step.get("metadata")?;
    let record = md.get(NOMINATION_KEY).filter(|r| !r.is_null())?;
    (releasing || standing(md).is_none()).then_some(record)
}

/// Take `record`, the spent nomination record, off `item_id`'s `step`
/// through the merge door, judged on the record as read — and, for a
/// release, on the run edge as read — so a hand's nomination or a
/// dispatch written since is left as it stands. The record is kept
/// under [`SPENT_KEY`] in the same merge.
async fn clear_spent(
    client: &boss_core::machine_token::Client,
    base: &str,
    rule: &str,
    item_id: &str,
    step: &Json,
    record: &Json,
    edge: Option<Option<&str>>,
) -> Result<Judged, HandlerError> {
    let mut expect = Map::new();
    expect.insert(NOMINATION_KEY.into(), record.clone());
    if let Some(edge) = edge {
        expect.insert(EDGE_KEY.into(), edge.map_or(Json::Null, |e| json!(e)));
    }
    let body = json!({
        NOMINATION_KEY: Json::Null,
        SPENT_KEY: {
            "record": record,
            "rule": rule,
            "why": "spent: the nomination door refuses on any record, so a return takes a \
                    record no longer standing off before it nominates (review 72d0c9c8 F1)",
        },
    });
    let url = format!(
        "{base}/api/jobs/{item_id}/steps/{}/metadata",
        text(step, "/id")
    );
    write_json_expecting(client, reqwest::Method::PATCH, &url, &body, &expect, rule).await
}

/// Nominate `step` to `nominee`'s seat: the seat, or why nobody holds
/// it. `as_read`: the step as read is the step now (no release came
/// between), so what it holds settles the answer first ([`as_it_stands`])
/// and a spent record on it comes off ([`spent_record`]). The nomination
/// never fails the return — every refusal is logged and answered as the
/// reason, for the note.
async fn nominate_to(
    client: &boss_core::machine_token::Client,
    base: &str,
    rule: &str,
    item_id: &str,
    step: &Json,
    nominee: Option<&Nominee>,
    as_read: bool,
) -> Result<String, String> {
    let (seat, record) = match nominee {
        None => return Err("this return nominates nobody".into()),
        Some(Err(why)) => return Err(why.clone()),
        Some(Ok(n)) => n,
    };
    if as_read {
        if let Some(settled) = as_it_stands(step, seat) {
            return settled;
        }
        if let Some(spent) = spent_record(step, false) {
            match clear_spent(client, base, rule, item_id, step, spent, None).await {
                Ok(Judged::Written) => {}
                Ok(Judged::Moved) => {
                    return Err("the step moved before its spent nomination record came off".into());
                }
                Err(e) => {
                    tracing::warn!(rule, item = %item_id, seat = %seat,
                        "the build's spent nomination record could not come off: {e}");
                    return Err(format!(
                        "its spent nomination record could not come off: {e}"
                    ));
                }
            }
        }
    }
    match nominate(client, base, item_id, text(step, "/id"), record, rule).await {
        Ok(true) => Ok(seat.clone()),
        Ok(false) => Err("someone took or was named to the step since it was read".into()),
        Err(e) => {
            tracing::warn!(rule, item = %item_id, seat = %seat,
                "the build's nomination was refused, so it stands at its station: {e}");
            Err(e)
        }
    }
}

/// What a return did with the item's build.
#[derive(Debug, PartialEq)]
pub(crate) enum Returned {
    /// Nothing written, with why.
    Left(String),
    /// The note landed; `released` names the holder a release took the
    /// step from, `None` when it was already at its station; `nominated`
    /// the seat it was nominated to, or why it was not.
    Noted {
        released: Option<String>,
        nominated: Result<String, String>,
    },
    /// A build already returned and noted was nominated to this seat.
    Nominated(String),
}

/// Carry out `plan` on `item_id`'s build — the release (judged on the run
/// edge as read), the nomination of `nominee` when there is one, and
/// then the note `note(released, nominated)` builds — for every return
/// that sends an item's build back (module doc, THE WRITES). An open run
/// on the edge, or a step that moved between the read and the release,
/// leaves it. A return that nominates nobody (`nominee` is `None`: the
/// dock red's) writes no nomination and reads `Plan::Nominate` as done.
pub(crate) async fn return_build(
    client: &boss_core::machine_token::Client,
    base: &str,
    rule: &str,
    item_id: &str,
    plan: Plan<'_>,
    nominee: Option<&Nominee>,
    note: impl FnOnce(Option<&str>, Result<&str, &str>) -> Json,
) -> Result<Returned, HandlerError> {
    // `as_read`: no release came between the read and the nomination.
    let (step, released, as_read) = match plan {
        Plan::Leave(why) => return Ok(Returned::Left(why)),
        Plan::Nominate(step) => {
            if nominee.is_none() {
                return Ok(Returned::Left("already returned".into()));
            }
            return Ok(
                match nominate_to(client, base, rule, item_id, step, nominee, true).await {
                    Ok(seat) => Returned::Nominated(seat),
                    Err(why) => Returned::Left(format!(
                        "returned already, and not nominated: {}",
                        bounded_nomination_reason(&why)
                    )),
                },
            );
        }
        Plan::Note(step) => (step, None, true),
        Plan::Release { step, edge } => {
            // An unreadable or vanished run is read as open: the step is
            // left rather than taken on a guess.
            if let Some(run) = edge
                && read_job(client, base, run)
                    .await?
                    .is_none_or(|r| text(&r, "/status") != "closed")
            {
                return Ok(Returned::Left(format!("its run {} is open", short(run))));
            }
            // A SPENT RECORD (review 72d0c9c8 F1): a claim followed the
            // step's nomination record and its run has closed, so the
            // record comes off before the release — judged on it and on
            // the edge as read — or the door refuses the seat on it. It
            // goes first so a redelivery after a lost write finds the
            // step still ACTIVE and releases it, never a READY step whose
            // record reads as standing (A SPENT RECORD, module doc).
            if nominee.is_some()
                && let Some(spent) = spent_record(step, true)
                && clear_spent(client, base, rule, item_id, step, spent, Some(edge)).await?
                    == Judged::Moved
            {
                return Ok(Returned::Left(
                    "it moved between the read and the release".into(),
                ));
            }
            // Judged on the edge as read: a repair dispatched since
            // writes its own run there, and is left as it stands.
            let mut expect = Map::new();
            expect.insert(EDGE_KEY.into(), edge.map_or(Json::Null, |e| json!(e)));
            let url = format!("{base}/api/jobs/{item_id}/steps/{}", text(step, "/id"));
            let put = write_json_expecting(
                client,
                reqwest::Method::PUT,
                &url,
                &release_put(),
                &expect,
                rule,
            )
            .await?;
            if put == Judged::Moved {
                return Ok(Returned::Left(
                    "it moved between the read and the release".into(),
                ));
            }
            (
                step,
                Some(text(step, "/assignee_id")).filter(|h| !h.is_empty()),
                false,
            )
        }
    };
    // The watch copies this outcome into its alarm. Bound the reason before
    // it leaves the return, so a peer's response cannot grow either record.
    let nominated = nominate_to(client, base, rule, item_id, step, nominee, as_read)
        .await
        .map_err(|why| bounded_nomination_reason(&why));
    let url = format!(
        "{base}/api/jobs/{item_id}/steps/{}/metadata",
        text(step, "/id")
    );
    // The note lands whatever the step holds now: the release above
    // already moved it, and a ready step's note judges nothing.
    let body = note(released, nominated.as_deref().map_err(String::as_str));
    write_json(client, reqwest::Method::PATCH, &url, &body, rule).await?;
    Ok(Returned::Noted {
        released: released.map(str::to_string),
        nominated,
    })
}

#[async_trait]
impl Handler for JobsChangesReturnTheBuild {
    fn name(&self) -> &'static str {
        HANDLER
    }

    async fn invoke(
        &self,
        _args: &[(String, ArgValue)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let rule = ctx.rule_name.as_str();
        let Some(changes) = changes_of(&ctx.event_payload) else {
            return Ok(());
        };
        let Some(car) = read_job(&self.client, self.base(), &changes.car).await? else {
            return Ok(());
        };
        let item_id = match owed_item(&car, &changes) {
            Ok(item) => item,
            Err(why) => {
                tracing::info!(rule, review = %changes.run, car = %changes.car,
                    "jobs.changes_return_the_build: no repair to route: {why}");
                return Ok(());
            }
        };
        let Some(item) = read_job(&self.client, self.base(), &item_id).await? else {
            return Ok(());
        };
        let plan = plan(&item, &changes);
        if let Plan::Leave(why) = &plan {
            tracing::info!(rule, review = %changes.run, item = %item_id,
                "jobs.changes_return_the_build: left the build: {why}");
            return Ok(());
        }
        let at = ctx.firing_instant().ok().map(|t| t.to_rfc3339());
        // The roster only names the seat: a refused or empty one is the
        // note's `unnominated`, never a stop before the return (F1).
        let roster = read_roster(&self.client, self.base(), rule).await;
        let nominee = nominee_of(
            &self.client,
            self.base(),
            &car,
            &roster,
            &changes,
            rule,
            at.as_deref(),
        )
        .await;
        let note = |released: Option<&str>, nominated: Result<&str, &str>| {
            note_body(
                &car,
                &item_id,
                &changes,
                released,
                nominated,
                at.as_deref(),
                rule,
            )
        };
        match return_build(
            &self.client,
            self.base(),
            rule,
            &item_id,
            plan,
            Some(&nominee),
            note,
        )
        .await?
        {
            Returned::Left(why) => {
                tracing::info!(rule, review = %changes.run, item = %item_id,
                    "jobs.changes_return_the_build: left the build: {why}");
            }
            Returned::Noted {
                released,
                nominated,
            } => {
                tracing::info!(rule, review = %changes.run, car = %changes.car, item = %item_id,
                    released = released.as_deref().unwrap_or("nobody"),
                    nominated = ?nominated,
                    "jobs.changes_return_the_build: returned the item's build to the car's \
                     builder for its repair");
            }
            Returned::Nominated(seat) => {
                tracing::info!(rule, review = %changes.run, car = %changes.car, item = %item_id,
                    seat = %seat,
                    "jobs.changes_return_the_build: nominated a returned build to the car's \
                     builder");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::body::Bytes;
    use axum::http::{HeaderMap, Method, StatusCode, Uri};
    use axum::response::IntoResponse;
    use std::sync::Mutex;

    const RULE: &str = "a-changes-verdict-returns-the-build-to-its-station";
    const CAR: &str = "c0ffee00-0000-4000-8000-000000000000";
    const ITEM: &str = "17e30000-0000-4000-8000-000000000000";
    const BUILDER: &str = "b0b0b0b0-0000-4000-8000-000000000000";
    const REPAIR: &str = "4e9a1400-0000-4000-8000-000000000000";
    const REVIEWER: &str = "5eed5eed-0000-4000-8000-000000000000";
    const OTHER: &str = "0ther000-0000-4000-8000-000000000000";
    const REVIEW_STEP: &str = "00000000-0000-4000-8000-000000000003";
    const BUILD_STEP: &str = "00000000-0000-4000-8000-000000000b1d";
    const H1: &str = "1111111111111111111111111111111111111111";
    const H2: &str = "2222222222222222222222222222222222222222";

    fn held_car() -> Json {
        json!({"id": CAR, "kind": "ship-a-change", "status": "open",
               "metadata": {"branch": "feat/x", "agent_run": BUILDER,
                            "built_by": "claude@algedonic.dev", "backlog_item": ITEM},
               "steps": [{"id": REVIEW_STEP, "spec_slug": "review",
                          "title": boss_jobs::car::REVIEW, "status": "active",
                          "metadata": {"hold": "trust-boundary car", "hold_sha": H1,
                                       "agent_run": REVIEWER}}]})
    }

    fn verdict(id: &str, v: &str, sha: &str) -> Json {
        json!({"id": id, "kind": "agent-run", "status": "open",
               "metadata": {"packet": CAR, "step": "review",
                   "review": {"car": CAR, "branch": "feat/x", "reviewed_sha": sha,
                              "verdict": v, "findings": "B1: the guard reads the wrong key",
                              "at": "2026-11-15T20:04:34Z"}}})
    }

    fn changes() -> Changes {
        changes_of(&verdict(REVIEWER, "changes", H1)).unwrap()
    }

    fn item(status: &str, holder: Option<&str>, edge: Option<&str>) -> Json {
        let mut md = json!({"agent_profile": "builder", "completion_contract":
                            "item-awaits-its-car-v1"});
        if let Some(e) = edge {
            md[EDGE_KEY] = json!(e);
        }
        json!({"id": ITEM, "kind": "backlog-item", "status": "open",
               "steps": [{"id": "00000000-0000-4000-8000-00000000071a", "spec_slug": "triage",
                          "status": "completed", "metadata": {}},
                         {"id": BUILD_STEP, "spec_slug": "build", "status": status,
                          "assignee_id": holder, "metadata": md}]})
    }

    #[test]
    fn only_a_changes_verdict_naming_a_car_and_a_head_is_read() {
        assert_eq!(
            changes(),
            Changes {
                run: REVIEWER.into(),
                car: CAR.into(),
                head: H1.into()
            }
        );
        assert!(changes_of(&verdict(REVIEWER, "release", H1)).is_none());
        assert!(changes_of(&verdict(REVIEWER, "changes", "")).is_none());
        let mut car = verdict(REVIEWER, "changes", H1);
        car["kind"] = json!("ship-a-change");
        assert!(changes_of(&car).is_none(), "only an agent-run's verdict");
    }

    /// The repair door's facts: each one that fails is named, and the
    /// item is answered only when all hold.
    #[test]
    fn the_item_is_owed_only_on_the_repair_doors_facts() {
        assert_eq!(owed_item(&held_car(), &changes()), Ok(ITEM.to_string()));

        let mut closed = held_car();
        closed["status"] = json!("closed");
        let mut unheld = held_car();
        unheld["steps"][0]["metadata"]["hold"] = Json::Null;
        assert_eq!(owed_item(&unheld, &changes()), Ok(ITEM.to_string()));
        unheld["steps"][0]["metadata"]["release"] = json!({});
        let mut moved = held_car();
        moved["steps"][0]["metadata"]["hold_sha"] = json!(H2);
        // A PARTIAL CAR IS OWED ITS ITEM'S REPAIR TOO (backlog 390f9e55):
        // car 5a1cbc09 answers 47601829 as `partial_item`, and its CHANGES
        // (run 75a760c9) returned nothing while this read followed
        // `backlog_item` alone. The repair door now reads both edges.
        let mut partial = held_car();
        partial["metadata"]["backlog_item"] = Json::Null;
        partial["metadata"]["partial_item"] = json!(ITEM);
        assert_eq!(owed_item(&partial, &changes()), Ok(ITEM.to_string()));
        let mut no_item = held_car();
        no_item["metadata"]["backlog_item"] = Json::Null;
        no_item["metadata"]["no_item_reason"] = json!("a chore");
        // A CHANGES landing after the car boarded: its review step is no
        // longer open, so the door (`car_release::holdable`) refuses the
        // repair, and routing it here only sent a builder to that refusal
        // (review d109ceeb N1).
        let mut boarded = held_car();
        boarded["steps"][0]["status"] = json!("completed");
        for (car, says) in [
            (boarded, "review is completed"),
            (closed, "not open"),
            (unheld, "was released"),
            (moved, "the repair is in"),
            (no_item, "names no `backlog_item` or `partial_item`"),
        ] {
            let why = owed_item(&car, &changes()).unwrap_err();
            assert!(why.contains(says), "{says}: {why}");
        }
        let other = changes_of(&verdict(OTHER, "changes", H1)).unwrap();
        assert!(
            owed_item(&held_car(), &other)
                .unwrap_err()
                .contains("not the reviewer")
        );
        let mut by_builder = held_car();
        by_builder["steps"][0]["metadata"]["agent_run"] = json!(BUILDER);
        let builder = changes_of(&verdict(BUILDER, "changes", H1)).unwrap();
        assert!(
            owed_item(&by_builder, &builder)
                .unwrap_err()
                .contains("built car")
        );
    }

    /// `held_car` after `boss step release` freed its reviewer's claim:
    /// the step is back at `ready`, nobody's, its `agent_run` nulled, and
    /// the run it was freed from kept as `released.from_run`.
    fn freed_car(from_run: Option<&str>) -> Json {
        let mut car = held_car();
        let step = &mut car["steps"][0];
        step["status"] = json!("ready");
        step["metadata"]["agent_run"] = Json::Null;
        step["metadata"][boss_jobs::step_release::KEY] = json!({
            "at": "2026-12-10T15:57:23Z", "by": "claude@algedonic.dev",
            "from": "agent-claude-b", boss_jobs::step_release::FROM_RUN: from_run,
            "why": "back to the queue"});
        car
    }

    /// THE CASE (car 360f2842, backlog ab1b663a, 2026-12-10): review run
    /// 8f590dfb asked for changes at the held head 5067cf00, and twelve
    /// hours later its claim on the review step was freed, which nulls
    /// `agent_run` and keeps the run as `released.from_run`. The CHANGES
    /// still stands on the car (`car_release::verdict_stands`, backlog
    /// 091ed832) and the repair door still admits its repair, but this
    /// read asked only for the run the step names NOW, so the hourly watch
    /// alarmed "not returned: run 8f590dfb is not the reviewer car
    /// 360f2842's review step was dispatched to (none)" and the car waited
    /// for nobody.
    #[test]
    fn a_changes_reviewer_freed_from_the_review_step_is_still_owed_the_return() {
        assert_eq!(
            owed_item(&freed_car(Some(REVIEWER)), &changes()),
            Ok(ITEM.to_string())
        );
        // A stale verdict, at a head the hold no longer records, owes a
        // re-review, not a return — freed or not.
        let older = changes_of(&verdict(REVIEWER, "changes", H2)).unwrap();
        let why = owed_item(&freed_car(Some(REVIEWER)), &older).unwrap_err();
        assert!(why.contains("the repair is in"), "{why}");
        // Freed from ANOTHER run, or from no recorded run: this verdict
        // does not stand on the step, and nothing is returned.
        for from in [Some(OTHER), None] {
            let why = owed_item(&freed_car(from), &changes()).unwrap_err();
            assert!(why.contains("not the reviewer"), "{from:?}: {why}");
        }
    }

    #[test]
    fn an_unbound_changes_review_returns_a_candidate_to_the_station() {
        let mut car = held_car();
        car["steps"][0]["metadata"]["hold"] = Json::Null;
        car["steps"][0]["metadata"]
            .as_object_mut()
            .unwrap()
            .remove("hold_sha");
        assert_eq!(owed_item(&car, &changes()), Ok(ITEM.to_string()));
        let note = note_body(&car, ITEM, &changes(), None, Err("no seat"), None, "test");
        assert_eq!(note[NOTE_KEY]["requires_forge_head_check"], true);
        let bound = note_body(
            &held_car(),
            ITEM,
            &changes(),
            None,
            Err("no seat"),
            None,
            "test",
        );
        assert_eq!(bound[NOTE_KEY]["requires_forge_head_check"], false);
    }

    #[test]
    fn a_held_build_is_released_and_a_waiting_one_is_noted() {
        let held = item("active", Some("agent-claude"), Some(BUILDER));
        assert!(matches!(
            plan(&held, &changes()),
            Plan::Release {
                edge: Some(BUILDER),
                ..
            }
        ));
        let waiting = item("ready", None, Some(BUILDER));
        assert!(matches!(plan(&waiting, &changes()), Plan::Note(_)));
        for status in ["pending", "completed", "skipped"] {
            assert!(
                matches!(plan(&item(status, None, None), &changes()), Plan::Leave(_)),
                "{status}"
            );
        }
        let mut closed = item("active", Some("agent-claude"), Some(BUILDER));
        closed["status"] = json!("closed");
        assert!(matches!(plan(&closed, &changes()), Plan::Leave(_)));
    }

    /// The note follows the release: a held step carrying this verdict's
    /// note was claimed after the return, and a ready one is done.
    #[test]
    fn a_build_already_returned_for_this_verdict_is_left() {
        let note = note_body(
            &held_car(),
            ITEM,
            &changes(),
            None,
            Ok("agent-claude"),
            None,
            RULE,
        )[NOTE_KEY]
            .clone();
        for status in ["ready", "active"] {
            let mut step = item(status, Some("agent-claude"), Some(REPAIR));
            step["steps"][1]["metadata"][NOTE_KEY] = note.clone();
            assert!(
                matches!(plan(&step, &changes()), Plan::Leave(_)),
                "{status}"
            );
        }
        // Returned and still nobody's: owed its nomination alone.
        let mut unheld = item("ready", None, Some(BUILDER));
        unheld["steps"][1]["metadata"][NOTE_KEY] = note.clone();
        assert!(matches!(plan(&unheld, &changes()), Plan::Nominate(_)));
        // A new verdict at a new head is a new return.
        let newer = changes_of(&verdict(REVIEWER, "changes", H2)).unwrap();
        let mut step = item("ready", None, Some(BUILDER));
        step["steps"][1]["metadata"][NOTE_KEY] = note;
        assert!(matches!(plan(&step, &newer), Plan::Note(_)));
    }

    /// THE SEAT (be65f8ef): the agent of the run the car's `agent_run`
    /// names wins over `built_by` (after a repair `built_by` is the first
    /// builder, design efb0e44d D6); a login is read as its registry row;
    /// nothing recorded, or a builder no row names, is no seat.
    #[test]
    fn the_builder_seat_is_the_latest_editor_as_the_registry_spells_it() {
        let registry = agents()["data"].as_array().unwrap().clone();
        let car = held_car();
        assert_eq!(
            builder_seat(&car, Some("agent-codex"), &registry),
            Ok("agent-codex".into())
        );
        assert_eq!(
            builder_seat(&car, Some("codex@algedonic.dev"), &registry),
            Ok("agent-codex".into())
        );
        assert_eq!(
            builder_seat(&car, None, &registry),
            Ok("agent-claude".into()),
            "built_by, claude@algedonic.dev, is agent-claude's alias"
        );
        let mut nobody = held_car();
        nobody["metadata"]["built_by"] = Json::Null;
        let why = builder_seat(&nobody, None, &registry).unwrap_err();
        assert!(why.contains("records no builder"), "{why}");
        let why = builder_seat(&car, Some("emp-david"), &registry).unwrap_err();
        assert!(
            why.contains("emp-david") && why.contains("no agents-registry row"),
            "{why}"
        );
    }

    #[test]
    fn the_nomination_record_is_the_doors_shape() {
        let record = nomination_record(
            "agent-codex",
            &changes(),
            RULE,
            Some("2026-11-15T20:04:35+00:00"),
        );
        let mut keys: Vec<&str> = record
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, vec!["assignee_id", "at", "by", "why"]);
        assert!(record.to_string().len() < 4096, "the door's bound");
        let undated = nomination_record("agent-codex", &changes(), RULE, None);
        assert!(undated.get("at").is_none(), "absent, never invented");
    }

    /// A refusal is kept in the note, bounded.
    #[test]
    fn a_long_refusal_is_bounded_in_the_note() {
        let long = "x".repeat(10_000);
        let body = note_body(&held_car(), ITEM, &changes(), None, Err(&long), None, RULE);
        let kept = body[NOTE_KEY]["unnominated"].as_str().unwrap();
        assert_eq!(kept.chars().count(), UNNOMINATED_CHARS);
    }

    #[test]
    fn the_note_names_the_review_the_car_and_its_builder() {
        let body = note_body(
            &held_car(),
            ITEM,
            &changes(),
            Some("agent-claude"),
            Ok("agent-codex"),
            Some("2026-11-15T20:05:00+00:00"),
            RULE,
        );
        let note = &body[NOTE_KEY];
        assert_eq!(note["review"], json!(REVIEWER));
        assert_eq!(note["car"], json!(CAR));
        assert_eq!(note["branch"], json!("feat/x"));
        assert_eq!(note["head"], json!(H1));
        assert_eq!(note["builder_run"], json!(BUILDER));
        assert_eq!(note["built_by"], json!("claude@algedonic.dev"));
        assert_eq!(note["released"], json!("agent-claude"));
        assert_eq!(note["rule"], json!(RULE));
        let why = note["why"].as_str().unwrap();
        assert!(why.contains(&format!("boss dispatch {ITEM}")), "{why}");
        assert!(why.contains("REPAIR"), "{why}");
        assert!(why.contains("back with agent-codex"), "{why}");
        assert_eq!(note["nominated"], json!("agent-codex"));
        assert_eq!(note["unnominated"], Json::Null);
        assert!(
            body.as_object().unwrap().len() == 1,
            "one key, the note: the nomination is the door's own record: {body}"
        );
    }

    /// The jobs API's answers this handler reads and writes. Every
    /// request is logged as `METHOD /path` with its body and its
    /// expectation header.
    struct Api {
        base: String,
        log: Arc<Mutex<Vec<(String, Json, Option<String>)>>>,
    }

    impl Api {
        fn requests(&self) -> Vec<String> {
            self.log
                .lock()
                .unwrap()
                .iter()
                .map(|r| r.0.clone())
                .collect()
        }
        fn sent(&self, req: &str) -> Vec<(Json, Option<String>)> {
            self.log
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.0 == req)
                .map(|r| (r.1.clone(), r.2.clone()))
                .collect()
        }
    }

    /// `runs` are the agent-runs the API serves by id; `put` is the step
    /// PUT's answer (204 unless a test says the step raced).
    async fn api(car: Json, item: Json, runs: Vec<Json>, put: StatusCode) -> Api {
        api_answering(car, item, runs, put, StatusCode::OK).await
    }

    /// The agents registry as the live one reads (2026-12-13): each seat
    /// by its row id, its login as an alias.
    fn agents() -> Json {
        json!({"data": [
            {"id": "agent-claude", "aliases": ["claude@algedonic.dev"]},
            {"id": "agent-codex", "aliases": ["codex@algedonic.dev"]},
        ], "total": 2})
    }

    /// …and `nominate` is the nomination door's answer (409 is its
    /// `automatic_assignment_superseded`: someone holds the step).
    async fn api_answering(
        car: Json,
        item: Json,
        runs: Vec<Json>,
        put: StatusCode,
        nominate: StatusCode,
    ) -> Api {
        api_with_roster(car, item, runs, put, nominate, Ok(agents())).await
    }

    /// …and `roster` is the agents registry's answer: `Ok` the body it
    /// serves, `Err` the status it refuses the read with (review 1245c9c4
    /// F1: an empty or unreadable roster).
    async fn api_with_roster(
        car: Json,
        item: Json,
        runs: Vec<Json>,
        put: StatusCode,
        nominate: StatusCode,
        roster: Result<Json, StatusCode>,
    ) -> Api {
        let log: Arc<Mutex<Vec<(String, Json, Option<String>)>>> = Arc::default();
        let l = log.clone();
        let app = Router::new().fallback(
            move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
                let (log, car, item, runs, roster) = (
                    l.clone(),
                    car.clone(),
                    item.clone(),
                    runs.clone(),
                    roster.clone(),
                );
                async move {
                    let path = uri.path().to_string();
                    let expect = headers
                        .get(boss_jobs::step_metadata_write::EXPECT_HEADER)
                        .and_then(|h| h.to_str().ok())
                        .map(str::to_string);
                    let parsed: Json = serde_json::from_slice(&body).unwrap_or(Json::Null);
                    log.lock()
                        .unwrap()
                        .push((format!("{method} {path}"), parsed, expect));
                    if method == Method::GET {
                        if path == "/api/agents" {
                            return match roster {
                                Ok(body) => axum::Json(body).into_response(),
                                Err(status) => status.into_response(),
                            };
                        }
                        let id = path.trim_start_matches("/api/jobs/");
                        let row = [&car, &item]
                            .into_iter()
                            .chain(runs.iter())
                            .find(|r| r["id"] == json!(id));
                        return match row {
                            // A row served as a refusal: `_answer` is
                            // the status the read gets instead.
                            Some(r) if r["_answer"].is_u64() => {
                                StatusCode::from_u16(r["_answer"].as_u64().unwrap() as u16)
                                    .unwrap()
                                    .into_response()
                            }
                            Some(r) => axum::Json(r.clone()).into_response(),
                            None => StatusCode::NOT_FOUND.into_response(),
                        };
                    }
                    if method == Method::POST && path.ends_with("/nominate-if-unassigned") {
                        return match nominate {
                            StatusCode::CONFLICT => (
                                nominate,
                                axum::Json(json!({"code":
                                    boss_jobs::step_release::AUTOMATIC_ASSIGNMENT_SUPERSEDED,
                                    "error": "the step is held"})),
                            )
                                .into_response(),
                            other => other.into_response(),
                        };
                    }
                    if method == Method::PUT {
                        if put == StatusCode::CONFLICT {
                            return (
                                put,
                                axum::Json(json!({"code": "step_changed",
                                                  "error": "the step changed"})),
                            )
                                .into_response();
                        }
                        return put.into_response();
                    }
                    axum::Json(json!({})).into_response()
                }
            },
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Api {
            base: format!("http://{addr}"),
            log,
        }
    }

    async fn fire(api: &Api, payload: Json) -> Result<(), HandlerError> {
        let ctx = InvocationContext {
            rule_name: RULE.into(),
            triggering_event_id: "evt-review-1".into(),
            triggering_topic: "jobs.job.updated".into(),
            event_payload: payload,
            event_timestamp: Some("2026-11-15T20:04:35Z".parse().unwrap()),
        };
        Arc::new(JobsChangesReturnTheBuild {
            client: crate::handlers::common::api_client(),
            jobs_base: api.base.clone(),
        })
        .invoke(&[], &ctx)
        .await
    }

    fn run(id: &str, status: &str) -> Json {
        json!({"id": id, "kind": "agent-run", "status": status})
    }

    const PUT_BUILD: &str = "PUT /api/jobs/17e30000-0000-4000-8000-000000000000/steps/00000000-0000-4000-8000-000000000b1d";
    const PATCH_BUILD: &str = "PATCH /api/jobs/17e30000-0000-4000-8000-000000000000/steps/00000000-0000-4000-8000-000000000b1d/metadata";
    const NOMINATE_BUILD: &str = "POST /api/jobs/17e30000-0000-4000-8000-000000000000/steps/00000000-0000-4000-8000-000000000b1d/nominate-if-unassigned";

    /// The builder run as `boss dispatch` records it: its signed `agent`.
    fn built_by_run(id: &str, agent: &str) -> Json {
        json!({"id": id, "kind": "agent-run", "status": "closed",
               "metadata": {"agent": agent}})
    }

    /// THE CASE (car 1d5379b5, item 76f89301, 2026-11-15; and the 8.8 h
    /// p90 from CHANGES to repair start of design 077a05c6 §3): the build
    /// is held by the actor that dispatched it, on a builder run that has
    /// closed. It is released, judged on the run edge it was read with,
    /// and NOMINATED AT ONCE to the car's builder seat — the agent of the
    /// run that built it, here agent-codex, not the dispatching holder —
    /// through the conditional nomination door; then the note, naming
    /// the seat (be65f8ef, design 077a05c6 §4 #1).
    #[tokio::test]
    async fn a_changes_verdict_returns_a_held_build_to_its_builder_at_once() {
        let api = api(
            held_car(),
            item("active", Some("agent-claude"), Some(BUILDER)),
            vec![built_by_run(BUILDER, "agent-codex")],
            StatusCode::NO_CONTENT,
        )
        .await;
        fire(&api, verdict(REVIEWER, "changes", H1))
            .await
            .expect("returned");
        let reqs = api.requests();
        let put = reqs.iter().position(|r| r == PUT_BUILD).expect("released");
        let nominate = reqs
            .iter()
            .position(|r| r == NOMINATE_BUILD)
            .expect("nominated");
        let patch = reqs.iter().position(|r| r == PATCH_BUILD).expect("noted");
        assert!(
            put < nominate && nominate < patch,
            "the release, the nomination, then the note: {reqs:?}"
        );
        let (body, expect) = api.sent(PUT_BUILD).remove(0);
        assert_eq!(body, release_put(), "the release is the reclaim's own PUT");
        assert!(
            expect.as_deref().is_some_and(|e| e.contains(BUILDER)),
            "judged on the run edge as read: {expect:?}"
        );
        let (record, _) = api.sent(NOMINATE_BUILD).remove(0);
        assert_eq!(record["assignee_id"], json!("agent-codex"));
        assert_eq!(record["by"], json!(format!("rule:{RULE}")));
        assert_eq!(record["at"], json!("2026-11-15T20:04:35+00:00"));
        let why = record["why"].as_str().unwrap();
        for want in ["5eed5eed", "c0ffee00", "be65f8ef"] {
            assert!(why.contains(want), "{want}: {why}");
        }
        // The record's whole shape is pinned by
        // `the_nomination_record_is_the_doors_shape`: no matchmaker's key
        // (e1eaf72b), which `the_dispatcher_nominates_nobody` refuses to
        // see spelled anywhere in this crate.
        let (note, _) = api.sent(PATCH_BUILD).remove(0);
        assert_eq!(note[NOTE_KEY]["review"], json!(REVIEWER));
        assert_eq!(note[NOTE_KEY]["released"], json!("agent-claude"));
        assert_eq!(note[NOTE_KEY]["nominated"], json!("agent-codex"));
    }

    /// A run that names no `agent` leaves the car's `built_by`, read in
    /// the registry's own spelling: claude@algedonic.dev is agent-claude.
    #[tokio::test]
    async fn a_builder_known_only_by_built_by_is_nominated_by_its_row_id() {
        let api = api(
            held_car(),
            item("active", Some("agent-codex"), Some(BUILDER)),
            vec![run(BUILDER, "closed")],
            StatusCode::NO_CONTENT,
        )
        .await;
        fire(&api, verdict(REVIEWER, "changes", H1))
            .await
            .expect("returned");
        let (record, _) = api.sent(NOMINATE_BUILD).remove(0);
        assert_eq!(record["assignee_id"], json!("agent-claude"));
    }

    /// A builder no agents-registry row names is no seat: the build is
    /// still released and noted, at its station, and nobody is nominated.
    /// The note says so, so the reader knows why no seat holds it.
    #[tokio::test]
    async fn a_builder_with_no_seat_leaves_the_build_at_its_station() {
        let mut car = held_car();
        car["metadata"]["built_by"] = json!("someone@elsewhere.example");
        let api = api(
            car,
            item("active", Some("agent-claude"), Some(BUILDER)),
            vec![run(BUILDER, "closed")],
            StatusCode::NO_CONTENT,
        )
        .await;
        fire(&api, verdict(REVIEWER, "changes", H1))
            .await
            .expect("returned");
        let reqs = api.requests();
        assert!(reqs.iter().any(|r| r == PUT_BUILD), "released: {reqs:?}");
        assert!(api.sent(NOMINATE_BUILD).is_empty(), "{reqs:?}");
        let (note, _) = api.sent(PATCH_BUILD).remove(0);
        assert_eq!(note[NOTE_KEY]["nominated"], Json::Null);
        let unnamed = note[NOTE_KEY]["unnominated"].as_str().unwrap();
        assert!(unnamed.contains("someone@elsewhere.example"), "{unnamed}");
    }

    /// REVIEW 1245c9c4 F1 (2026-12-13): the roster is read only to NAME a
    /// seat, so a roster that cannot name one — an empty registry, which
    /// `read_agents` refuses for good, or a read the registry refuses —
    /// never stops the return the handler made before it read one. The
    /// closed-run build is released and noted at its station, nobody is
    /// nominated, the note names the roster as why, and the firing
    /// succeeds rather than dead-letter with the build still held.
    #[tokio::test]
    async fn an_unreadable_or_empty_roster_still_returns_the_build() {
        for roster in [
            Ok(json!({"data": [], "total": 0})),
            Err(StatusCode::SERVICE_UNAVAILABLE),
        ] {
            let api = api_with_roster(
                held_car(),
                item("active", Some("agent-claude"), Some(BUILDER)),
                vec![built_by_run(BUILDER, "agent-codex")],
                StatusCode::NO_CONTENT,
                StatusCode::OK,
                roster.clone(),
            )
            .await;
            fire(&api, verdict(REVIEWER, "changes", H1))
                .await
                .unwrap_or_else(|e| panic!("{roster:?}: the return is not stopped: {e}"));
            let reqs = api.requests();
            let put = reqs.iter().position(|r| r == PUT_BUILD);
            let patch = reqs.iter().position(|r| r == PATCH_BUILD);
            assert!(
                put.is_some() && put < patch,
                "{roster:?}: released, then noted: {reqs:?}"
            );
            assert!(api.sent(NOMINATE_BUILD).is_empty(), "{roster:?}: {reqs:?}");
            let (note, _) = api.sent(PATCH_BUILD).remove(0);
            assert_eq!(note[NOTE_KEY]["released"], json!("agent-claude"));
            assert_eq!(note[NOTE_KEY]["nominated"], Json::Null);
            let unnamed = note[NOTE_KEY]["unnominated"].as_str().unwrap();
            assert!(unnamed.contains("agents registry"), "{roster:?}: {unnamed}");
        }
    }

    /// The nomination door refusing — someone took the step first (409
    /// superseded) or the door is down (503) — never loses the return:
    /// the note lands, naming no seat, and the hourly sweep nominates a
    /// noted build still nobody's.
    #[tokio::test]
    async fn a_refused_nomination_still_notes_the_return() {
        for answer in [StatusCode::CONFLICT, StatusCode::SERVICE_UNAVAILABLE] {
            let api = api_answering(
                held_car(),
                item("active", Some("agent-claude"), Some(BUILDER)),
                vec![built_by_run(BUILDER, "agent-codex")],
                StatusCode::NO_CONTENT,
                answer,
            )
            .await;
            fire(&api, verdict(REVIEWER, "changes", H1))
                .await
                .expect("returned");
            assert_eq!(api.sent(NOMINATE_BUILD).len(), 1, "{answer}");
            let (note, _) = api.sent(PATCH_BUILD).remove(0);
            assert_eq!(note[NOTE_KEY]["nominated"], Json::Null, "{answer}");
        }
    }

    /// A build this verdict already returned, still READY and nobody's —
    /// a return made before the seat, on a car still open and held —
    /// gets the nomination alone: the note is there, and the release is
    /// not repeated. (Of the returned builds standing so on 2026-12-13
    /// 07:18Z, 34 of 44 named a car no longer open; no rule reaches
    /// those, rightly: the repair door admits no repair of a closed car.
    /// Review 72d0c9c8 F2.)
    #[tokio::test]
    async fn a_returned_build_still_nobodys_is_nominated_alone() {
        let note = note_body_for_test();
        let mut waiting = item("ready", None, Some(BUILDER));
        waiting["steps"][1]["metadata"][NOTE_KEY] = note;
        let api = api(
            held_car(),
            waiting,
            vec![built_by_run(BUILDER, "agent-codex")],
            StatusCode::NO_CONTENT,
        )
        .await;
        fire(&api, verdict(REVIEWER, "changes", H1))
            .await
            .expect("nominated");
        assert!(api.sent(PUT_BUILD).is_empty(), "{:?}", api.requests());
        assert!(api.sent(PATCH_BUILD).is_empty(), "{:?}", api.requests());
        let (record, _) = api.sent(NOMINATE_BUILD).remove(0);
        assert_eq!(record["assignee_id"], json!("agent-codex"));
    }

    /// …and one already nominated to anybody, or claimed, is left whole.
    #[tokio::test]
    async fn a_returned_build_someone_holds_is_left() {
        for status in ["ready", "active"] {
            let mut held = item(status, Some("agent-claude"), Some(REPAIR));
            held["steps"][1]["metadata"][NOTE_KEY] = note_body_for_test();
            let api = api(
                held_car(),
                held,
                vec![run(REPAIR, "open")],
                StatusCode::NO_CONTENT,
            )
            .await;
            fire(&api, verdict(REVIEWER, "changes", H1))
                .await
                .expect("left");
            assert!(
                api.requests().iter().all(|r| r.starts_with("GET ")),
                "{status}: {:?}",
                api.requests()
            );
        }
    }

    /// This verdict's note as the return writes it.
    fn note_body_for_test() -> Json {
        json!({"review": REVIEWER, "car": CAR, "head": H1})
    }

    /// …and the same for a car answering its item as ONE PIECE of it
    /// (backlog 390f9e55; car 5a1cbc09, item 47601829): its CHANGES
    /// returns the item's build exactly as a closing car's does.
    #[tokio::test]
    async fn a_changes_verdict_on_a_partial_car_returns_its_items_build() {
        let mut car = held_car();
        car["metadata"]["backlog_item"] = Json::Null;
        car["metadata"]["partial_item"] = json!(ITEM);
        let api = api(
            car,
            item("active", Some("agent-claude"), Some(BUILDER)),
            vec![run(BUILDER, "closed")],
            StatusCode::NO_CONTENT,
        )
        .await;
        fire(&api, verdict(REVIEWER, "changes", H1))
            .await
            .expect("returned");
        let reqs = api.requests();
        assert!(reqs.iter().any(|r| r == PUT_BUILD), "released: {reqs:?}");
        assert!(reqs.iter().any(|r| r == PATCH_BUILD), "noted: {reqs:?}");
    }

    /// …and for a car whose reviewer's claim was freed after its CHANGES
    /// (car 360f2842, backlog ab1b663a): a later write of that run fires
    /// the rule, and the build goes back to its station.
    #[tokio::test]
    async fn a_changes_verdict_whose_claim_was_freed_returns_the_build() {
        let api = api(
            freed_car(Some(REVIEWER)),
            item("active", Some("agent-claude"), Some(BUILDER)),
            vec![run(BUILDER, "closed")],
            StatusCode::NO_CONTENT,
        )
        .await;
        fire(&api, verdict(REVIEWER, "changes", H1))
            .await
            .expect("returned");
        let reqs = api.requests();
        assert!(reqs.iter().any(|r| r == PUT_BUILD), "released: {reqs:?}");
        let (note, _) = api.sent(PATCH_BUILD).remove(0);
        assert_eq!(note[NOTE_KEY]["review"], json!(REVIEWER));
        assert_eq!(note[NOTE_KEY]["head"], json!(H1));
    }

    /// A build already at its station is not released again: it is
    /// nominated to the builder's seat and noted, with no PUT of its
    /// status.
    #[tokio::test]
    async fn a_waiting_build_is_nominated_and_noted() {
        let api = api(
            held_car(),
            item("ready", None, Some(BUILDER)),
            vec![],
            StatusCode::NO_CONTENT,
        )
        .await;
        fire(&api, verdict(REVIEWER, "changes", H1))
            .await
            .expect("noted");
        assert!(api.sent(PUT_BUILD).is_empty(), "{:?}", api.requests());
        let (record, _) = api.sent(NOMINATE_BUILD).remove(0);
        assert_eq!(record["assignee_id"], json!("agent-claude"), "built_by");
        let (note, _) = api.sent(PATCH_BUILD).remove(0);
        assert_eq!(note[NOTE_KEY]["released"], Json::Null);
        assert_eq!(note[NOTE_KEY]["nominated"], json!("agent-claude"));
    }

    /// A run open on the build — a repair already dispatched, or the
    /// builder's own run not yet reported — leaves it untouched.
    #[tokio::test]
    async fn a_build_with_an_open_run_is_left() {
        for (edge, status) in [(REPAIR, "open"), (BUILDER, "open")] {
            let api = api(
                held_car(),
                item("active", Some("agent-claude"), Some(edge)),
                vec![run(edge, status)],
                StatusCode::NO_CONTENT,
            )
            .await;
            fire(&api, verdict(REVIEWER, "changes", H1))
                .await
                .expect("left");
            assert!(
                api.requests().iter().all(|r| r.starts_with("GET ")),
                "{edge}: {:?}",
                api.requests()
            );
        }
    }

    /// A repair dispatched between the read and the release moves the
    /// edge, and the judged PUT is refused: nothing else is written.
    #[tokio::test]
    async fn a_build_that_moved_before_the_release_is_left() {
        let api = api(
            held_car(),
            item("active", Some("agent-claude"), Some(BUILDER)),
            vec![run(BUILDER, "closed")],
            StatusCode::CONFLICT,
        )
        .await;
        fire(&api, verdict(REVIEWER, "changes", H1))
            .await
            .expect("left");
        assert_eq!(api.sent(PUT_BUILD).len(), 1);
        assert!(api.sent(PATCH_BUILD).is_empty(), "{:?}", api.requests());
    }

    /// A RELEASE reads nothing at all; a CHANGES the repair door would
    /// refuse reads the car and writes nothing.
    #[tokio::test]
    async fn no_repair_owed_writes_nothing() {
        let api = api(
            held_car(),
            item("active", Some("agent-claude"), Some(BUILDER)),
            vec![run(BUILDER, "closed")],
            StatusCode::NO_CONTENT,
        )
        .await;
        fire(&api, verdict(REVIEWER, "release", H1))
            .await
            .expect("a no-op");
        assert!(api.requests().is_empty(), "{:?}", api.requests());
        fire(&api, verdict(REVIEWER, "changes", H2))
            .await
            .expect("a no-op");
        assert_eq!(api.requests(), vec![format!("GET /api/jobs/{CAR}")]);
    }

    /// A builder run the record holds but will not serve (a 500) is no
    /// fact about its agent, and the run edge is the stronger reading
    /// (design efb0e44d D6): it names NO seat, never the car's
    /// `built_by` (review 72d0c9c8 F4 — turning the read error into
    /// "no run" nominated `built_by`'s seat and every test still passed).
    #[tokio::test]
    async fn an_unreadable_builder_run_names_no_seat() {
        let api = api(
            held_car(),
            item("active", Some("agent-claude"), Some(REPAIR)),
            vec![
                json!({"id": BUILDER, "_answer": 500}),
                run(REPAIR, "closed"),
            ],
            StatusCode::NO_CONTENT,
        )
        .await;
        fire(&api, verdict(REVIEWER, "changes", H1))
            .await
            .expect("returned");
        assert!(api.sent(NOMINATE_BUILD).is_empty(), "{:?}", api.requests());
        let (note, _) = api.sent(PATCH_BUILD).remove(0);
        assert_eq!(note[NOTE_KEY]["nominated"], Json::Null);
        let why = note[NOTE_KEY]["unnominated"].as_str().unwrap();
        assert!(why.contains("could not be read"), "{why}");
    }

    // ---- THROUGH THE REAL DOOR (review 72d0c9c8 F1, F3, F5) ----
    //
    // The stub above answers the nomination door 200 whatever the step
    // holds, so a door that refuses on a leftover record was green there.
    // These serve `boss_jobs::http::router` over `InMemoryJobs` — the
    // nomination door, the merge door's expectation and the claim door as
    // the jobs API runs them — with only the agents registry stubbed.

    /// A hand's nomination as `boss step nominate` records it.
    fn hands_record(who: &str, at: &str) -> Json {
        json!({"assignee_id": who, "by": "claude@algedonic.dev",
               "why": "first build", "at": at})
    }

    /// The jobs API over `InMemoryJobs`, holding the held car, its
    /// item and the closed builder run (agent-codex); the item's build is
    /// `status`, held by `holder`, carrying `metadata`.
    async fn real_door(
        status: boss_core::job::StepStatus,
        holder: Option<&str>,
        metadata: Json,
    ) -> (Api, Arc<boss_jobs::InMemoryJobs>) {
        use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepId, StepStatus, Subject};
        use boss_jobs::JobsRepository as _;
        use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
        let uid = |s: &str| uuid::Uuid::parse_str(s).unwrap();
        let jobs = Arc::new(boss_jobs::InMemoryJobs::new());
        let mk = |id: &str, kind: &str, status: JobStatus, md: Json| {
            let mut j = Job::new(
                kind,
                Subject::new("custom", "feat/x"),
                "real door",
                "emp-owner",
                Priority::Standard,
                chrono::NaiveDate::from_ymd_opt(2026, 12, 13).unwrap(),
            );
            j.id = JobId::from_uuid(uid(id));
            j.status = status;
            j.metadata = md;
            j
        };
        let car = mk(
            CAR,
            "ship-a-change",
            JobStatus::Open,
            held_car()["metadata"].clone(),
        );
        let it = mk(ITEM, "backlog-item", JobStatus::Open, json!({}));
        let b = mk(
            BUILDER,
            "agent-run",
            JobStatus::Closed,
            json!({"agent": "agent-codex"}),
        );
        for j in [&car, &it, &b] {
            jobs.create_job(j).await.unwrap();
        }
        let mut review = Step::new(car.id, "task", boss_jobs::car::REVIEW, 1);
        review.id = StepId::from_uuid(uid(REVIEW_STEP));
        review.spec_slug = Some("review".into());
        review.status = StepStatus::Active;
        review.assignee_id = Some("agent-claude-b".into());
        review.metadata = held_car()["steps"][0]["metadata"].clone();
        jobs.add_step(&review).await.unwrap();
        let mut build = Step::new(it.id, "task", "Build the change", 1);
        build.id = StepId::from_uuid(uid(BUILD_STEP));
        build.spec_slug = Some("build".into());
        build.status = status;
        build.assignee_id = holder.map(str::to_string);
        build.metadata = metadata;
        jobs.add_step(&build).await.unwrap();
        let mut policy = FakePolicyClient::builder();
        for (action, resource) in [
            (Action::Read, Resource::job()),
            (Action::Update, Resource::job()),
            (Action::Update, Resource::step()),
        ] {
            policy = policy.allow("platform-admin", action, resource, Scope::All);
        }
        let policy: Arc<dyn PolicyClient> = Arc::new(policy.build());
        let bus = boss_testing::RecordingEventBus::new();
        let bus_dyn: Arc<dyn boss_core::port::EventBus> = bus.clone();
        let real = boss_jobs::http::router(boss_jobs::http::JobsApiState::minimal(
            jobs.clone(),
            bus,
            boss_core::publisher::DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        ));
        let app = Router::new()
            .route(
                "/api/agents",
                axum::routing::get(|| async { axum::Json(agents()) }),
            )
            .fallback_service(real);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (
            Api {
                base,
                log: Arc::default(),
            },
            jobs,
        )
    }

    /// The build as the record now holds it.
    async fn build_now(jobs: &boss_jobs::InMemoryJobs) -> boss_core::job::Step {
        use boss_jobs::JobsRepository as _;
        let id = boss_core::job::StepId::from_uuid(uuid::Uuid::parse_str(BUILD_STEP).unwrap());
        jobs.get_step(&id).await.unwrap().unwrap()
    }

    /// F1, round 2: round 1 nominates the build to agent-codex, which
    /// claims it through the real claim door; its repair moves the hold
    /// to H2 and the same reviewer asks for changes again. Round 1's own
    /// record, spent by that claim, must not keep the seat out of round
    /// 2 — before this repair the door answered 409 on any record and the
    /// build stood ready and nobody's, its note saying someone took it.
    #[tokio::test]
    async fn a_second_changes_round_reaches_the_builder_through_the_real_door() {
        use boss_core::job::StepStatus;
        use boss_jobs::JobsRepository as _;
        let (api, jobs) = real_door(
            StepStatus::Active,
            Some("agent-codex"),
            json!({EDGE_KEY: BUILDER}),
        )
        .await;
        fire(&api, verdict(REVIEWER, "changes", H1))
            .await
            .expect("round 1");
        let s = build_now(&jobs).await;
        assert_eq!(s.assignee_id.as_deref(), Some("agent-codex"), "round 1");
        let claim = crate::handlers::common::api_client()
            .post(format!(
                "{}/api/jobs/{ITEM}/steps/{BUILD_STEP}/claim",
                api.base
            ))
            .header(
                "x-boss-user",
                json!({"id": "agent-codex", "role": "platform-admin",
                       "access_tier": "operator", "territory_account_ids": [],
                       "direct_report_ids": []})
                .to_string(),
            )
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert!(claim.status().is_success(), "claimed: {}", claim.status());
        assert_eq!(build_now(&jobs).await.status, StepStatus::Active);
        let review_id =
            boss_core::job::StepId::from_uuid(uuid::Uuid::parse_str(REVIEW_STEP).unwrap());
        let mut r = jobs.get_step(&review_id).await.unwrap().unwrap();
        r.metadata["hold_sha"] = json!(H2);
        jobs.update_step(&r).await.unwrap();
        for firing in 0..2 {
            fire(&api, verdict(REVIEWER, "changes", H2))
                .await
                .expect("round 2");
            let s = build_now(&jobs).await;
            assert_eq!(s.status, StepStatus::Ready, "round 2, firing {firing}");
            assert_eq!(
                s.assignee_id.as_deref(),
                Some("agent-codex"),
                "round 2, firing {firing}: {}",
                s.metadata
            );
            assert_eq!(s.metadata[NOTE_KEY]["head"], json!(H2));
            assert_eq!(s.metadata[NOTE_KEY]["nominated"], json!("agent-codex"));
            assert_eq!(
                s.metadata["nomination_requested"]["why"]
                    .as_str()
                    .map(|w| w.contains(&H2[..8])),
                Some(true),
                "round 2's own record: {}",
                s.metadata
            );
        }
    }

    /// F1, round 1: a hand nominated the build once (agent-codex, 12-03),
    /// its run took it and closed. That record is spent by the claim that
    /// followed it, so it comes off with the release — kept beside the
    /// step under `spent_nomination` — and the seat is nominated.
    #[tokio::test]
    async fn a_hands_spent_nomination_does_not_keep_the_builder_out() {
        use boss_core::job::StepStatus;
        let (api, jobs) = real_door(
            StepStatus::Active,
            Some("agent-codex"),
            json!({EDGE_KEY: BUILDER,
                   "nomination_requested": hands_record("agent-codex", "2026-12-03T14:33:22Z")}),
        )
        .await;
        fire(&api, verdict(REVIEWER, "changes", H1))
            .await
            .expect("returned");
        let s = build_now(&jobs).await;
        assert_eq!(s.status, StepStatus::Ready);
        assert_eq!(
            s.assignee_id.as_deref(),
            Some("agent-codex"),
            "{}",
            s.metadata
        );
        assert_eq!(s.metadata[NOTE_KEY]["nominated"], json!("agent-codex"));
        assert_eq!(
            s.metadata["nomination_requested"]["by"],
            json!(format!("rule:{RULE}"))
        );
        assert_eq!(
            s.metadata["spent_nomination"]["record"]["by"],
            json!("claude@algedonic.dev"),
            "the hand's record is kept beside the step: {}",
            s.metadata
        );
    }

    /// The other half of F1: a build READY and nobody's whose record still
    /// STANDS (dated, no later release — `step_release::standing_nomination`,
    /// the API's own reading) is a hand's fresh intent. It is never erased
    /// or overruled: nothing but the note is written, and the note names
    /// the nomination that stands.
    #[tokio::test]
    async fn a_hands_standing_nomination_on_a_waiting_build_is_never_erased() {
        use boss_core::job::StepStatus;
        let record = hands_record("agent-claude", "2026-12-13T09:00:00Z");
        let (api, jobs) = real_door(
            StepStatus::Ready,
            None,
            json!({EDGE_KEY: BUILDER, "nomination_requested": record.clone()}),
        )
        .await;
        fire(&api, verdict(REVIEWER, "changes", H1))
            .await
            .expect("noted");
        let s = build_now(&jobs).await;
        assert_eq!(s.metadata["nomination_requested"], record);
        assert_eq!(s.assignee_id, None);
        assert_eq!(s.metadata[NOTE_KEY]["nominated"], Json::Null);
        let why = s.metadata[NOTE_KEY]["unnominated"].as_str().unwrap();
        assert!(why.contains("agent-claude"), "{why}");
        assert_eq!(s.metadata.get("spent_nomination"), None);
    }

    /// …while one a later dated release spent no longer stands, as the API
    /// reads it: it comes off, and the seat is nominated.
    #[tokio::test]
    async fn a_waiting_build_whose_record_a_release_spent_is_nominated() {
        use boss_core::job::StepStatus;
        let (api, jobs) = real_door(
            StepStatus::Ready,
            None,
            json!({EDGE_KEY: BUILDER,
                   "nomination_requested": hands_record("agent-claude", "2026-12-03T14:33:22Z"),
                   "released": {"from": "agent-claude", "at": "2026-12-04T08:00:00Z"}}),
        )
        .await;
        fire(&api, verdict(REVIEWER, "changes", H1))
            .await
            .expect("returned");
        let s = build_now(&jobs).await;
        assert_eq!(
            s.assignee_id.as_deref(),
            Some("agent-codex"),
            "{}",
            s.metadata
        );
        assert_eq!(s.metadata[NOTE_KEY]["nominated"], json!("agent-codex"));
        assert_eq!(
            s.metadata["spent_nomination"]["record"]["assignee_id"],
            json!("agent-claude")
        );
    }

    /// F3: the nomination landed and the writer died before the note.
    /// The redelivery finds the build READY with the seat already holding
    /// it, and the note says so — never "someone took it first" about the
    /// rule's own nominee.
    #[tokio::test]
    async fn a_nomination_that_landed_before_the_note_is_noted_as_landed() {
        use boss_core::job::StepStatus;
        let ours = nomination_record(
            "agent-codex",
            &changes(),
            RULE,
            Some("2026-11-15T20:04:35+00:00"),
        );
        let (api, jobs) = real_door(
            StepStatus::Ready,
            Some("agent-codex"),
            json!({EDGE_KEY: BUILDER, "nomination_requested": ours.clone()}),
        )
        .await;
        fire(&api, verdict(REVIEWER, "changes", H1))
            .await
            .expect("noted");
        let s = build_now(&jobs).await;
        assert_eq!(s.assignee_id.as_deref(), Some("agent-codex"));
        assert_eq!(s.metadata["nomination_requested"], ours);
        assert_eq!(
            s.metadata[NOTE_KEY]["nominated"],
            json!("agent-codex"),
            "{}",
            s.metadata
        );
        assert_eq!(s.metadata[NOTE_KEY]["unnominated"], Json::Null);
    }

    /// Review a470cb30 F3 (2026-12-14): main's closed-run sweep (3fba6b32,
    /// item 70192032) sets a build under a backlog_item car back to READY
    /// and nobody's once its landed run has been closed fifteen minutes,
    /// so a CHANGES verdict usually finds the build waiting, not held.
    /// Its record of a hand's earlier nomination (agent-claude, 12-03)
    /// was spent by the claim that followed it, and the sweep's
    /// `released_on_run_close` says that claim ended. Through the real
    /// router, with the real sweep ahead of the verdict, the return takes
    /// that record off and nominates the builder seat, on every firing —
    /// before this repair it read the record as standing and left the
    /// build nobody's.
    #[tokio::test]
    async fn a_build_the_closed_run_sweep_set_waiting_reaches_its_builder() {
        use crate::handlers::jobs_reclaim_abandoned_step::JobsReclaimAbandonedStep;
        use boss_core::job::{JobId, StepStatus};
        use boss_jobs::JobsRepository as _;
        let (api, jobs) = real_door(
            StepStatus::Active,
            Some("agent-codex"),
            json!({EDGE_KEY: BUILDER, "agent_model": "gpt-5.3-codex",
                   "nomination_requested": hands_record("agent-claude", "2026-12-03T14:52:06Z")}),
        )
        .await;
        let run_id = JobId::from_uuid(uuid::Uuid::parse_str(BUILDER).unwrap());
        let mut run = jobs.get_job(&run_id).await.unwrap().unwrap();
        run.metadata = json!({"agent": "agent-codex", "outcome": "landed",
                              "closed_at": "2026-12-13T20:00:00Z"});
        jobs.update_job(&run).await.unwrap();
        let s = |v: &str| ArgValue::String(v.into());
        // `a-closed-runs-leftover-claims-are-released-every-fifteen-minutes`'s
        // own arguments, on a tick.
        let sweep_args = vec![
            ("ended".to_string(), s("closed")),
            ("run_kind".to_string(), s("agent-run")),
            ("link".to_string(), s("agent_run")),
            ("evidence_key".to_string(), s("released_on_run_close")),
            ("carry_run".to_string(), s("report")),
            ("after_hours".to_string(), s("0.25")),
        ];
        let tick = InvocationContext {
            rule_name: "a-closed-runs-leftover-claims-are-released-every-fifteen-minutes".into(),
            triggering_event_id: "tick-1".into(),
            triggering_topic: "schedule".into(),
            event_payload: json!({"_day": "2026-12-14", "_at": "2026-12-14T09:00:00Z"}),
            event_timestamp: None,
        };
        JobsReclaimAbandonedStep::with_client(
            crate::handlers::common::api_client(),
            api.base.clone(),
        )
        .invoke(&sweep_args, &tick)
        .await
        .expect("the sweep runs");
        let swept = build_now(&jobs).await;
        assert_eq!(swept.status, StepStatus::Ready, "{}", swept.metadata);
        assert_eq!(swept.assignee_id, None, "the sweep frees it to nobody");
        assert!(
            swept.metadata.get("released_on_run_close").is_some(),
            "{}",
            swept.metadata
        );
        for firing in 0..2 {
            fire(&api, verdict(REVIEWER, "changes", H1))
                .await
                .expect("returned");
            let b = build_now(&jobs).await;
            assert_eq!(b.status, StepStatus::Ready, "firing {firing}");
            assert_eq!(
                b.assignee_id.as_deref(),
                Some("agent-codex"),
                "firing {firing}: {}",
                b.metadata
            );
            assert_eq!(b.metadata[NOTE_KEY]["nominated"], json!("agent-codex"));
            assert_eq!(
                b.metadata["spent_nomination"]["record"]["assignee_id"],
                json!("agent-claude"),
                "the spent record is kept beside the step: {}",
                b.metadata
            );
        }
    }

    /// Backlog 6b33e3d6: the urgent watch ended the claim that used the
    /// nomination and said so under `released_unrun`, which nothing that
    /// judges a nomination read. In the record's live shape (0cb49cfc,
    /// 2026-11-29), and in the one a claim that never had a run leaves,
    /// the return takes the used nomination off and nominates the car's
    /// builder.
    #[tokio::test]
    async fn a_build_the_urgent_watch_freed_reaches_its_builder() {
        use boss_core::job::StepStatus;
        for from_run in [json!(BUILDER), Json::Null] {
            let nomination = hands_record("agent-claude", "2026-11-28T14:29:14Z");
            let (api, jobs) = real_door(
                StepStatus::Ready,
                None,
                json!({"nomination_requested": nomination.clone(),
                       "released_unrun": {
                           "from_assignee": "agent-claude", "from_run": from_run,
                           "runs": 1, "idle_hours": 8.0, "after_hours": 6,
                           "at": "2026-11-29T09:00:00+00:00",
                           "rule": "an-urgent-item-is-released-when-unrun-and-rescoped-when-long"}}),
            )
            .await;
            fire(&api, verdict(REVIEWER, "changes", H1))
                .await
                .expect("returned");
            let s = build_now(&jobs).await;
            assert_eq!(
                s.assignee_id.as_deref(),
                Some("agent-codex"),
                "from_run {from_run}: {}",
                s.metadata
            );
            assert_eq!(s.metadata[NOTE_KEY]["nominated"], json!("agent-codex"));
            assert_eq!(s.metadata["spent_nomination"]["record"], nomination);
        }
    }

    /// The car's dock re-gate red, returned at `at` through its own
    /// handler over the same router: the writer of the `returned_for_red`
    /// note that may record no claim at all.
    async fn dock_red_returns(api: &Api, jobs: &boss_jobs::InMemoryJobs, at: &str) {
        use crate::handlers::jobs_dock_red_returns_the_build as dock;
        use boss_core::job::JobId;
        use boss_jobs::{JobsRepository as _, dock_red};
        let red = dock_red::RegateRed {
            gate_run: "33f1a846-0000-4000-8000-000000000000".into(),
            head: H1.into(),
            main: H2.into(),
            verdict: "failed".into(),
            checks: vec!["test".into()],
            garaged: true,
            returned: true,
        };
        let car_id = JobId::from_uuid(uuid::Uuid::parse_str(CAR).unwrap());
        let mut car = jobs.get_job(&car_id).await.unwrap().unwrap();
        car.metadata[dock_red::BASE_REGATE] = json!({"main": H2, "head": H1,
            "gate_run": red.gate_run.clone(), "reds": 1, dock_red::RED: red.to_value()});
        jobs.update_job(&car).await.unwrap();
        let ctx = InvocationContext {
            rule_name: "a-dock-red-returns-the-build-to-its-station".into(),
            triggering_event_id: "evt-dock-red-1".into(),
            triggering_topic: "jobs.job.updated".into(),
            event_payload: json!({"id": CAR, "kind": "ship-a-change", "status": "open",
                                  "metadata": car.metadata.clone()}),
            event_timestamp: Some(at.parse().unwrap()),
        };
        dock::JobsDockRedReturnsTheBuild::new(api.base.clone())
            .invoke(&[], &ctx)
            .await
            .expect("the dock red returns");
        let note = build_now(jobs).await.metadata[dock::NOTE_KEY].clone();
        assert_eq!(note["gate_run"]["id"], json!(red.gate_run), "{note}");
    }

    /// Review 48c8d06b (backlog 36ff8331): a hand's fresh nomination on a
    /// build READY and nobody's, then the dock's red on the car. That
    /// return found the build at its station already, released no claim
    /// and wrote its note alone, so nothing spent the nomination: a later
    /// CHANGES leaves it on the step and names it.
    #[tokio::test]
    async fn a_dock_red_on_a_waiting_build_does_not_spend_a_fresh_nomination() {
        use boss_core::job::StepStatus;
        let record = hands_record("agent-claude", "2026-12-13T09:00:00Z");
        let (api, jobs) = real_door(
            StepStatus::Ready,
            None,
            json!({EDGE_KEY: BUILDER, "nomination_requested": record.clone()}),
        )
        .await;
        dock_red_returns(&api, &jobs, "2026-12-13T10:00:00Z").await;
        fire(&api, verdict(REVIEWER, "changes", H1))
            .await
            .expect("noted");
        let s = build_now(&jobs).await;
        assert_eq!(s.metadata["nomination_requested"], record, "{}", s.metadata);
        assert_eq!(s.assignee_id, None, "{}", s.metadata);
        assert_eq!(s.metadata.get("spent_nomination"), None);
        let why = s.metadata[NOTE_KEY]["unnominated"].as_str().unwrap();
        assert!(why.contains("agent-claude"), "{why}");
    }

    /// The other side (review a470cb30 F3): a claim that DID end spends
    /// the nomination before it, whether the dock's red released it
    /// itself, or found the build waiting after a red gate had — the two
    /// returns share the `returned_for_red` key, so the dock's note
    /// replaces the record that named the ended run.
    #[tokio::test]
    async fn a_claim_that_ended_is_still_spent_under_a_dock_reds_note() {
        use boss_core::job::StepStatus;
        let nomination = hands_record("agent-claude", "2026-12-03T14:52:06Z");
        for (case, status, holder, red_gate) in [
            (
                "the dock red released it",
                StepStatus::Active,
                Some("agent-claude"),
                Json::Null,
            ),
            (
                "a red gate released it first",
                StepStatus::Ready,
                None,
                json!({"from_run": BUILDER, "at": "2026-12-12T08:00:00Z"}),
            ),
        ] {
            let mut md = json!({EDGE_KEY: BUILDER, "nomination_requested": nomination.clone()});
            if !red_gate.is_null() {
                md["returned_for_red"] = red_gate;
            }
            let (api, jobs) = real_door(status, holder, md).await;
            dock_red_returns(&api, &jobs, "2026-12-13T10:00:00Z").await;
            assert_eq!(build_now(&jobs).await.status, StepStatus::Ready, "{case}");
            fire(&api, verdict(REVIEWER, "changes", H1))
                .await
                .expect("returned");
            let s = build_now(&jobs).await;
            assert_eq!(
                s.assignee_id.as_deref(),
                Some("agent-codex"),
                "{case}: {}",
                s.metadata
            );
            assert_eq!(
                s.metadata["spent_nomination"]["record"], nomination,
                "{case}"
            );
        }
    }

    /// PURE, the date order of F3's fix: a nomination dated before a
    /// record of a claim that ended no longer stands, whichever of the
    /// reclaim handler's records it is; one dated after stands (a hand's
    /// nomination made since the release), and so does an undated one or
    /// one beside an undated release, as the jobs API reads them.
    #[test]
    fn a_nomination_stands_only_when_no_claim_ended_after_it() {
        let req = |at: Option<&str>| match at {
            Some(at) => json!({"assignee_id": "agent-claude", "at": at}),
            None => json!({"assignee_id": "agent-claude"}),
        };
        for key in boss_jobs::step_release::CLAIM_ENDED_RECORDS {
            let ended = json!({"from_run": BUILDER, "at": "2026-12-14T09:00:00+00:00"});
            let spent = json!({NOMINATION_KEY: req(Some("2026-12-03T14:52:06Z")),
                               key: ended.clone()});
            assert_eq!(standing(&spent), None, "{key}");
            let step = json!({"metadata": spent});
            assert!(spent_record(&step, false).is_some(), "{key}");
            assert_eq!(as_it_stands(&step, "agent-codex"), None, "{key}");
            let fresh = json!({NOMINATION_KEY: req(Some("2026-12-14T09:30:00Z")),
                               key: ended.clone()});
            assert_eq!(standing(&fresh), Some("agent-claude"), "{key}");
            let step = json!({"metadata": fresh});
            assert_eq!(spent_record(&step, false), None, "{key}");
            assert!(
                matches!(as_it_stands(&step, "agent-codex"), Some(Err(w)) if w.contains("agent-claude")),
                "{key}"
            );
            let undated = json!({NOMINATION_KEY: req(None), key: ended});
            assert_eq!(standing(&undated), Some("agent-claude"), "{key}");
            let undated_release = json!({NOMINATION_KEY: req(Some("2026-12-03T14:52:06Z")),
                                         key: {"from_run": "r"}});
            assert_eq!(standing(&undated_release), Some("agent-claude"), "{key}");
        }
    }

    /// Only a record that names the claim it released spends a nomination
    /// (backlog 36ff8331): the dock's red writes `released: null` on a
    /// build that was already waiting. A dated instant it carried over
    /// from the record it replaced still does, judged at that instant.
    #[test]
    fn a_record_that_released_no_claim_spends_nothing() {
        let on = |record: Json| {
            json!({NOMINATION_KEY: {"assignee_id": "agent-claude",
                                    "at": "2026-12-13T09:00:00Z"},
                   "returned_for_red": record})
        };
        let at = "2026-12-13T10:00:00+00:00";
        for (record, stands) in [
            (json!({"at": at}), true),
            (json!({"at": at, "released": null}), true),
            (json!({"at": at, "released": " ", "from_run": null}), true),
            (json!({"at": at, "released": "agent-claude"}), false),
            (json!({"at": at, "from_run": BUILDER}), false),
            (
                json!({"at": at, "released": null, "claim_ended_at": at}),
                false,
            ),
            (
                json!({"at": at, "claim_ended_at": "2026-12-13T08:00:00+00:00"}),
                true,
            ),
        ] {
            assert_eq!(standing(&on(record.clone())).is_some(), stands, "{record}");
        }
    }

    /// THE LIST IS HELD TO THE RULES (CLAUDE.md §9a; backlog 36ff8331).
    /// The reclaim handler writes its release under each rule's
    /// `evidence_key`, and a key this list lacks reads a spent nomination
    /// as standing (review a470cb30 F3). Both ways: a listed key neither a
    /// reclaim rule nor a handler writes any more is dead. The handlers'
    /// own keys are their constants, held to their doors by boss-testing's
    /// `every_door_that_hands_a_step_back_says_so_where_the_reader_looks`.
    #[test]
    fn every_record_a_reclaim_rule_writes_can_spend_a_nomination() {
        use crate::handlers::jobs_reclaim_abandoned_step::{
            CLOSED_EVIDENCE_KEY, DEFAULT_EVIDENCE_KEY, JobsReclaimAbandonedStep,
        };
        use boss_jobs::step_release::CLAIM_ENDED_RECORDS;
        let dir = boss_testing::dispatcher_rules_dir();
        let raw = boss_dispatcher::rules::registry::parse_raw_path(&dir)
            .unwrap_or_else(|e| panic!("parse {}: {e}", dir.display()));
        let reclaim = JobsReclaimAbandonedStep::new("").name();
        let mut written = std::collections::BTreeSet::new();
        for rule in &raw.rules {
            for step in rule.do_steps.iter().filter(|s| s.handler == reclaim) {
                // An arg is an expression source, so a literal is quoted.
                let arg = |k: &str| step.args.get(k).map(|v| v.trim_matches('"').to_string());
                let key = arg("evidence_key").unwrap_or_else(|| {
                    match arg("ended") {
                        Some(_) => CLOSED_EVIDENCE_KEY,
                        None => DEFAULT_EVIDENCE_KEY,
                    }
                    .to_string()
                });
                assert!(
                    CLAIM_ENDED_RECORDS.contains(&key.as_str()),
                    "rule {} records a claim's end under `{key}`, which CLAIM_ENDED_RECORDS \
                     lacks: a nomination that claim spent would read as standing",
                    rule.name
                );
                written.insert(key);
            }
        }
        written.extend(
            [
                crate::handlers::jobs_urgent_item_watch::RELEASE_KEY,
                crate::handlers::jobs_release_executor_refused::NOTE_KEY,
                NOTE_KEY,
            ]
            .map(str::to_string),
        );
        for key in CLAIM_ENDED_RECORDS {
            assert!(written.contains(key), "nothing writes `{key}`");
        }
    }
}
