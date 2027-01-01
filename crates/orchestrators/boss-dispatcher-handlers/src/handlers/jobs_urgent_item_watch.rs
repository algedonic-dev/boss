//! `jobs.urgent_item_watch` — an URGENT backlog item that is claimed
//! with nothing executing it is released, and one that runs for days
//! without converging asks for a finish line (backlog 9788e22d). One
//! nobody has set or reaffirmed inside its band's window lapses one band
//! down (design fe4a08fc).
//!
//! THE CASE. Measured 2026-10-18 at David's prompt ("it has taken weeks
//! now to actually fix these urgent issues"): of 263 urgent items
//! delivered in 45 days the median took 0.32 days and the p90 3.6, but
//! four open ones were 12 to 23 days old. Three had run many builder
//! runs and landed several cars each without closing (2710c8fc ~89
//! runs and 7 cars, b3071bf4 ~46 runs and 5 landed, e1943ef0 ~28 runs
//! and 2 landed), because nothing checkable said when they were done.
//! One (d4c0cd2d) sat claimed for twelve days with no car and no run.
//! Two rules sat beside the gap and neither covered it, each on
//! purpose: `agent-held-real-work-is-watched-hourly` leaves
//! `backlog-item` undeclared so ~200 standard builds do not alarm, and
//! `an-abandoned-step-is-reclaimed-when-its-run-died` frees a step only
//! when the run NAMED on it was recorded `died` — a claim that never
//! had a run, or whose run ended `refused`, is never freed.
//!
//! SCOPED BY PRIORITY, AND THE SCOPE IS THE RULE'S ARGS. `priorities`
//! names which items are read (the shipped rule: `critical`; an
//! old word is read as the band it migrates into, review 6108c1ac A4);
//! everything else is not read at all, so a standard build is never
//! released and never alarmed — the flat list the overdue alarm stands
//! apart from stays unshouted. The three bounds ride beside it as
//! registry data (`release_after_hours`, `rescope_after_days`,
//! `rescope_runs_over`), editable through `/api/dispatcher/rules` with
//! no deploy.
//!
//! HALF ONE — A CLAIM NOTHING EXECUTES IS RELEASED. The item's `build`
//! step is `active` on an id the agents registry names, NO agent-run
//! for the item is open, NO car naming it is in flight (open and not
//! landed — a run that ended `gated` waits on its train, honestly, and
//! is the commonest shape: 13 of 16 runless urgent claims measured
//! 2026-10-18), and nothing about the item, its runs or its cars has
//! moved for longer than `release_after_hours`. The step goes back to
//! `ready` and nobody's — the state a claim takes it from — through the
//! same two writes the death rule's reclaim uses (`release_patch`, then
//! `release_put`): the stale `agent_run` edge comes off, and the
//! evidence lands under [`RELEASE_KEY`] naming the claim it freed and
//! why. A claim stamps no instant, so the idle time is measured from
//! the newest movement the record holds; for a claim that never had a
//! run that is the item's own last step, which can make the release
//! early for a step claimed long after its triage. The bound is six
//! hours of nothing, so an executor that is working leaves a run moving
//! well inside it.
//!
//! HALF TWO — A LONG ONE ASKS FOR A FINISH LINE. An item open longer
//! than `rescope_after_days` that has landed at least one car, or that
//! carries more than `rescope_runs_over` agent runs gets one outstanding
//! request on the item itself (design 47c74967 D2). The request records
//! the measured counts and asks for checkable `finish_line` metadata.
//! A conditional merge protects an existing request or an answer
//! written while the watch was reading. Legacy request packets remain
//! excluded from the watch until their own retirement.
//!
//! LAST — AN URGENCY NOBODY RENEWS LAPSES (design fe4a08fc D4,
//! backlog 0e13e3b4). A band row may say how long a priority in it holds
//! (`expires_after_hours`; Critical's is 72). An item whose priority was
//! last set or reaffirmed longer ago than that, and that no car in flight
//! names, goes one band down through the priority door, guarded by the
//! priority and the record it was judged on, so a reaffirmation made
//! meanwhile wins. The band row is the only switch: the rule states no
//! second copy of the window. It runs last on an item, after a release or
//! a rescope request, because a lapsed item is no longer watched.
//! An alarm a machine filed does not lapse until a machine has read its
//! fault ended (D5): a fault that stands may fire once and never again.
//!
//! COUNTS ARE READ, NEVER TRUSTED. Runs and cars are read per item by
//! metadata containment (`metadata={"packet": <id>}`), and every row is
//! re-checked against the item: a server that ignored the filter
//! answers the unfiltered page, and counting it would alarm on every
//! item — so a row naming another packet refuses the tick by name.
//! Cars are read under `backlog_item` and `partial_item`; a car that
//! answers the item only through `also_answers` is seen IN FLIGHT (the
//! open-car read covers all three keys) but not counted as landed.

use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use boss_core::priority::Bands;
use boss_dispatcher::rules::expr::Value;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext, arg};
use boss_jobs::agents::automations::AUTOMATION_PREFIX;
use boss_jobs::conditional_metadata::{Command, Expected};
use boss_jobs::opened_by::OPENED_BY_KEY;
use boss_jobs::priority::PRIORITY_CHANGES_KEY;
use boss_jobs::rescope::{FINISH_LINE, REQUEST, finish_line_stated};
use chrono::{DateTime, Utc};
use serde_json::{Value as Json, json};

use super::common::{
    api_client, declared_band, empty_roster_refusal, get_json, in_declared_bands, jobs_where_slim,
    move_priority, row_or_refuse, rows_or_refuse, told_recovered, write_json,
};
use super::jobs_age_out_step::last_moved;
use super::jobs_agent_step_overdue::agent_identities;
use super::jobs_reclaim_abandoned_step::{release_patch, release_put};

/// The handler's registered name.
pub const HANDLER: &str = "jobs.urgent_item_watch";

/// The packet kind watched, and the one step of it a release frees.
const ITEM_KIND: &str = "backlog-item";
const BUILD: &str = "build";

/// The run kind and the key on it naming the packet it executes
/// (infra/platform/workflows/agent-run.toml: `packet`, written by
/// `boss dispatch`).
const RUN_KIND: &str = "agent-run";
const RUN_PACKET: &str = "packet";

/// The car kind.
const CAR_KIND: &str = "ship-a-change";

/// The run edge `boss dispatch` writes on the step it claims
/// (dd6d44b7); a release clears it, as the reclaim does.
const LINK: &str = "agent_run";

/// Where a release's evidence lands on the freed step — not the death
/// rule's `reclaimed` and not the hand verb's `released`, so a reader
/// can tell which door freed it. One definition, in boss-jobs, because
/// the reader of "is this nomination used" reads it (backlog 6b33e3d6).
pub const RELEASE_KEY: &str = boss_jobs::step_release::RELEASED_UNRUN;

