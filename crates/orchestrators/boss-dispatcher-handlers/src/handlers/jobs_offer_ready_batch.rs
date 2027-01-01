//! `jobs.offer_ready_batch` — a protocol step's ready occurrences are
//! offered to the seat that holds their station's work as ONE batch, once
//! enough of them are ready or the oldest has waited long enough (backlog
//! 84d94505; design 47c74967 Q1, decided by David 2026-11-28).
//!
//! THE CASE. Every design-doc carries a `fold` step, and until this
//! landed a rule (`file-a-fold-item-when-a-design-reaches-its-fold`)
//! filed a backlog item for each one as well: the same work tracked
//! twice. Measured 2026-11-28: 57 such items in 48 hours, 88 open, 2 ever
//! closed. The rule is retired; the `fold` step is the record, and this
//! handler is what puts the ready ones in front of somebody.
//!
//! WHAT IT DOES. On each firing it walks the open packets of the rule's
//! `kind`, takes those whose `step` is READY and held by nobody, dates
//! each by the queue-age lens (`GET /api/jobs/queue-age`: the recorded
//! ready flip, never the packet's age), and when `min_ready` or more are
//! ready, or the oldest has waited `max_wait_days`, nominates up to
//! `batch` of them, longest-waiting first, through the conditional door
//! (`nominate-if-unassigned`). Every record names the whole batch and
//! carries the rule's `ask`, so whichever step is dispatched, its brief
//! prints what the batch is and that one car carries it. It files no
//! packet and writes no step but the assignment.
//!
//! WHOSE. The one agent seated at `station`, else at its nearest ancestor
//! that has a seat (the station tree's `parent` line): nobody is seated
//! at `folding` or `design`, and both stand in engineering, whose seat
//! therefore holds design work. Nobody up the line, or several at the
//! nearest seated station, nominates nobody and says so in the journal.
//!
//! ONE BATCH AT A TIME. What the seat already holds of this step, ready
//! or active, counts against `batch`, and nothing more is offered until
//! at least `min_ready` of it is free. So a seat that reads nothing holds
//! `batch`, a batch being completed step by step is not topped up in ones
//! and twos, and a straggler left out of a car cannot stop the next batch.
//!
//! WHAT IT REFUSES TO READ AS NOTHING. An empty agents read is a dark
//! registry; a lens that dates none of the ready steps the board shows is
//! a dark or narrowed read; a station read short of its own total is a
//! page. Each is a Downstream refusal, retried, never "no fold is ready".
//! The first nomination the door refuses ends the batch and the refusal
//! names how many landed before it.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use boss_dispatcher::rules::expr::Value as ArgValue;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext, arg, arg_string};
use serde_json::{Value, json};

use super::common::{api_client, empty_roster_refusal, get_json, jobs_where_slim, rows_or_refuse};
use super::jobs_nominate_station_seat::{Seat, seat_at};
use super::jobs_nominate_untriaged_batch::{Nominated, nominate};

/// The handler's registered name.
pub const HANDLER: &str = "jobs.offer_ready_batch";

const LENS: &str = "/api/jobs/queue-age";
const DAY_SECONDS: i64 = 86_400;

/// The largest batch a rule may declare. Every record names every member,
/// and the nomination door refuses a record past 4096 bytes: twenty ids
/// are 800 of them, which leaves the ask its room.
pub const MAX_BATCH: i64 = 20;

/// The longest wait a rule may declare; past it the age half never fires
/// in practice, which is a typo and not a policy.
pub const MAX_WAIT_DAYS: i64 = 90;

/// The rule's declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declaration {
    /// The packet kind whose step is offered.
    pub kind: String,
    /// The step's slug.
    pub step: String,
    /// The station whose seat the batch is offered to.
    pub station: String,
    /// The most steps the seat holds of this one, and so the batch.
    pub batch: usize,
    /// Offered once this many are ready.
    pub min_ready: usize,
    /// Offered once the oldest has waited this long, however few.
    pub max_wait_days: i64,
    /// What every record asks of whoever takes the batch.
    pub ask: String,
}

fn bounded(args: &[(String, ArgValue)], key: &str, max: i64) -> Result<i64, HandlerError> {
    match arg(args, key) {
        Some(ArgValue::Int(n)) if (1..=max).contains(n) => Ok(*n),
        Some(other) => Err(HandlerError::Permanent(format!(
            "{HANDLER}: `{key}` must be a whole number from 1 to {max}, got {other:?}"
        ))),
        None => Err(HandlerError::MissingArg(key.into())),
    }
}