/// The item named by a legacy RESCOPE packet. Such packets cannot
/// themselves accumulate requests while awaiting migration.
const LEGACY_ITEM_KEY: &str = "rescope_item";

/// The key the schedule runner writes the firing instant under, on
/// every sub-day tick (`schedule_runner::tick`).
const TICK_AT: &str = "_at";

/// The rule's declaration: which priorities are read, and the three
/// bounds.
#[derive(Debug, Clone, PartialEq)]
pub struct Bounds {
    pub priorities: BTreeSet<String>,
    pub release_after_hours: i64,
    pub rescope_after_days: i64,
    pub rescope_runs_over: i64,
}

/// Parse the rule's args. Every one is required — a bound left out is a
/// half of the watch that is not running — and a malformed one refuses
/// by name rather than vanishing.
pub fn bounds(args: &[(String, Value)]) -> Result<Bounds, String> {
    let count = |name: &str| match arg(args, name) {
        Some(Value::Int(n)) if *n > 0 => Ok(*n),
        Some(other) => Err(format!(
            "`{name}` must be a positive whole number, got a {} ({other:?})",
            other.kind()
        )),
        None => Err(format!(
            "`{name}` is not declared on the rule — every bound is the rule's to state"
        )),
    };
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
             absorbs — it would match no item"
        ));
    }
    Ok(Bounds {
        priorities,
        release_after_hours: count("release_after_hours")?,
        rescope_after_days: count("rescope_after_days")?,
        rescope_runs_over: count("rescope_runs_over")?,
    })
}

/// Watch the declared priorities, excluding legacy RESCOPE packets. The
/// item's priority is read as served, word or number (design 67f17da0
/// D3), and matched by the BAND its number falls in, so a Critical item
/// typed 750 is watched like an urgent one (review 6108c1ac A4).
fn watched(item: &Json, b: &Bounds) -> bool {
    in_declared_bands(&item["priority"], &b.priorities)
        && item["metadata"].get(LEGACY_ITEM_KEY).is_none()
}

fn text<'a>(v: &'a Json, k: &str) -> &'a str {
    v.get(k).and_then(Json::as_str).unwrap_or("")
}

fn build_step(item: &Json) -> Option<&Json> {
    item.get("steps")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .find(|s| text(s, "spec_slug") == BUILD)
}

/// The item's `build` step, when it is CLAIMED by an agent.
fn agent_claim<'a>(item: &'a Json, agents: &BTreeSet<String>) -> Option<&'a Json> {
    build_step(item)
        .filter(|s| text(s, "status") == "active" && agents.contains(text(s, "assignee_id")))
}

fn opened(item: &Json) -> Option<DateTime<Utc>> {
    [item.pointer("/metadata/opened_at"), item.get("opened_at")]
        .into_iter()
        .flatten()
        .filter_map(Json::as_str)
        .find_map(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|t| t.with_timezone(&Utc))
}

fn hours(from: DateTime<Utc>, to: DateTime<Utc>) -> f64 {
    (to - from).num_seconds() as f64 / 3600.0
}

/// Past the age bound with no answer or outstanding request.
fn aged(item: &Json, b: &Bounds, now: DateTime<Utc>) -> bool {
    !finish_line_stated(item["metadata"].get(FINISH_LINE))
        && item["metadata"].get(REQUEST).is_none_or(Json::is_null)
        && opened(item).is_some_and(|t| hours(t, now) > (b.rescope_after_days * 24) as f64)
}

/// The car keys that name an item. `also_answers` is a list, the
/// other two one id each (`boss_jobs::car`).
fn names_item(car: &Json, item: &str) -> bool {
    let md = car.get("metadata");
    [boss_jobs::car::BACKLOG_ITEM, boss_jobs::car::PARTIAL_ITEM]
        .iter()
        .any(|k| md.and_then(|m| m.get(*k)).and_then(Json::as_str) == Some(item))
        || md
            .and_then(|m| m.get(boss_jobs::car::ALSO_ANSWERS))
            .and_then(Json::as_array)
            .is_some_and(|ids| ids.iter().any(|v| v.as_str() == Some(item)))
}

/// Every item an OPEN car that has not landed names — the cars still
/// in flight. A landed car stays open in the shed for its proof and
/// review, and is not executing anything for the item.
pub fn in_flight(open_cars: &[Json]) -> BTreeSet<String> {
    let md_ids = |car: &Json| -> Vec<String> {
        let md = car.get("metadata");
        let single = [boss_jobs::car::BACKLOG_ITEM, boss_jobs::car::PARTIAL_ITEM]
            .into_iter()
            .filter_map(|k| md.and_then(|m| m.get(k)).and_then(Json::as_str));
        let listed = md
            .and_then(|m| m.get(boss_jobs::car::ALSO_ANSWERS))
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
            .filter_map(Json::as_str);
        single.chain(listed).map(str::to_string).collect()
    };
    open_cars
        .iter()
        .filter(|c| text(c, "status") == "open" && !boss_jobs::car::is_landed(c))
        .flat_map(md_ids)
        .filter(|id| !id.is_empty())
        .collect()
}

/// `metadata={"<key>":"<id>"}` percent-encoded for a list query — the
/// containment door (`crate::metadata_containment` in boss-jobs). The
/// id is a packet id; anything outside `[A-Za-z0-9-]` is refused rather
/// than encoded, because nothing else is one.
fn containment(key: &str, id: &str) -> Result<String, HandlerError> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(HandlerError::Downstream(format!(
            "the open backlog listed a packet whose id {id:?} is not a packet id"
        )));
    }
    Ok(format!("metadata=%7B%22{key}%22%3A%22{id}%22%7D"))
}

/// One claim the record says nothing is executing, past the bound.
#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    pub item: String,
    pub step_id: String,
    pub assignee: String,
    pub since: DateTime<Utc>,
    pub idle_hours: f64,
    pub bound_hours: i64,
}

/// One item past its age bound that has not converged.
#[derive(Debug, Clone, PartialEq)]
pub struct Rescope {
    pub item: String,
    pub age_days: f64,
    pub runs: usize,
    pub landed_cars: usize,
}

/// What the record holds about one item's executions: its agent runs
/// and the cars that name it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct History {
    pub runs: usize,
    pub open_runs: usize,
    pub run_ids: BTreeSet<String>,
    pub landed_cars: usize,
    /// The newest movement across every run and car — a step completed,
    /// a packet closed, a packet opened.
    pub last_moved: Option<DateTime<Utc>>,
}

/// Fold one item's run rows and car rows into its [`History`].
///
/// Every row is re-checked against the item — a run must name it as its
/// `packet`, a car under one of its item keys — and one that does not
/// is an error naming the row: the containment filter was not applied,
/// and the page in hand is somebody else's. A car read under two keys
/// can return one car twice; it is counted once.
pub fn history(item: &str, runs: &[Json], cars: &[Json]) -> Result<History, String> {
    let mut h = History::default();
    for run in runs {
        let packet = run
            .pointer(&format!("/metadata/{RUN_PACKET}"))
            .and_then(Json::as_str)
            .unwrap_or("");
        if packet != item {
            return Err(format!(
                "the agent-run read for item {item} answered run {} of packet {packet:?} — the \
                 metadata filter was not applied, and counting the page would judge every item \
                 by another's runs",
                text(run, "id")
            ));
        }
        if h.run_ids.insert(text(run, "id").to_string()) {
            h.runs += 1;
            if text(run, "status") == "open" {
                h.open_runs += 1;
            }
            h.last_moved = h.last_moved.max(last_moved(run, Some("closed_at")));
        }
    }
    let mut seen = BTreeSet::new();
    for car in cars {
        if !names_item(car, item) {
            return Err(format!(
                "the car read for item {item} answered car {} that names another item — the \
                 metadata filter was not applied",
                text(car, "id")
            ));
        }
        if seen.insert(text(car, "id").to_string()) {
            if boss_jobs::car::is_landed(car) {
                h.landed_cars += 1;
            }
            h.last_moved = h.last_moved.max(last_moved(car, Some("closed_at")));
        }
    }
    Ok(h)
}

/// The release one item is due, if any. Pure. `in_flight` is every item
/// an open, unlanded car names ([`in_flight`]).
pub fn release_due(
    item: &Json,
    h: &History,
    agents: &BTreeSet<String>,
    in_flight: &BTreeSet<String>,
    b: &Bounds,
    now: DateTime<Utc>,
) -> Option<Release> {
    let id = text(item, "id");
    let step = agent_claim(item, agents)?;
    if h.open_runs > 0 || in_flight.contains(id) {
        return None;
    }
    let since = last_moved(item, None).max(h.last_moved)?;
    let idle_hours = hours(since, now);
    if idle_hours <= b.release_after_hours as f64 {
        return None;
    }
    Some(Release {
        item: id.to_string(),
        step_id: text(step, "id").to_string(),
        assignee: text(step, "assignee_id").to_string(),
        since,
        idle_hours: (idle_hours * 10.0).round() / 10.0,
        bound_hours: b.release_after_hours,
    })
}

/// A request is due past the age bound with no answer or outstanding
/// request, and either a landed car or more runs than the bound.
pub fn rescope_due(item: &Json, h: &History, b: &Bounds, now: DateTime<Utc>) -> Option<Rescope> {
    if !aged(item, b, now) {
        return None;
    }
    if h.landed_cars == 0 && h.runs as i64 <= b.rescope_runs_over {
        return None;
    }
    let opened = opened(item)?;
    Some(Rescope {
        item: text(item, "id").to_string(),
        age_days: (hours(opened, now) / 24.0 * 10.0).round() / 10.0,
        runs: h.runs,
        landed_cars: h.landed_cars,
    })
}

/// One priority that has outlived its band's window.
#[derive(Debug, Clone, PartialEq)]
pub struct Lapse {
    pub to: u16,
    pub why: String,
}

/// Did a machine file this item, with no machine having read its fault
/// ended since? The signer is the jobs API's own stamp. A filer that never
/// reads an ending leaves its alarm to a person to lower or close: silence
/// is not an ending.
fn fault_stands(item: &Json) -> bool {
    text(&item["metadata"], OPENED_BY_KEY).starts_with(AUTOMATION_PREFIX) && !told_recovered(item)
}

/// The lapse one item is due, if any. Pure. `in_flight` is every item an
/// open, unlanded car names ([`in_flight`]): its finish is moving.
pub fn lapse_due(
    item: &Json,
    in_flight: &BTreeSet<String>,
    bands: &Bands,
    now: DateTime<Utc>,
    rule: &str,
) -> Option<Lapse> {
    if in_flight.contains(text(item, "id")) || fault_stands(item) {
        return None;
    }
    let number = boss_core::priority::on_wire(&item["priority"])?.number();
    let band = bands.band_of(number).ok()?;
    let window = band.expires_after_hours?;
    let below = bands.below(band)?;
    let since = boss_jobs::priority::last_set(&item["metadata"], opened(item))?;
    let age = hours(since, now);
    (age > f64::from(window)).then(|| Lapse {
        to: below.default,
        why: format!(
            "{rule}: {} lapsed to {}. It was last set or reaffirmed {:.0}h ago, at {}, past the \
             {window}h the band holds, and no car is in flight. Set it to {} again with a reason \
             if it still belongs there.",
            band.label,
            below.label,
            age.floor(),
            since.to_rfc3339(),
            band.name,
        ),
    })
}

pub struct JobsUrgentItemWatch {
    client: boss_core::machine_token::Client,
    jobs_base: String,
}