fn named(args: &[(String, ArgValue)], key: &str) -> Result<String, HandlerError> {
    let value = arg_string(args, key)?.trim().to_string();
    if value.is_empty() {
        return Err(HandlerError::Permanent(format!(
            "{HANDLER}: `{key}` is empty"
        )));
    }
    Ok(value)
}

/// PURE: the rule's args, or the refusal naming the bad one.
pub fn declaration(args: &[(String, ArgValue)]) -> Result<Declaration, HandlerError> {
    let batch = bounded(args, "batch", MAX_BATCH)?;
    Ok(Declaration {
        kind: named(args, "kind")?,
        step: named(args, "step")?,
        station: named(args, "station")?,
        batch: batch as usize,
        // Never past the batch: a threshold the batch cannot hold would
        // leave the seat no room to be offered anything.
        min_ready: bounded(args, "min_ready", batch)? as usize,
        max_wait_days: bounded(args, "max_wait_days", MAX_WAIT_DAYS)?,
        ask: named(args, "ask")?,
    })
}

/// One ready step held by nobody, and how long it has waited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiting {
    pub job: String,
    pub step: String,
    pub waited_seconds: i64,
}

fn text<'a>(row: &'a Value, key: &str) -> Option<&'a str> {
    row.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
}

/// The packet's `slug` step, READY or ACTIVE, when the packet is open and
/// real: a simulated or shadow packet is not work to offer.
fn live_step<'a>(job: &'a Value, slug: &str) -> Option<&'a Value> {
    if text(job, "status") != Some("open") || text(job, "partition") != Some("real") {
        return None;
    }
    job.get("steps")?.as_array()?.iter().find(|s| {
        text(s, "spec_slug") == Some(slug)
            && matches!(text(s, "status"), Some("ready") | Some("active"))
    })
}

/// PURE: the packet id and step id of `slug` READY, held by nobody and on
/// a packet waiting on nothing — what this rule may offer — or `None`.
pub fn offerable<'a>(job: &'a Value, slug: &str) -> Option<(&'a str, &'a str)> {
    let step = live_step(job, slug)?;
    let waits = job
        .get("metadata")
        .is_some_and(|m| boss_jobs::block::waits_on(m).is_some());
    if waits || text(step, "status") != Some("ready") || text(step, "assignee_id").is_some() {
        return None;
    }
    Some((text(job, "id")?, text(step, "id")?))
}

/// PURE: how many of `slug` the seat already holds, ready or active.
pub fn held_by(jobs: &[Value], slug: &str, seat: &str) -> usize {
    jobs.iter()
        .filter_map(|j| live_step(j, slug))
        .filter(|s| text(s, "assignee_id") == Some(seat))
        .count()
}

/// PURE: the steps to offer now, longest-waiting first, or none. `held`
/// is what the seat already holds of them ([`held_by`]).
pub fn offer(mut waiting: Vec<Waiting>, held: usize, decl: &Declaration) -> Vec<Waiting> {
    waiting.sort_by(|a, b| {
        b.waited_seconds
            .cmp(&a.waited_seconds)
            .then_with(|| a.step.cmp(&b.step))
    });
    let room = decl.batch.saturating_sub(held);
    let due = waiting.len() >= decl.min_ready
        || waiting
            .first()
            .is_some_and(|w| w.waited_seconds >= decl.max_wait_days * DAY_SECONDS);
    if room < decl.min_ready || !due {
        return Vec::new();
    }
    waiting.truncate(room);
    waiting
}

/// PURE: the seat that holds `station`'s work — the agent seated there,
/// else at its nearest ancestor with a seat — and that station's name.
/// `None` when the registry names no such station.
pub fn seat_up_the_line(
    agents: &[Value],
    stations: &[Value],
    station: &str,
) -> Option<(Seat, String)> {
    let mut at = stations.iter().find(|s| text(s, "name") == Some(station))?;
    // One step per row at most, so a parent cycle ends as no seat.
    for _ in 0..stations.len() {
        let name = text(at, "name")?;
        match seat_at(agents, name) {
            Seat::Empty => {}
            seat => return Some((seat, name.to_string())),
        }
        let Some(parent) = text(at, "parent") else {
            break;
        };
        let Some(up) = stations.iter().find(|s| text(s, "id") == Some(parent)) else {
            break;
        };
        at = up;
    }
    Some((Seat::Empty, station.to_string()))
}