impl JobsUrgentItemWatch {
    pub fn new(jobs_base: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            client: api_client(),
            jobs_base: jobs_base.into(),
        })
    }

    fn base(&self) -> &str {
        self.jobs_base.trim_end_matches('/')
    }

    /// One item's runs and the cars that name it, by containment.
    async fn read_history(&self, item: &str, rule: &str) -> Result<History, HandlerError> {
        let runs = jobs_where_slim(
            &self.client,
            self.base(),
            &format!("kind={RUN_KIND}&{}", containment(RUN_PACKET, item)?),
            rule,
        )
        .await?;
        let mut cars = Vec::new();
        for key in [boss_jobs::car::BACKLOG_ITEM, boss_jobs::car::PARTIAL_ITEM] {
            cars.extend(
                jobs_where_slim(
                    &self.client,
                    self.base(),
                    &format!("kind={CAR_KIND}&{}", containment(key, item)?),
                    rule,
                )
                .await?,
            );
        }
        history(item, &runs, &cars).map_err(HandlerError::Downstream)
    }

    async fn request_rescope(
        &self,
        r: &Rescope,
        b: &Bounds,
        now: DateTime<Utc>,
        rule: &str,
    ) -> Result<bool, HandlerError> {
        let path = format!("/api/jobs/{}", r.item);
        let url = format!("{}{path}", self.base());
        let row = get_json(&self.client, &url, rule).await?;
        let row = row_or_refuse(row, &format!("GET {path}")).map_err(HandlerError::Downstream)?;
        if text(&row, "id") != r.item {
            return Err(HandlerError::Downstream(format!(
                "GET {path} answered a different item {}",
                text(&row, "id")
            )));
        }
        if text(&row, "status") != "open" || !watched(&row, b) || !aged(&row, b, now) {
            return Ok(false);
        }

        let expected = [FINISH_LINE, REQUEST]
            .into_iter()
            .map(|key| {
                let value = row["metadata"].get(key);
                (
                    key.to_owned(),
                    Expected {
                        present: value.is_some(),
                        value: value.cloned().unwrap_or(Json::Null),
                    },
                )
            })
            .collect();
        let patch = serde_json::Map::from_iter([(
            REQUEST.into(),
            json!({
                "at": now.to_rfc3339(),
                "rule": rule,
                "runs": r.runs,
                "cars_landed": r.landed_cars,
                "age_days": r.age_days,
                "ask": "Write this item's finish_line as an observable outcome, such as a passing test, a probe result, or a count that reaches zero. Narrow or split the remaining work if needed.",
            }),
        )]);
        let command = Command {
            contract_version: 1,
            idempotency_key: uuid::Uuid::new_v4(),
            expected,
            patch,
            immutable_keys: Vec::new(),
            expected_step: None,
            guarded_keys: Vec::new(),
        };
        write_json(
            &self.client,
            reqwest::Method::POST,
            &format!("{url}/metadata/conditional"),
            &json!(command),
            rule,
        )
        .await?;
        Ok(true)
    }

    /// Free one claim: re-read the item whole (the listing was slim),
    /// confirm the claim is the one judged, then the edge off and the
    /// evidence on through the merge door, then the status and assignee
    /// alone — the reclaim's two writes, in the reclaim's order
    /// (ce3a4b16).
    async fn release(
        &self,
        r: &Release,
        h: &History,
        priority: &str,
        now: DateTime<Utc>,
        rule: &str,
    ) -> Result<bool, HandlerError> {
        let row = get_json(
            &self.client,
            &format!("{}/api/jobs/{}", self.base(), r.item),
            rule,
        )
        .await?;
        let row = row_or_refuse(row, &format!("GET /api/jobs/{}", r.item))
            .map_err(HandlerError::Downstream)?;
        let Some(step) = build_step(&row).filter(|s| {
            text(s, "id") == r.step_id
                && text(s, "status") == "active"
                && text(s, "assignee_id") == r.assignee
        }) else {
            tracing::info!(rule, item = %r.item, "{HANDLER}: the claim moved since the listing; left");
            return Ok(false);
        };
        let edge = step
            .pointer(&format!("/metadata/{LINK}"))
            .and_then(Json::as_str)
            .filter(|s| !s.is_empty());
        // An edge naming a run this item's history does not hold is a
        // claim this handler cannot judge — a run of some other packet,
        // or a read that missed one. Left, and said.
        if let Some(e) = edge
            && !h.run_ids.contains(e)
        {
            tracing::warn!(
                rule,
                item = %r.item,
                run = e,
                "{HANDLER}: the claim names a run this item's agent-run read does not hold; left"
            );
            return Ok(false);
        }
        let evidence = json!({
            "from_assignee": r.assignee,
            "from_run": edge,
            "runs": h.runs,
            "idle_since": r.since.to_rfc3339(),
            "idle_hours": r.idle_hours,
            "after_hours": r.bound_hours,
            "why": format!(
                "claimed by {} with no open agent-run and no car in flight, and nothing about \
                 the item, its runs or its cars has moved for {}h — past the {}h this rule \
                 declares for a {priority} item. A claim nothing executes holds the item out \
                 of every queue (backlog 9788e22d); it is back at `ready`, nobody's, for the \
                 next dispatch.",
                r.assignee, r.idle_hours, r.bound_hours
            ),
            "at": now.to_rfc3339(),
            "rule": rule,
        });
        let url = format!("{}/api/jobs/{}/steps/{}", self.base(), r.item, r.step_id);
        write_json(
            &self.client,
            reqwest::Method::PATCH,
            &format!("{url}/metadata"),
            &release_patch(LINK, RELEASE_KEY, evidence),
            rule,
        )
        .await?;
        write_json(
            &self.client,
            reqwest::Method::PUT,
            &url,
            &release_put(),
            rule,
        )
        .await?;
        Ok(true)
    }
}