/// PURE: the `nomination_requested` record every step of the batch
/// carries: the ask, and every member by packet id.
pub fn nomination_record(
    seat: &str,
    seated_at: &str,
    decl: &Declaration,
    batch: &[Waiting],
    rule: &str,
    at: Option<chrono::DateTime<chrono::Utc>>,
) -> Value {
    let members: Vec<&str> = batch.iter().map(|w| w.job.as_str()).collect();
    let mut record = json!({
        "assignee_id": seat,
        "why": format!(
            "one batch of {} ready `{}` steps, offered to {seat} (seated at station {seated_at}, \
             which holds station {}'s work) by rule {rule}. {} The batch, longest-waiting \
             first: {}",
            batch.len(), decl.step, decl.station, decl.ask, members.join(", ")
        ),
        "by": format!("rule:{rule}"),
    });
    if let Some(at) = at {
        record["at"] = json!(at.to_rfc3339());
    }
    record
}

pub struct JobsOfferReadyBatch {
    client: boss_core::machine_token::Client,
    jobs_base: String,
}

impl JobsOfferReadyBatch {
    pub fn new(jobs_base: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            client: api_client(),
            jobs_base: jobs_base.into(),
        })
    }

    fn base(&self) -> &str {
        self.jobs_base.trim_end_matches('/')
    }

    /// Every row of a listing this handler cannot read in part: the rows,
    /// or a refusal when they are short of the envelope's own `total`.
    async fn whole(&self, path: &str, rule: &str) -> Result<Vec<Value>, HandlerError> {
        let body = get_json(&self.client, &format!("{}{path}", self.base()), rule).await?;
        let rows: Vec<Value> =
            rows_or_refuse(&body, &format!("GET {path}")).map_err(HandlerError::Downstream)?;
        match body.get("total").and_then(Value::as_u64) {
            Some(total) if total as usize != rows.len() => Err(HandlerError::Downstream(format!(
                "GET {path} answered {} of {total} rows; a page is not the whole read",
                rows.len()
            ))),
            _ => Ok(rows),
        }
    }

    /// The one seat the batch is offered to, or `None` once the journal
    /// says why there is none.
    async fn seat(
        &self,
        decl: &Declaration,
        rule: &str,
    ) -> Result<Option<(String, String)>, HandlerError> {
        let agents = self.whole("/api/agents", rule).await?;
        if agents.is_empty() {
            return Err(empty_roster_refusal(
                HANDLER,
                "agents",
                "every instance runs at least one registered agent, so an empty read is a dark \
                 or narrowed registry, and read as 'nobody seated' it would leave the ready \
                 steps unoffered in silence",
            ));
        }
        let stations = self.whole("/api/stations", rule).await?;
        match seat_up_the_line(&agents, &stations, &decl.station) {
            None => Err(HandlerError::Downstream(format!(
                "{HANDLER}: the station registry names no `{}` (its row is the platform \
                 bundle's, so it is not seeded yet or the rule names the wrong one)",
                decl.station
            ))),
            Some((Seat::One(id), at)) => Ok(Some((id, at))),
            Some((Seat::Empty, _)) => {
                tracing::warn!(
                    rule, station = %decl.station,
                    "left at its station: no agent is seated at {} or any station above it",
                    decl.station
                );
                Ok(None)
            }
            Some((Seat::Several(ids), at)) => {
                tracing::warn!(
                    rule, station = %decl.station,
                    "left at its station: {} agents declare station {at} ({}), and one concern \
                     has one reader — correct the agents registry",
                    ids.len(),
                    ids.join(", ")
                );
                Ok(None)
            }
        }
    }
}

#[async_trait]
impl Handler for JobsOfferReadyBatch {
    fn name(&self) -> &'static str {
        HANDLER
    }

    async fn invoke(
        &self,
        args: &[(String, ArgValue)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let rule = ctx.rule_name.as_str();
        let decl = declaration(args)?;
        let at = ctx
            .event_payload
            .get("_at")
            .and_then(Value::as_str)
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.with_timezone(&chrono::Utc))
            .or(ctx.event_timestamp);

        let open = jobs_where_slim(
            &self.client,
            self.base(),
            &format!("kind={}&status=open", decl.kind),
            rule,
        )
        .await?;
        let ready: Vec<(&str, &str)> = open
            .iter()
            .filter_map(|j| offerable(j, &decl.step))
            .collect();
        if ready.is_empty() {
            tracing::debug!(rule, read = open.len(), "nothing ready to offer");
            return Ok(());
        }

        let waited: BTreeMap<String, i64> = self
            .whole(LENS, rule)
            .await?
            .iter()
            .filter_map(|r| {
                Some((
                    text(r, "step_id")?.to_string(),
                    r.get("waiting_seconds")?.as_i64()?,
                ))
            })
            .collect();
        let waiting: Vec<Waiting> = ready
            .iter()
            .filter_map(|(job, step)| {
                Some(Waiting {
                    job: job.to_string(),
                    step: step.to_string(),
                    waited_seconds: *waited.get(*step)?,
                })
            })
            .collect();
        if waiting.is_empty() {
            return Err(HandlerError::Downstream(format!(
                "GET {LENS} dated none of the {} ready `{}` step(s) the open {} board holds — \
                 refusing rather than reading them as not waiting",
                ready.len(),
                decl.step,
                decl.kind
            )));
        }

        let Some((seat, seated_at)) = self.seat(&decl, rule).await? else {
            return Ok(());
        };
        let held = held_by(&open, &decl.step, &seat);
        let (ready, dated) = (ready.len(), waiting.len());
        let batch = offer(waiting, held, &decl);
        if batch.is_empty() {
            tracing::debug!(rule, seat = %seat, held, ready, dated, "no batch is due");
            return Ok(());
        }

        let record = nomination_record(&seat, &seated_at, &decl, &batch, rule, at);
        let (mut landed, mut superseded) = (0usize, 0usize);
        for w in &batch {
            match nominate(&self.client, self.base(), &w.job, &w.step, &record, rule).await {
                Ok(Nominated::Landed) => landed += 1,
                Ok(Nominated::Superseded) => superseded += 1,
                Err((permanent, why)) => {
                    let message = format!(
                        "{HANDLER}: nominated {landed} of the batch of {} to {seat} before the \
                         door refused packet {}: {why}",
                        batch.len(),
                        w.job
                    );
                    return Err(if permanent {
                        HandlerError::Permanent(message)
                    } else {
                        HandlerError::Downstream(message)
                    });
                }
            }
        }
        tracing::info!(
            rule, seat = %seat, held, ready, landed, superseded,
            "a batch of ready `{}` steps offered to the seat at station {seated_at}", decl.step
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::listing_stub;
    use super::*;

    const RULE: &str = "ready-folds-are-offered-as-one-batch-hourly";
    const BOARD: &str = "/api/jobs?kind=design-doc";

    /// The rule as authored, read through the registry's own parser, so
    /// every threshold a test drives is the one that ships.
    fn authored() -> boss_dispatcher::rules::registry::Registry {
        let src = std::fs::read_to_string(
            boss_testing::dispatcher_rules_dir().join(format!("{RULE}.toml")),
        )
        .expect("the rule file");
        boss_dispatcher::rules::registry::Registry::from_toml(&src).expect("the rule parses")
    }

    fn args() -> Vec<(String, ArgValue)> {
        use boss_dispatcher::rules::expr::{Context, NoHelpers, eval};
        let payload = json!({});
        authored().rules()[0].do_steps[0]
            .args
            .iter()
            .map(|(k, e)| {
                let ctx = Context {
                    payload: &payload,
                    helpers: &NoHelpers,
                };
                (k.clone(), eval(e, &ctx).expect("an arg evaluates"))
            })
            .collect()
    }

    fn decl() -> Declaration {
        declaration(&args()).expect("the authored args are a declaration")
    }

    fn ctx() -> InvocationContext {
        InvocationContext {
            rule_name: RULE.into(),
            triggering_event_id: "tick-1".into(),
            triggering_topic: "schedule".into(),
            event_payload: json!({ "_at": "2026-11-29T04:00:00Z" }),
            event_timestamp: None,
        }
    }

    /// An open design as the slim listing answers it.
    fn design(id: &str, fold: &str, holder: Option<&str>) -> Value {
        json!({
            "id": id, "status": "open", "partition": "real", "metadata": {},
            "steps": [
                {"id": format!("{id}-review"), "spec_slug": "review", "status": "completed"},
                {"id": format!("{id}-fold"), "spec_slug": "fold", "status": fold, "assignee_id": holder},
                {"id": format!("{id}-published"), "spec_slug": "published", "status": "pending"},
            ],
        })
    }

    fn folds(n: usize) -> Vec<Value> {
        (0..n)
            .map(|i| design(&format!("d{i}"), "ready", None))
            .collect()
    }

    fn listing(rows: Vec<Value>) -> Value {
        let total = rows.len();
        json!({ "data": rows, "total": total })
    }

    /// The lens over `ids`, each waiting `days[i]` days.
    fn lens(waits: &[(&str, i64)]) -> Value {
        listing(
            waits
                .iter()
                .map(|(id, seconds)| {
                    json!({"job_id": id, "step_id": format!("{id}-fold"), "spec_slug": "fold",
                           "status": "ready", "waiting_seconds": seconds})
                })
                .collect(),
        )
    }

    fn a_day_each(rows: &[Value]) -> Value {
        let waits: Vec<(&str, i64)> = rows
            .iter()
            .map(|r| (r["id"].as_str().unwrap(), DAY_SECONDS))
            .collect();
        lens(&waits)
    }

    /// The agents registry as it read on 2026-11-28.
    fn agents() -> Value {
        listing(vec![
            json!({"id": "agent-claude", "stations": ["review"]}),
            json!({"id": "agent-claude-b", "stations": ["algedonic"]}),
            json!({"id": "agent-codex", "stations": ["engineering"]}),
        ])
    }

    /// The tree the rule's station stands in, read from the bundle.
    fn stations() -> Value {
        listing(
            boss_jobs::seed_loader::load_stations(
                boss_jobs::station_seed::platform_stations_path(),
            )
            .expect("the station bundle parses")
            .iter()
            .map(|s| json!({"name": s.name, "id": s.id, "parent": s.parent}))
            .collect(),
        )
    }

    async fn fire(
        board: Vec<Value>,
        lens: Value,
    ) -> (listing_stub::Stub, Result<(), HandlerError>) {
        let stub = listing_stub::serve(vec![
            ("/api/agents", agents()),
            ("/api/stations", stations()),
            (LENS, lens),
            (BOARD, listing(board)),
        ])
        .await;
        let res = JobsOfferReadyBatch::new(stub.base.clone())
            .invoke(&args(), &ctx())
            .await;
        (stub, res)
    }

    fn offered(stub: &listing_stub::Stub) -> Vec<String> {
        stub.sent()
            .iter()
            .map(|(p, _)| {
                p.trim_start_matches("POST /api/jobs/")
                    .split('/')
                    .next()
                    .unwrap()
                    .to_string()
            })
            .collect()
    }

    /// FIVE READY, OR SEVEN DAYS (design 47c74967 Q1): the decision's own
    /// numbers, and its batch of ten, as the rule's row declares them.
    #[test]
    fn the_authored_rule_is_the_decision() {
        let registry = authored();
        assert_eq!(registry.rules().len(), 1);
        let rule = &registry.rules()[0];
        assert_eq!(rule.name, RULE);
        assert_eq!(rule.do_steps[0].handler, HANDLER);
        assert!(rule.schedule().is_some(), "a clock rule, not a reaction");
        let d = decl();
        assert_eq!((d.kind.as_str(), d.step.as_str()), ("design-doc", "fold"));
        assert_eq!((d.batch, d.min_ready, d.max_wait_days), (10, 5, 7));
        let fold = boss_jobs::registry::seedable_platform_workflows()
            .into_iter()
            .find(|w| w.kind == d.kind)
            .and_then(|w| w.steps.into_iter().find(|s| s.title == d.step))
            .expect("the design-doc protocol declares the step the rule offers");
        assert!(fold.terminal.is_none(), "fold is work, not a terminal");
        for must in [
            "docs/architecture-decisions.md",
            "ONE car",
            "boss fold",
            "folded_into",
            "fold_change",
        ] {
            assert!(d.ask.contains(must), "the ask names {must}: {}", d.ask);
        }
    }

    /// The batch at five ready: every one, to the seat up the line, each
    /// record naming every member, and nothing filed beside it.
    #[tokio::test]
    async fn five_ready_folds_are_offered_as_one_batch() {
        let board = folds(5);
        let dates = a_day_each(&board);
        let (stub, res) = fire(board, dates).await;
        res.expect("the batch lands");
        assert_eq!(
            stub.writes(),
            (0..5)
                .map(|i| format!("POST /api/jobs/d{i}/steps/d{i}-fold/nominate-if-unassigned"))
                .collect::<Vec<_>>(),
            "five nominations and no other write"
        );
        for (_, record) in stub.sent() {
            assert_eq!(
                record["assignee_id"], "agent-codex",
                "nobody sits at folding or design, so the seat is engineering's"
            );
            assert_eq!(record["by"], format!("rule:{RULE}"));
            assert_eq!(record["at"], "2026-11-29T04:00:00+00:00");
            let why = record["why"].as_str().unwrap();
            assert!(why.contains("d0, d1, d2, d3, d4"), "{why}");
            assert!(why.contains(&decl().ask), "{why}");
        }
    }

    /// Four ready, the oldest one second short of seven days: nothing.
    #[tokio::test]
    async fn four_ready_short_of_seven_days_are_not_offered() {
        let dates = lens(&[
            ("d0", 7 * DAY_SECONDS - 1),
            ("d1", 10),
            ("d2", 10),
            ("d3", 10),
        ]);
        let (stub, res) = fire(folds(4), dates).await;
        res.expect("nothing is due");
        assert!(stub.writes().is_empty(), "{:?}", stub.writes());
    }

    /// The same four once the oldest has waited seven days: all four, the
    /// longest-waiting first.
    #[tokio::test]
    async fn one_fold_seven_days_old_offers_the_batch() {
        let dates = lens(&[("d0", 10), ("d1", 7 * DAY_SECONDS), ("d2", 30), ("d3", 20)]);
        let (stub, res) = fire(folds(4), dates).await;
        res.expect("the batch lands");
        assert_eq!(offered(&stub), vec!["d1", "d2", "d3", "d0"]);
    }

    #[tokio::test]
    async fn a_batch_is_at_most_ten_the_longest_waiting() {
        let names: Vec<String> = (0..89).map(|i| format!("d{i}")).collect();
        let waits: Vec<(&str, i64)> = names
            .iter()
            .enumerate()
            .map(|(i, n)| (n.as_str(), i as i64))
            .collect();
        let (stub, res) = fire(folds(89), lens(&waits)).await;
        res.expect("the batch lands");
        assert_eq!(
            offered(&stub),
            (79..89).rev().map(|i| format!("d{i}")).collect::<Vec<_>>()
        );
    }

    /// ONE BATCH AT A TIME: what the seat holds counts, ready or active,
    /// and a batch with fewer than five places free is not topped up.
    #[tokio::test]
    async fn a_standing_batch_is_not_topped_up_and_stragglers_do_not_stop_the_next() {
        let standing = |held: usize| {
            let mut board: Vec<Value> = (0..held)
                .map(|i| {
                    let fold = if i == 0 { "active" } else { "ready" };
                    design(&format!("h{i}"), fold, Some("agent-codex"))
                })
                .collect();
            board.extend(folds(12));
            board
        };
        for held in [6, 10] {
            let board = standing(held);
            let dates = a_day_each(&board);
            let (stub, res) = fire(board, dates).await;
            res.expect("nothing is due");
            assert!(stub.writes().is_empty(), "{held} held: {:?}", stub.writes());
        }
        let board = standing(5);
        let dates = a_day_each(&board);
        let (stub, res) = fire(board, dates).await;
        res.expect("the next batch lands");
        assert_eq!(offered(&stub).len(), 5, "ten less the five still held");
    }

    /// What is not offerable: held, active, pending, closed, simulated,
    /// or waiting on another packet.
    #[test]
    fn only_a_ready_unheld_fold_of_an_open_real_design_is_offered() {
        assert_eq!(
            offerable(&design("a", "ready", None), "fold"),
            Some(("a", "a-fold"))
        );
        for (fold, holder) in [
            ("ready", Some("agent-codex")),
            ("active", None),
            ("pending", None),
            ("completed", None),
        ] {
            assert_eq!(
                offerable(&design("a", fold, holder), "fold"),
                None,
                "{fold}"
            );
        }
        for (key, value) in [
            ("status", json!("closed")),
            ("partition", json!("simulated")),
            ("metadata", json!({"waiting_on": "b"})),
        ] {
            let mut d = design("a", "ready", None);
            d[key] = value;
            assert_eq!(offerable(&d, "fold"), None, "{key}");
        }
    }

    #[test]
    fn the_seat_is_the_nearest_one_up_the_line() {
        let stations = stations()["data"].as_array().unwrap().clone();
        let seat =
            |agents: Value, at: &str| seat_up_the_line(agents.as_array().unwrap(), &stations, at);
        assert_eq!(
            seat(agents()["data"].clone(), "folding"),
            Some((Seat::One("agent-codex".into()), "engineering".into()))
        );
        // A seat at architecture itself is nearer than engineering's.
        assert_eq!(
            seat(
                json!([{"id": "x", "stations": ["engineering"]}, {"id": "y", "stations": ["architecture"]}]),
                "folding"
            ),
            Some((Seat::One("y".into()), "architecture".into()))
        );
        assert_eq!(
            seat(
                json!([{"id": "x", "stations": ["engineering"]}, {"id": "y", "stations": ["engineering"]}]),
                "folding"
            ),
            Some((
                Seat::Several(vec!["x".into(), "y".into()]),
                "engineering".into()
            ))
        );
        // A seat beside the line holds none of it.
        assert_eq!(
            seat(json!([{"id": "x", "stations": ["finance"]}]), "folding"),
            Some((Seat::Empty, "folding".into()))
        );
        assert_eq!(seat(agents()["data"].clone(), "no-such"), None);
    }

    /// A denied or short read is not "nothing is ready".
    #[tokio::test]
    async fn a_dark_lens_registry_or_a_short_page_is_refused_not_read_as_nothing() {
        let (stub, res) = fire(folds(5), lens(&[])).await;
        assert!(matches!(res, Err(HandlerError::Downstream(_))), "{res:?}");
        assert!(stub.writes().is_empty());

        for (path, body) in [
            ("/api/agents", listing_stub::empty_listing()),
            ("/api/stations", listing_stub::empty_listing()),
            ("/api/stations", json!({"data": [], "total": 40})),
            (LENS, listing_stub::no_data_array()),
        ] {
            let board = folds(5);
            let dates = a_day_each(&board);
            let stub = listing_stub::serve(vec![
                (path, body),
                ("/api/agents", agents()),
                ("/api/stations", stations()),
                (LENS, dates),
                (BOARD, listing(board)),
            ])
            .await;
            let res = JobsOfferReadyBatch::new(stub.base.clone())
                .invoke(&args(), &ctx())
                .await;
            assert!(res.is_err(), "{path}: {res:?}");
            assert!(stub.writes().is_empty(), "{path}");
        }
    }

    /// The door refuses a record past 4096 bytes, so the largest batch
    /// the rule may declare fits with its own ask and full ids.
    #[test]
    fn the_largest_batchs_record_fits_the_door() {
        let d = decl();
        let batch: Vec<Waiting> = (0..MAX_BATCH)
            .map(|_| Waiting {
                job: "47c74967-b0e5-42f8-8e75-49a3d7f8165c".into(),
                step: "51cc5c48-bec3-4e41-b8b2-efb37eace3ea".into(),
                waited_seconds: 1,
            })
            .collect();
        let record = nomination_record(
            "agent-codex",
            "engineering",
            &d,
            &batch,
            RULE,
            Some(chrono::DateTime::UNIX_EPOCH),
        );
        assert!(
            record.to_string().len() <= 4096,
            "{}",
            record.to_string().len()
        );
    }

    #[test]
    fn a_declaration_out_of_bounds_is_refused_by_name() {
        let with = |key: &str, value: ArgValue| {
            let mut a = args();
            a.iter_mut().find(|(k, _)| k == key).unwrap().1 = value;
            declaration(&a)
        };
        for (key, value) in [
            ("batch", ArgValue::Int(0)),
            ("batch", ArgValue::Int(MAX_BATCH + 1)),
            ("batch", ArgValue::Int(4)),
            ("min_ready", ArgValue::Int(11)),
            ("max_wait_days", ArgValue::Int(0)),
            ("station", ArgValue::String(" ".into())),
            ("ask", ArgValue::String("".into())),
        ] {
            assert!(
                matches!(with(key, value.clone()), Err(HandlerError::Permanent(_))),
                "{key} {value:?}"
            );
        }
    }

    /// The cascade graph draws the same nomination door's two marks.
    #[test]
    fn the_cascade_draws_what_this_handler_writes() {
        assert_eq!(
            crate::cascade::handler_emits().get(HANDLER).cloned(),
            Some(vec!["jobs.step.updated", "step.assigned.*"])
        );
    }
}