#[async_trait]
impl Handler for JobsUrgentItemWatch {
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
                 or narrowed registry — judging it would read every claim as a person's",
            ));
        }

        let items: Vec<Json> = jobs_where_slim(
            &self.client,
            self.base(),
            &format!("kind={ITEM_KIND}&status=open"),
            rule,
        )
        .await?
        .into_iter()
        .filter(|it| watched(it, &b))
        .collect();
        let flying = in_flight(
            &jobs_where_slim(
                &self.client,
                self.base(),
                &format!("kind={CAR_KIND}&status=open"),
                rule,
            )
            .await?,
        );
        let bands = boss_core::priority::bands()
            .map_err(|e| HandlerError::Permanent(format!("the priority bands: {e}")))?;
        let (mut released, mut requested, mut lapsed) = (0usize, 0usize, 0usize);
        for item in &items {
            let id = text(item, "id");
            let claimed = agent_claim(item, &agents).is_some() && !flying.contains(id);
            let long = aged(item, &b, now);
            if claimed || long {
                let h = self.read_history(id, rule).await?;
                if claimed
                    && let Some(r) = release_due(item, &h, &agents, &flying, &b, now)
                    && self
                        .release(
                            &r,
                            &h,
                            &boss_core::priority::spelt(&item["priority"]).unwrap_or_default(),
                            now,
                            rule,
                        )
                        .await?
                {
                    released += 1;
                }
                if long
                    && let Some(r) = rescope_due(item, &h, &b, now)
                    && self.request_rescope(&r, &b, now, rule).await?
                {
                    requested += 1;
                }
            }
            if let Some(lapse) = lapse_due(item, &flying, bands, now, rule) {
                let body = json!({
                    "priority": lapse.to,
                    "why": lapse.why,
                    "expected": {
                        "priority": item["priority"],
                        "metadata": {PRIORITY_CHANGES_KEY: item["metadata"][PRIORITY_CHANGES_KEY]},
                    },
                });
                if move_priority(&self.client, self.base(), id, &body, rule).await? {
                    lapsed += 1;
                }
            }
        }
        tracing::info!(
            rule,
            watched = items.len(),
            released,
            requested,
            lapsed,
            "{HANDLER}: read the {} item(s) of priority {:?}",
            items.len(),
            b.priorities
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::listing_stub;
    use super::*;

    const NOW: &str = "2026-10-18T18:00:00+00:00";
    const ITEM: &str = "item-1";

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn ctx() -> InvocationContext {
        InvocationContext {
            event_timestamp: None,
            rule_name: "an-urgent-item-is-released-when-unrun-and-rescoped-when-long".into(),
            triggering_event_id: format!("clock-tick:{NOW}"),
            triggering_topic: "clock.tick".into(),
            event_payload: json!({"_day": "2026-10-18", "_at": NOW}),
        }
    }

    fn args() -> Vec<(String, Value)> {
        vec![
            (
                "priorities".to_string(),
                Value::String("urgent,emergency".into()),
            ),
            ("release_after_hours".to_string(), Value::Int(6)),
            ("rescope_after_days".to_string(), Value::Int(3)),
            ("rescope_runs_over".to_string(), Value::Int(10)),
        ]
    }

    fn b() -> Bounds {
        bounds(&args()).unwrap()
    }

    fn agents() -> BTreeSet<String> {
        agent_identities(&[json!({"id": "agent-claude-b", "aliases": ["claude-b@algedonic.dev"]})])
    }

    /// A backlog item, triaged to build at `opened_at`, its `build` step
    /// in `build_status` on `assignee`, at `priority`.
    fn item(priority: &str, opened_at: &str, build_status: &str, assignee: &str) -> Json {
        json!({
            "id": ITEM, "kind": "backlog-item", "status": "open", "priority": priority,
            "title": "An item that will not converge",
            "metadata": {"opened_at": opened_at},
            "steps": [
                {"id": format!("{ITEM}-triage"), "spec_slug": "triage", "status": "completed",
                 "completed_at": opened_at},
                {"id": format!("{ITEM}-build"), "spec_slug": "build", "status": build_status,
                 "assignee_id": assignee},
            ],
        })
    }

    /// An agent-run of the item, closed at `closed_at` with `result`, or
    /// open when `closed_at` is `None`.
    fn run(id: &str, opened_at: &str, closed_at: Option<&str>, result: &str) -> Json {
        let building = match closed_at {
            Some(t) => json!({"id": format!("{id}-building"), "spec_slug": "building",
                              "status": "completed", "completed_at": t}),
            None => json!({"id": format!("{id}-building"), "spec_slug": "building",
                           "status": "active"}),
        };
        json!({
            "id": id, "kind": "agent-run",
            "status": if closed_at.is_some() { "closed" } else { "open" },
            "metadata": {"packet": ITEM, "step": "build", "agent": "agent-claude-b",
                         "opened_at": opened_at, "outcome": result},
            "steps": [building],
        })
    }

    /// A car naming the item under `key`, landed or not, open or not.
    fn car(id: &str, key: &str, status: &str, merged: bool) -> Json {
        json!({
            "id": id, "kind": "ship-a-change", "status": status,
            "metadata": {key: ITEM, "branch": format!("fix/{id}"), "opened_at": "2026-10-10T00:00:00Z",
                         "merged": if merged { "true" } else { "false" }},
            "steps": [],
        })
    }

    fn listing(rows: Vec<Json>) -> Json {
        let n = rows.len();
        json!({"data": rows, "total": n})
    }

    /// `metadata={"<key>":"<ITEM>"}`, encoded as the handler sends it.
    fn contains(kind: &str, key: &str) -> &'static str {
        Box::leak(
            format!("/api/jobs?kind={kind}&metadata=%7B%22{key}%22%3A%22{ITEM}%22%7D")
                .into_boxed_str(),
        )
    }

    // -- the declaration -------------------------------------------------

    /// Readers first (design 67f17da0 D3, 2026-12-08): an item served
    /// with its priority as the NUMBER is watched exactly as when served
    /// the stored word. As a string read, `800` matched no declared
    /// priority and the watch stopped seeing every urgent item.
    #[test]
    fn a_served_priority_number_is_watched_as_its_word() {
        let served = |p: Json| {
            let mut it = item("urgent", NOW, "active", "agent-claude-b");
            it["priority"] = p;
            watched(&it, &b())
        };
        assert!(served(json!("urgent")));
        assert!(served(json!(800)));
        assert!(served(json!(900)));
        assert!(!served(json!(200)));
        assert!(!served(json!(650)));
        assert!(!served(Json::Null));
    }

    /// The declaration names a BAND (backlog 9ca42fe5, design 67f17da0
    /// D3; review 6108c1ac A4, 2026-12-17): `urgent,emergency` is the
    /// Critical band they both migrate to, so a packet typed anywhere in
    /// it — 750, 850 — is watched like 800 and 900. Matched as words, a
    /// Critical packet the door had stored at 750 was never read, and an
    /// urgent item claimed with nothing executing it sat unreleased.
    /// The band's own name declares the same scope.
    #[test]
    fn a_priority_anywhere_in_the_critical_band_is_watched() {
        let watched_under = |declared: &str, p: Json| {
            let mut a = args();
            a[0].1 = Value::String(declared.into());
            let mut it = item("urgent", NOW, "active", "agent-claude-b");
            it["priority"] = p;
            watched(&it, &bounds(&a).expect("the declaration reads"))
        };
        for declared in ["urgent,emergency", "critical"] {
            for p in [json!(700), json!(750), json!(850), json!(1000)] {
                assert!(watched_under(declared, p.clone()), "{declared}: {p}");
            }
            for p in [json!(699), json!(500), json!(200), json!("standard")] {
                assert!(!watched_under(declared, p.clone()), "{declared}: {p}");
            }
        }
    }

    #[test]
    fn the_declaration_is_a_priority_scope_and_three_positive_bounds() {
        let ok = b();
        assert_eq!(
            ok.priorities,
            BTreeSet::from(["emergency".to_string(), "urgent".to_string()])
        );
        assert_eq!(
            (
                ok.release_after_hours,
                ok.rescope_after_days,
                ok.rescope_runs_over
            ),
            (6, 3, 10)
        );
        for (i, name) in [
            "release_after_hours",
            "rescope_after_days",
            "rescope_runs_over",
        ]
        .iter()
        .enumerate()
        {
            for bad in [Value::Int(0), Value::Int(-1), Value::String("6".into())] {
                let mut a = args();
                a[i + 1].1 = bad.clone();
                let err = bounds(&a).unwrap_err();
                assert!(err.contains(name), "{bad:?}: {err}");
            }
            let missing: Vec<_> = args().into_iter().filter(|(k, _)| k != name).collect();
            assert!(bounds(&missing).unwrap_err().contains(name));
        }
        for bad in ["", " , ", "urgnet"] {
            let mut a = args();
            a[0].1 = Value::String(bad.into());
            assert!(
                bounds(&a).unwrap_err().contains("priorities"),
                "{bad:?} names no priority the watch can read"
            );
        }
    }

    // -- half one: the release -------------------------------------------

    /// THE CASE d4c0cd2d: claimed, its one run refused eight hours ago,
    /// no car — the claim is released, and the step records which claim
    /// it freed and why.
    #[test]
    fn a_claim_with_no_open_run_and_no_car_past_the_bound_is_due_a_release() {
        let it = item("urgent", "2026-10-06T08:54:00Z", "active", "agent-claude-b");
        let h = history(
            ITEM,
            &[run(
                "r1",
                "2026-10-18T09:00:00Z",
                Some("2026-10-18T10:00:00Z"),
                "refused",
            )],
            &[],
        )
        .unwrap();
        let r = release_due(&it, &h, &agents(), &BTreeSet::new(), &b(), at(NOW)).unwrap();
        assert_eq!(r.step_id, "item-1-build");
        assert_eq!(r.assignee, "agent-claude-b");
        assert_eq!(
            r.since,
            at("2026-10-18T10:00:00Z"),
            "the run's end, not the triage"
        );
        assert_eq!(r.idle_hours, 8.0);
    }

    /// A live claim is untouched: an open run, a car in flight, a run
    /// that ended inside the bound, a step on a person, a step not
    /// claimed.
    #[test]
    fn a_live_claim_is_never_due_a_release() {
        let it = |status: &str, who: &str| item("urgent", "2026-10-06T08:54:00Z", status, who);
        let ended = |t: &str| {
            history(
                ITEM,
                &[run("r1", "2026-10-18T09:00:00Z", Some(t), "gated")],
                &[],
            )
            .unwrap()
        };
        let open = history(ITEM, &[run("r2", "2026-10-18T09:00:00Z", None, "")], &[]).unwrap();
        let none = BTreeSet::new();
        let flying = BTreeSet::from([ITEM.to_string()]);
        let cases = [
            ("an open run", it("active", "agent-claude-b"), open, &none),
            (
                "a car in flight",
                it("active", "agent-claude-b"),
                ended("2026-10-17T00:00:00Z"),
                &flying,
            ),
            (
                "a run that ended inside the bound",
                it("active", "agent-claude-b"),
                ended("2026-10-18T14:00:00Z"),
                &none,
            ),
            (
                "a step on a person",
                it("active", "emp-david"),
                ended("2026-10-17T00:00:00Z"),
                &none,
            ),
            (
                "a step nobody claimed",
                it("ready", "agent-claude-b"),
                ended("2026-10-17T00:00:00Z"),
                &none,
            ),
        ];
        for (why, it, h, flight) in cases {
            assert_eq!(
                release_due(&it, &h, &agents(), flight, &b(), at(NOW)),
                None,
                "{why}"
            );
        }
    }

    // -- half two: the rescope -------------------------------------------

    #[test]
    fn a_long_item_with_a_landed_car_or_many_runs_is_due_a_rescope() {
        let it = item("urgent", "2026-09-28T00:30:00Z", "ready", "agent-claude");
        let runs = |n: usize| -> Vec<Json> {
            (0..n)
                .map(|i| {
                    run(
                        &format!("r{i}"),
                        "2026-10-01T00:00:00Z",
                        Some("2026-10-01T01:00:00Z"),
                        "gated",
                    )
                })
                .collect()
        };
        let landed = [car("c1", "partial_item", "closed", true)];
        let r = rescope_due(
            &it,
            &history(ITEM, &runs(2), &landed).unwrap(),
            &b(),
            at(NOW),
        )
        .expect("a landed car past three days");
        assert_eq!((r.runs, r.landed_cars), (2, 1));
        assert!(r.age_days > 20.0, "{r:?}");
        assert!(
            rescope_due(&it, &history(ITEM, &runs(11), &[]).unwrap(), &b(), at(NOW)).is_some(),
            "eleven runs is more than ten"
        );
        assert!(
            rescope_due(&it, &history(ITEM, &runs(10), &[]).unwrap(), &b(), at(NOW)).is_none(),
            "ten runs is not MORE than ten"
        );
        let young = item("urgent", "2026-10-17T00:00:00Z", "ready", "agent-claude");
        assert!(
            rescope_due(
                &young,
                &history(ITEM, &runs(30), &landed).unwrap(),
                &b(),
                at(NOW)
            )
            .is_none(),
            "inside three days nothing is asked"
        );
        let mut stated = it.clone();
        stated["metadata"][FINISH_LINE] = json!("the gate refuses X, pinned by test Y");
        assert!(
            rescope_due(
                &stated,
                &history(ITEM, &runs(30), &landed).unwrap(),
                &b(),
                at(NOW)
            )
            .is_none(),
            "an item that states its finish line has answered the alarm"
        );
    }

    /// A row the containment read should not have answered is a server
    /// that ignored the filter — refused, never counted.
    #[test]
    fn a_row_naming_another_packet_is_refused_not_counted() {
        let mut stray = run("r9", "2026-10-01T00:00:00Z", None, "");
        stray["metadata"]["packet"] = json!("someone-else");
        assert!(
            history(ITEM, &[stray], &[])
                .unwrap_err()
                .contains("someone-else")
        );
        let stray_car = json!({"id": "c9", "status": "open", "metadata": {"backlog_item": "x"}});
        assert!(history(ITEM, &[], &[stray_car]).unwrap_err().contains("c9"));
    }

    // -- end to end, against the stub jobs API ---------------------------

    const AGENTS: &str = "/api/agents";
    const ITEMS: &str = "/api/jobs?kind=backlog-item&status=open";
    const CARS_OPEN: &str = "/api/jobs?kind=ship-a-change&status=open";

    fn handler(stub: &listing_stub::Stub) -> Arc<JobsUrgentItemWatch> {
        JobsUrgentItemWatch::new(stub.base.clone())
    }

    fn agents_listing() -> Json {
        listing(vec![
            json!({"id": "agent-claude-b", "aliases": ["claude-b@algedonic.dev"]}),
        ])
    }

    /// The full row the release re-reads before it writes: the slim
    /// listing carries no step metadata, and the edge is there.
    fn full(mut it: Json, edge: Option<&str>) -> Json {
        if let Some(e) = edge {
            it["steps"][1]["metadata"] = json!({"agent_run": e, "agent_model": "opus-5-5"});
        }
        it
    }

    async fn serve(
        items: Vec<Json>,
        runs: Vec<Json>,
        cars: Vec<Json>,
        open_cars: Vec<Json>,
        full_row: Json,
    ) -> listing_stub::Stub {
        listing_stub::serve(vec![
            (AGENTS, agents_listing()),
            (contains("agent-run", "packet"), listing(runs)),
            (contains("ship-a-change", "backlog_item"), listing(cars)),
            (contains("ship-a-change", "partial_item"), listing(vec![])),
            (CARS_OPEN, listing(open_cars)),
            (ITEMS, listing(items)),
            ("/api/jobs/item-1", full_row),
        ])
        .await
    }

    /// PINNED: released claim. The edge comes off and the evidence lands
    /// through the merge door FIRST, then the status and assignee alone.
    #[tokio::test]
    async fn a_released_claim_is_put_back_ready_and_says_what_it_freed() {
        let it = item("urgent", "2026-10-06T08:54:00Z", "active", "agent-claude-b");
        let stub = serve(
            vec![it.clone()],
            vec![run(
                "r1",
                "2026-10-18T09:00:00Z",
                Some("2026-10-18T10:00:00Z"),
                "refused",
            )],
            vec![],
            vec![],
            full(it, Some("r1")),
        )
        .await;
        handler(&stub).invoke(&args(), &ctx()).await.unwrap();
        let sent = stub.sent();
        // Twelve days urgent, so it also lapses: after the release, which
        // a lapsed item would no longer be read for.
        assert_eq!(sent.len(), 3, "{sent:?}");
        assert_eq!(sent[2].0, "PUT /api/jobs/item-1/priority");
        assert_eq!(
            sent[0].0,
            "PATCH /api/jobs/item-1/steps/item-1-build/metadata"
        );
        let m = &sent[0].1;
        assert_eq!(m["agent_run"], Json::Null, "the stale edge comes off");
        let ev = &m[RELEASE_KEY];
        assert_eq!(ev["from_assignee"], "agent-claude-b");
        assert_eq!(ev["from_run"], "r1");
        assert_eq!(ev["idle_hours"], 8.0);
        assert_eq!(ev["after_hours"], 6);
        assert!(ev["why"].as_str().unwrap().contains("no open agent-run"));
        // The record as written uses the nomination that claim ran on,
        // with its run named or, for a claim that never had one, not.
        for from_run in [json!("r1"), Json::Null] {
            let mut ev = ev.clone();
            ev["from_run"] = from_run;
            assert_eq!(
                boss_jobs::step_release::claim_ended_at(&ev),
                ev["at"].as_str()
            );
            assert!(ev["at"].is_string(), "{ev}");
        }
        assert_eq!(sent[1].0, "PUT /api/jobs/item-1/steps/item-1-build");
        assert_eq!(sent[1].1, json!({"status": "ready", "assignee_id": null}));
    }

    /// PINNED: untouched live claim — a run still open, and a car in
    /// flight after a gated run.
    #[tokio::test]
    async fn a_live_claim_is_untouched() {
        let it = item("urgent", "2026-10-16T08:54:00Z", "active", "agent-claude-b");
        let stub = serve(
            vec![it.clone()],
            vec![run("r1", "2026-10-16T09:00:00Z", None, "")],
            vec![],
            vec![],
            full(it.clone(), Some("r1")),
        )
        .await;
        handler(&stub).invoke(&args(), &ctx()).await.unwrap();
        assert!(stub.writes().is_empty(), "open run: {:?}", stub.writes());

        let in_flight = car("c1", "backlog_item", "open", false);
        let stub = serve(
            vec![it.clone()],
            vec![run(
                "r1",
                "2026-10-16T09:00:00Z",
                Some("2026-10-16T10:00:00Z"),
                "gated",
            )],
            vec![in_flight.clone()],
            vec![in_flight],
            full(it, Some("r1")),
        )
        .await;
        handler(&stub).invoke(&args(), &ctx()).await.unwrap();
        assert!(
            stub.writes().is_empty(),
            "car in flight: {:?}",
            stub.writes()
        );
    }

    /// `it`, said to be urgent still a day before `NOW`: it does not lapse.
    fn reaffirmed(mut it: Json) -> Json {
        it["metadata"]["priority_changes"] = json!([{"from": 800, "to": 800, "by": "a",
            "why": "still down", "at": "2026-10-17T18:00:00+00:00"}]);
        it
    }

    /// An unclaimed urgent item, opened twelve days before `NOW`, that
    /// has stated its finish line: nothing but its age is left to judge.
    fn stale(changes: Json) -> Json {
        let mut it = item("urgent", "2026-10-06T08:54:00Z", "ready", "");
        it["metadata"]["finish_line"] = json!("a count that reaches zero");
        it["metadata"]["priority_changes"] = changes;
        it
    }

    async fn sent_for(it: Json, open_cars: Vec<Json>) -> Vec<(String, Json)> {
        let stub = serve(vec![it.clone()], vec![], vec![], open_cars, it).await;
        handler(&stub).invoke(&args(), &ctx()).await.unwrap();
        stub.sent()
    }

    /// PINNED (design fe4a08fc D4): an urgent item nobody has set or
    /// reaffirmed inside its band's window goes one band down, through
    /// the priority door, on the row the watch read, saying why.
    #[tokio::test]
    async fn an_urgent_item_past_its_bands_window_lapses_one_band_down() {
        let set = json!([{"from": 200, "to": 800, "by": "agent-claude", "why": "it blocks a train",
                          "at": "2026-10-15T17:00:00+00:00"}]);
        for (changes, age) in [(set, "73"), (Json::Null, "297")] {
            let sent = sent_for(stale(changes.clone()), vec![]).await;
            assert_eq!(sent.len(), 1, "{sent:?}");
            assert_eq!(sent[0].0, "PUT /api/jobs/item-1/priority");
            let body = &sent[0].1;
            assert_eq!(body["priority"], 500, "Critical lapses to High: {body}");
            assert_eq!(
                boss_core::priority::on_wire(&body["expected"]["priority"]).map(|p| p.number()),
                Some(800),
                "{body}"
            );
            assert_eq!(
                body["expected"]["metadata"],
                json!({"priority_changes": changes}),
                "a set or reaffirmation the watch did not see refuses the lapse"
            );
            let why = body["why"].as_str().unwrap();
            for said in [ctx().rule_name.as_str(), "Critical", "High", age, "72"] {
                assert!(why.contains(said), "{said} is missing: {why}");
            }
        }
    }

    /// PINNED: what keeps an urgent item urgent — a set or a
    /// reaffirmation inside the window, a car in flight, a list whose
    /// newest entry has no readable instant.
    #[tokio::test]
    async fn an_urgent_item_reaffirmed_or_in_flight_does_not_lapse() {
        let old = json!({"from": 200, "to": 800, "by": "a", "why": "w",
                         "at": "2026-10-07T00:00:00+00:00"});
        let reaffirmed = json!({"from": 800, "to": 800, "by": "a", "why": "still down",
                                "at": "2026-10-15T19:00:00+00:00"});
        let undated = json!({"from": 200, "to": 800, "by": "a", "why": "w"});
        for (it, cars) in [
            (stale(json!([old, reaffirmed])), vec![]),
            (stale(json!([old, undated])), vec![]),
            (
                stale(json!([old])),
                vec![car("c1", "partial_item", "open", false)],
            ),
        ] {
            let sent = sent_for(it.clone(), cars).await;
            assert!(sent.is_empty(), "{it}: {sent:?}");
        }
        // A car that has landed is not in flight: the item lapses.
        let sent = sent_for(
            stale(json!([old])),
            vec![car("c1", "partial_item", "open", true)],
        )
        .await;
        assert_eq!(sent.len(), 1, "{sent:?}");
    }

    /// PINNED (design fe4a08fc D5; review 0490c152 F1): an alarm a machine
    /// filed stays urgent while no machine has read its fault ended.
    /// 70feebed, the production database's disk, fired once and stood tight
    /// for 136 hours. Read recovered, it lapses like any other item; so
    /// does one an agent filed.
    #[tokio::test]
    async fn a_machine_filed_alarm_lapses_only_once_its_fault_is_read_ended() {
        for (by, recovered, writes) in [
            ("automation:rule:estate-alarm-on-comparison", None, 0),
            (
                "automation:rule:estate-alarm-on-comparison",
                Some(Json::Null),
                0,
            ),
            (
                "automation:rule:estate-alarm-on-comparison",
                Some(json!("2026-10-17T00:00:00+00:00")),
                1,
            ),
            ("agent-claude", None, 1),
        ] {
            let mut it = stale(Json::Null);
            it["metadata"]["opened_by"] = json!(by);
            it["metadata"]["occurrences"] = json!(1);
            it["metadata"]["last_seen"] = json!("2026-10-06T08:54:00Z");
            if let Some(at) = &recovered {
                it["metadata"]["recovered_at"] = at.clone();
            }
            let sent = sent_for(it, vec![]).await;
            assert_eq!(
                sent.len(),
                writes,
                "{by}, recovered {recovered:?}: {sent:?}"
            );
        }
    }

    /// PINNED: untouched standard item — claimed with no run for weeks
    /// AND past every rescope bound, it is neither released nor alarmed:
    /// a standard item is not read.
    #[tokio::test]
    async fn a_standard_item_is_never_released_and_never_alarms() {
        let it = item(
            "standard",
            "2026-09-01T00:00:00Z",
            "active",
            "agent-claude-b",
        );
        let runs: Vec<Json> = (0..30)
            .map(|i| {
                run(
                    &format!("r{i}"),
                    "2026-09-02T00:00:00Z",
                    Some("2026-09-02T01:00:00Z"),
                    "gated",
                )
            })
            .collect();
        let stub = serve(
            vec![it.clone()],
            runs,
            vec![car("c1", "backlog_item", "closed", true)],
            vec![],
            full(it, None),
        )
        .await;
        handler(&stub).invoke(&args(), &ctx()).await.unwrap();
        assert!(stub.writes().is_empty(), "{:?}", stub.writes());
    }

    /// The watch asks on the item and creates no new backlog packet.
    #[tokio::test]
    async fn a_long_item_records_the_rescope_request_in_place() {
        let it = reaffirmed(item(
            "urgent",
            "2026-09-28T00:30:00Z",
            "ready",
            "agent-claude",
        ));
        let stub = serve(
            vec![it.clone()],
            vec![run(
                "r1",
                "2026-10-01T00:00:00Z",
                Some("2026-10-01T01:00:00Z"),
                "gated",
            )],
            vec![
                car("c1", "backlog_item", "closed", true),
                car("c2", "backlog_item", "closed", true),
            ],
            vec![],
            full(it, None),
        )
        .await;
        handler(&stub).invoke(&args(), &ctx()).await.unwrap();
        let sent = stub.sent();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].0, "POST /api/jobs/item-1/metadata/conditional");
        let body = &sent[0].1;
        assert_eq!(body["expected"][REQUEST]["present"], false);
        assert_eq!(body["expected"][FINISH_LINE]["present"], false);
        let m = &body["patch"][REQUEST];
        assert_eq!(at(m["at"].as_str().unwrap()), at(NOW));
        assert_eq!(m["rule"], ctx().rule_name);
        assert_eq!(m["runs"], 1);
        assert_eq!(m["cars_landed"], 2);
        assert_eq!(m["age_days"], 20.7);
        assert!(m["ask"].as_str().unwrap().contains("finish_line"));
    }

    /// A second request or an answer written since the listing is kept.
    #[tokio::test]
    async fn an_item_with_an_existing_request_or_answer_is_not_asked_again() {
        for (key, value) in [
            (REQUEST, json!({"ask": "State this item's finish line."})),
            (FINISH_LINE, json!("The probe passes.")),
        ] {
            let it = reaffirmed(item(
                "urgent",
                "2026-09-28T00:30:00Z",
                "ready",
                "agent-claude",
            ));
            let mut full_row = full(it.clone(), None);
            full_row["metadata"][key] = value;
            let stub = serve(
                vec![it],
                vec![],
                vec![car("c1", "backlog_item", "closed", true)],
                vec![],
                full_row,
            )
            .await;
            handler(&stub).invoke(&args(), &ctx()).await.unwrap();
            assert!(stub.writes().is_empty(), "{key}: {:?}", stub.writes());
        }
    }

    #[tokio::test]
    async fn an_empty_agents_registry_is_refused_not_read_as_no_agents() {
        let stub = listing_stub::serve(vec![(AGENTS, listing_stub::empty_listing())]).await;
        let err = handler(&stub).invoke(&args(), &ctx()).await.unwrap_err();
        assert!(
            matches!(err, HandlerError::Permanent(ref m) if m.contains("agents")),
            "{err}"
        );
        assert!(stub.writes().is_empty());
    }

    #[tokio::test]
    async fn a_daily_firing_without_an_instant_is_a_permanent_refusal() {
        let stub = listing_stub::serve(vec![]).await;
        let mut c = ctx();
        c.event_payload = json!({"_day": "2026-10-18"});
        let err = handler(&stub).invoke(&args(), &c).await.unwrap_err();
        assert!(
            matches!(err, HandlerError::Permanent(ref m) if m.contains("_at") && m.contains("hourly")),
            "{err}"
        );
    }

    /// The shipped rule's declaration parses, and it is PRIORITY-SCOPED:
    /// urgent and emergency only, never standard — the ~200 standard
    /// builds `agent-held-real-work-is-watched-hourly` refuses to
    /// declare stay unread here too (backlog 9788e22d).
    #[test]
    fn the_shipped_rule_watches_only_urgent_and_emergency_items() {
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
            BTreeSet::from(["critical".to_string()]),
            "{}: a standard item is never watched",
            rule.name
        );
        assert_eq!(
            (
                declared.release_after_hours,
                declared.rescope_after_days,
                declared.rescope_runs_over
            ),
            (6, 3, 10),
            "the bounds the packet proposed"
        );
    }

    #[test]
    fn the_handler_is_registered_under_its_name() {
        let h = JobsUrgentItemWatch::new("http://unused");
        assert_eq!(h.name(), HANDLER);
        assert!(
            crate::cascade::handler_emits().contains_key(HANDLER),
            "the cascade table knows what this handler emits"
        );
    }
}
