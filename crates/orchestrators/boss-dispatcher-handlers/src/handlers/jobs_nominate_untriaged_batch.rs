//! `jobs.nominate_untriaged_batch` — the oldest untriaged backlog items
//! are nominated, a bounded batch at a time, to the actor seated at the
//! station that owns the backlog (backlog 69461314; design 3f6b579f
//! slice 7, decided by David 2026-11-25).
//!
//! THE CASE. On 2026-11-24/25 about 400 agent-filed items sat untriaged
//! at roughly 50 a day until the cockpit's local agent ran batches by
//! hand (100, 43 and 37 items). On 2026-11-27 David noted the receiving
//! desk had had no crossing since 04:47Z, with about 411 waiting. Every
//! one of those items' `triage` steps was READY for the role
//! `platform-admin` and nobody's: a station queue nothing was reading.
//! The alarm-lane rule (`an-alarm-item-is-nominated-to-its-owning-seat`)
//! gives an ALARM's item a reader at filing; nothing gave the rest one.
//!
//! WHAT IT DOES. On each firing of its clock rule it reads the agents
//! registry and finds the ONE agent seated at the rule's `station` (the
//! same [`seat_at`] the alarm rule reads, the field `boss dispatch
//! --next` pulls from). It counts the backlog `triage` steps that seat
//! already holds READY — its standing triage batch — and tops that up
//! to the rule's `batch` with the OLDEST open items whose `triage` step
//! is ready and held by nobody (`unassigned_ready_step=triage`,
//! `order=oldest`, the exact-slug read car 57ad1643 landed for this
//! cadence). Each is nominated through the same conditional door the
//! alarm rule writes (`nominate-if-unassigned`), with a
//! `nomination_requested` record naming the rule, the station and the
//! firing's instant. The seat then takes them under the triage step's
//! own analyst agent block and procedure (`backlog-item.toml`), which
//! is where the evidence header is written — this handler routes
//! nothing and writes no triage.
//!
//! WHY A TOP-UP AND NOT A BATCH PER TICK. A batch per firing to a seat
//! that is not reading would nominate the whole backlog to one name in
//! a day, which is the matchmaker's pile this crate retired (e1eaf72b)
//! by another road. The seat's own held count is the bound: a seat that
//! reads nothing holds `batch` items, never more.
//!
//! WHAT IT REFUSES TO GUESS. No seated agent, or several, nominates
//! nobody and says which in the journal, as the alarm rule does. An
//! empty agents read is a dark registry, refused. A page the server did
//! not answer AS the exact-slug read (no `unassigned_ready_step` echo)
//! is refused rather than read as the untriaged list: an old server
//! answering the plain open page would hand the seat triaged items too.
//! A nomination the door refuses stops the batch when `stop_on_refusal`
//! is declared, and the refusal names how many landed before it.

use async_trait::async_trait;
use boss_dispatcher::rules::expr::Value as ArgValue;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext, arg, arg_string};
use serde_json::{Value, json};

use super::common::{
    api_client, dispatcher_actor_header, empty_roster_refusal, get_json, jobs_where_slim,
    rows_or_refuse, sim_origin_value,
};
use super::jobs_nominate_station_seat::{Seat, seat_at};

/// The handler's registered name.
pub const HANDLER: &str = "jobs.nominate_untriaged_batch";

/// The packet kind whose first step this reads.
const ITEM_KIND: &str = "backlog-item";

/// The step a backlog item is untriaged at.
const TRIAGE: &str = "triage";

/// The key the schedule runner writes the firing instant under, on
/// every sub-day tick (`schedule_runner::tick`).
const TICK_AT: &str = "_at";

/// The largest batch a rule may declare: the largest hand batch the
/// cockpit ran on 2026-11-24/25. A larger one is a typo, not a policy.
pub const MAX_BATCH: i64 = 100;

/// The rule's declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declaration {
    /// The station whose seated agent triages the backlog.
    pub station: String,
    /// How many ready triage steps the seat holds after a firing.
    pub batch: usize,
    /// Stop the batch at the first nomination the door refuses.
    pub stop_on_refusal: bool,
}

/// PURE: the rule's args, or the refusal naming the bad one.
pub fn declaration(args: &[(String, ArgValue)]) -> Result<Declaration, HandlerError> {
    let station = arg_string(args, "station")?.trim().to_string();
    if station.is_empty() {
        return Err(HandlerError::Permanent(format!(
            "{HANDLER}: `station` is empty — the rule must name the station whose seat \
             triages the backlog"
        )));
    }
    let batch = match arg(args, "batch") {
        Some(ArgValue::Int(n)) if (1..=MAX_BATCH).contains(n) => *n as usize,
        Some(other) => {
            return Err(HandlerError::Permanent(format!(
                "{HANDLER}: `batch` must be a whole number from 1 to {MAX_BATCH}, got {other:?}"
            )));
        }
        None => return Err(HandlerError::MissingArg("batch".into())),
    };
    let stop_on_refusal = match arg(args, "stop_on_refusal") {
        Some(ArgValue::Bool(b)) => *b,
        Some(other) => {
            return Err(HandlerError::Permanent(format!(
                "{HANDLER}: `stop_on_refusal` must be true or false, got {other:?}"
            )));
        }
        None => return Err(HandlerError::MissingArg("stop_on_refusal".into())),
    };
    Ok(Declaration {
        station,
        batch,
        stop_on_refusal,
    })
}

/// The packet's READY triage step, if it has one.
fn ready_triage(job: &Value) -> Option<&Value> {
    job.get("steps")
        .and_then(Value::as_array)
        .and_then(|steps| {
            steps.iter().find(|s| {
                s.get("spec_slug").and_then(Value::as_str) == Some(TRIAGE)
                    && s.get("status").and_then(Value::as_str) == Some("ready")
            })
        })
}

fn holder(step: &Value) -> Option<&str> {
    step.get("assignee_id")
        .and_then(Value::as_str)
        .filter(|h| !h.trim().is_empty())
}

/// PURE: the id of the packet's ready triage step held by nobody —
/// the step this rule may nominate — or `None`.
pub fn untriaged_step(job: &Value) -> Option<&str> {
    if job.get("status").and_then(Value::as_str) != Some("open") {
        return None;
    }
    ready_triage(job)
        .filter(|s| holder(s).is_none())
        .and_then(|s| s.get("id").and_then(Value::as_str))
}

/// PURE: how many open items' ready triage steps `seat` already holds —
/// its standing batch, whoever nominated them.
pub fn held_by(items: &[Value], seat: &str) -> usize {
    items
        .iter()
        .filter(|j| j.get("status").and_then(Value::as_str) == Some("open"))
        .filter_map(ready_triage)
        .filter(|s| holder(s) == Some(seat))
        .count()
}

/// PURE: the `nomination_requested` record, in `boss step nominate`'s
/// shape: who, why, by whom, and when — the firing's instant, never
/// this process's clock, and absent rather than invented.
pub fn nomination_record(
    seat: &str,
    decl: &Declaration,
    rule: &str,
    at: Option<chrono::DateTime<chrono::Utc>>,
) -> Value {
    let mut record = json!({
        "assignee_id": seat,
        "why": format!(
            "the backlog's triage reader: {seat} is the agent seated at station {}, which \
             owns the backlog; one of the oldest untriaged items, topping its standing triage \
             batch up to {} (rule {rule}; design 3f6b579f slice 7, backlog 69461314)",
            decl.station, decl.batch
        ),
        "by": format!("rule:{rule}"),
    });
    if let Some(at) = at {
        record["at"] = json!(at.to_rfc3339());
    }
    record
}

/// What one nomination came to.
pub(super) enum Nominated {
    Landed,
    /// Someone named or claimed the step between the read and the write.
    Superseded,
}

pub struct JobsNominateUntriagedBatch {
    client: boss_core::machine_token::Client,
    jobs_base: String,
}

impl JobsNominateUntriagedBatch {
    pub fn new(jobs_base: impl Into<String>) -> std::sync::Arc<Self> {
        Self::with_client(api_client(), jobs_base)
    }

    pub fn with_client(
        client: boss_core::machine_token::Client,
        jobs_base: impl Into<String>,
    ) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            client,
            jobs_base: jobs_base.into(),
        })
    }

    fn base(&self) -> &str {
        self.jobs_base.trim_end_matches('/')
    }
}

/// Write one nomination through the conditional door. `Err` carries
/// whether the refusal is permanent (the door's 422) and its text. Shared
/// with `jobs.offer_ready_batch`, which writes the same door.
pub(super) async fn nominate(
    client: &boss_core::machine_token::Client,
    base: &str,
    job: &str,
    step: &str,
    record: &Value,
    rule: &str,
) -> Result<Nominated, (bool, String)> {
    let url = format!("{base}/api/jobs/{job}/steps/{step}/nominate-if-unassigned");
    let response = client
        .post(&url)
        .header("x-boss-user", dispatcher_actor_header(rule))
        .header("x-sim-origin", sim_origin_value())
        .json(record)
        .send()
        .await
        .map_err(|error| (false, format!("POST {url}: {error}")))?;
    let status = response.status();
    if status.is_success() {
        return Ok(Nominated::Landed);
    }
    let text = response.text().await.unwrap_or_default();
    if status == reqwest::StatusCode::CONFLICT
        && serde_json::from_str::<Value>(&text).is_ok_and(|body| {
            body["code"] == boss_jobs::step_release::AUTOMATIC_ASSIGNMENT_SUPERSEDED
        })
    {
        return Ok(Nominated::Superseded);
    }
    Err((
        status == reqwest::StatusCode::UNPROCESSABLE_ENTITY,
        format!("POST {url} returned {status}: {text}"),
    ))
}

#[async_trait]
impl Handler for JobsNominateUntriagedBatch {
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
            .get(TICK_AT)
            .and_then(Value::as_str)
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.with_timezone(&chrono::Utc))
            .or(ctx.event_timestamp);

        let listing = get_json(&self.client, &format!("{}/api/agents", self.base()), rule).await?;
        let agents: Vec<Value> =
            rows_or_refuse(&listing, "GET /api/agents").map_err(HandlerError::Downstream)?;
        if agents.is_empty() {
            return Err(empty_roster_refusal(
                HANDLER,
                "agents",
                "every instance runs at least one registered agent, so an empty read is a dark \
                 or narrowed registry, and read as 'nobody seated' it would leave the backlog \
                 untriaged in silence",
            ));
        }
        let seat = match seat_at(&agents, &decl.station) {
            Seat::One(id) => id,
            Seat::Empty => {
                tracing::warn!(
                    rule, station = %decl.station,
                    "left at its station: no agent row declares station {} among its \
                     `stations`, so the untriaged backlog has no seated reader",
                    decl.station
                );
                return Ok(());
            }
            Seat::Several(ids) => {
                tracing::warn!(
                    rule, station = %decl.station,
                    "left at its station: {} agents declare station {} ({}), and one concern \
                     has one reader — correct the agents registry",
                    ids.len(),
                    decl.station,
                    ids.join(", ")
                );
                return Ok(());
            }
        };

        let open = jobs_where_slim(
            &self.client,
            self.base(),
            &format!("kind={ITEM_KIND}&status=open"),
            rule,
        )
        .await?;
        let held = held_by(&open, &seat);
        let room = decl.batch.saturating_sub(held);
        if room == 0 {
            tracing::debug!(rule, seat = %seat, held, "the seat's triage batch is full");
            return Ok(());
        }

        let page = get_json(
            &self.client,
            &format!(
                "{}/api/jobs?kind={ITEM_KIND}&status=open&unassigned_ready_step={TRIAGE}\
                 &order=oldest&limit={room}&offset=0",
                self.base()
            ),
            rule,
        )
        .await?;
        if page.get("unassigned_ready_step").and_then(Value::as_str) != Some(TRIAGE) {
            return Err(HandlerError::Downstream(format!(
                "GET /api/jobs did not answer as the exact-slug read (no \
                 `unassigned_ready_step: {TRIAGE}` in its envelope); read as the untriaged \
                 list it could hand the seat items already triaged"
            )));
        }
        let rows: Vec<Value> = rows_or_refuse(&page, "GET /api/jobs?unassigned_ready_step")
            .map_err(HandlerError::Downstream)?;

        let record = nomination_record(&seat, &decl, rule, at);
        let (mut landed, mut superseded) = (0usize, 0usize);
        let mut refused: Vec<String> = Vec::new();
        for row in rows.iter().take(room) {
            let (Some(job), Some(step)) =
                (row.get("id").and_then(Value::as_str), untriaged_step(row))
            else {
                continue;
            };
            match nominate(&self.client, self.base(), job, step, &record, rule).await {
                Ok(Nominated::Landed) => landed += 1,
                Ok(Nominated::Superseded) => superseded += 1,
                Err((permanent, why)) => {
                    let message = format!(
                        "{HANDLER}: nominated {landed} of the batch to {seat} before the door \
                         refused packet {job}: {why}"
                    );
                    if decl.stop_on_refusal {
                        return Err(if permanent {
                            HandlerError::Permanent(message)
                        } else {
                            HandlerError::Downstream(message)
                        });
                    }
                    refused.push(why);
                }
            }
        }
        tracing::info!(
            rule, seat = %seat, held, landed, superseded, refused = refused.len(),
            "untriaged backlog nominated to the seat at station {}", decl.station
        );
        if !refused.is_empty() {
            return Err(HandlerError::Downstream(format!(
                "{HANDLER}: nominated {landed} to {seat}; the door refused {}: {}",
                refused.len(),
                refused.join("; ")
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::listing_stub;
    use super::*;

    const RULE: &str = "untriaged-backlog-is-nominated-to-its-seat-hourly";

    fn args(batch: i64, stop: bool) -> Vec<(String, ArgValue)> {
        vec![
            ("station".into(), ArgValue::String("algedonic".into())),
            ("batch".into(), ArgValue::Int(batch)),
            ("stop_on_refusal".into(), ArgValue::Bool(stop)),
        ]
    }

    fn ctx() -> InvocationContext {
        InvocationContext {
            rule_name: RULE.into(),
            triggering_event_id: "tick-1".into(),
            triggering_topic: "schedule".into(),
            event_payload: json!({ "_at": "2026-11-28T04:00:00Z" }),
            event_timestamp: None,
        }
    }

    /// An open item as the slim listing answers it: `filed` completed
    /// and `triage` at `status`, held by `holder`.
    fn item(id: &str, status: &str, holder: Option<&str>) -> Value {
        json!({
            "id": id, "status": "open",
            "steps": [
                {"id": format!("{id}-filed"), "spec_slug": "filed", "status": "completed", "assignee_id": null},
                {"id": format!("{id}-triage"), "spec_slug": "triage", "status": status, "assignee_id": holder},
                {"id": format!("{id}-build"), "spec_slug": "build", "status": "pending", "assignee_id": null},
            ],
        })
    }

    /// The agents registry as it read on 2026-11-25.
    fn agents() -> Value {
        json!({"data": [
            {"id": "agent-claude", "stations": []},
            {"id": "agent-claude-b", "stations": ["algedonic"]},
            {"id": "agent-codex", "stations": ["engineering"]},
        ], "total": 3})
    }

    fn untriaged_page(rows: Vec<Value>) -> Value {
        let total = rows.len();
        json!({ "data": rows, "total": total, "unassigned_ready_step": "triage" })
    }

    #[test]
    fn the_declaration_is_a_station_a_bounded_batch_and_a_stop() {
        let d = declaration(&args(20, true)).expect("parses");
        assert_eq!(
            d,
            Declaration {
                station: "algedonic".into(),
                batch: 20,
                stop_on_refusal: true
            }
        );
        for bad in [0, -1, MAX_BATCH + 1] {
            assert!(
                matches!(
                    declaration(&args(bad, true)),
                    Err(HandlerError::Permanent(_))
                ),
                "batch {bad}"
            );
        }
        let mut stop_as_text = args(20, true);
        stop_as_text[2].1 = ArgValue::String("true".into());
        assert!(declaration(&stop_as_text).is_err());
        let mut blank = args(20, true);
        blank[0].1 = ArgValue::String(" ".into());
        assert!(declaration(&blank).is_err());
    }

    #[test]
    fn only_a_ready_triage_held_by_nobody_is_untriaged() {
        assert_eq!(untriaged_step(&item("a", "ready", None)), Some("a-triage"));
        assert_eq!(
            untriaged_step(&item("a", "ready", Some("agent-codex"))),
            None
        );
        assert_eq!(untriaged_step(&item("a", "completed", None)), None);
        let mut closed = item("a", "ready", None);
        closed["status"] = json!("closed");
        assert_eq!(untriaged_step(&closed), None);
    }

    #[test]
    fn the_seats_standing_batch_counts_only_its_ready_triages() {
        let items = vec![
            item("a", "ready", Some("agent-claude-b")),
            item("b", "ready", Some("agent-claude-b")),
            item("c", "active", Some("agent-claude-b")),
            item("d", "ready", Some("agent-codex")),
            item("e", "ready", None),
        ];
        assert_eq!(held_by(&items, "agent-claude-b"), 2);
        assert_eq!(held_by(&items, "agent-codex"), 1);
    }

    /// The finish line's mechanism: the oldest untriaged items are
    /// nominated to the seat, topping its standing batch up to `batch`
    /// and never past it.
    #[tokio::test]
    async fn the_oldest_untriaged_items_top_the_seats_batch_up() {
        let stub = listing_stub::serve(vec![
            ("/api/agents", agents()),
            (
                "/api/jobs?unassigned_ready_step=triage",
                untriaged_page(vec![
                    item("old-1", "ready", None),
                    item("old-2", "ready", None),
                ]),
            ),
            (
                "/api/jobs?full=false",
                json!({"data": [
                    item("held", "ready", Some("agent-claude-b")),
                    item("old-1", "ready", None),
                    item("old-2", "ready", None),
                    item("new", "ready", None),
                ], "total": 4}),
            ),
        ])
        .await;
        JobsNominateUntriagedBatch::new(stub.base.clone())
            .invoke(&args(3, true), &ctx())
            .await
            .expect("the batch lands");
        assert_eq!(
            stub.read_count(
                "/api/jobs?kind=backlog-item&status=open&unassigned_ready_step=triage\
                 &order=oldest&limit=2&offset=0"
            ),
            1,
            "one held, batch three: the read asks the two oldest"
        );
        let sent = stub.sent();
        assert_eq!(
            sent.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(),
            vec![
                "POST /api/jobs/old-1/steps/old-1-triage/nominate-if-unassigned",
                "POST /api/jobs/old-2/steps/old-2-triage/nominate-if-unassigned",
            ]
        );
        let record = &sent[0].1;
        assert_eq!(record["assignee_id"], "agent-claude-b");
        assert_eq!(record["by"], format!("rule:{RULE}"));
        assert_eq!(record["at"], "2026-11-28T04:00:00+00:00");
        assert!(
            record["why"]
                .as_str()
                .is_some_and(|w| w.contains("station algedonic") && w.contains("69461314")),
            "{record}"
        );
    }

    #[tokio::test]
    async fn a_full_batch_nominates_nothing_and_reads_no_page() {
        let stub = listing_stub::serve(vec![
            ("/api/agents", agents()),
            (
                "/api/jobs?full=false",
                json!({"data": [
                    item("a", "ready", Some("agent-claude-b")),
                    item("b", "ready", Some("agent-claude-b")),
                    item("c", "ready", None),
                ], "total": 3}),
            ),
        ])
        .await;
        JobsNominateUntriagedBatch::new(stub.base.clone())
            .invoke(&args(2, true), &ctx())
            .await
            .expect("nothing to do");
        assert!(stub.writes().is_empty(), "{:?}", stub.writes());
    }

    #[tokio::test]
    async fn a_page_that_is_not_the_exact_slug_read_is_refused() {
        let stub = listing_stub::serve(vec![
            ("/api/agents", agents()),
            (
                "/api/jobs?unassigned_ready_step=triage",
                json!({"data": [item("a", "ready", None)], "total": 1}),
            ),
            (
                "/api/jobs?full=false",
                json!({"data": [item("a", "ready", None)], "total": 1}),
            ),
        ])
        .await;
        let res = JobsNominateUntriagedBatch::new(stub.base.clone())
            .invoke(&args(5, true), &ctx())
            .await;
        assert!(matches!(res, Err(HandlerError::Downstream(_))), "{res:?}");
        assert!(stub.writes().is_empty());
    }

    #[tokio::test]
    async fn no_seat_nominates_nobody_and_an_empty_registry_is_refused() {
        let stub = listing_stub::serve(vec![("/api/agents", agents())]).await;
        let mut finance = args(5, true);
        finance[0].1 = ArgValue::String("finance".into());
        JobsNominateUntriagedBatch::new(stub.base.clone())
            .invoke(&finance, &ctx())
            .await
            .expect("left at its station");
        assert!(stub.writes().is_empty());

        let dark = listing_stub::serve(vec![("/api/agents", listing_stub::empty_listing())]).await;
        let res = JobsNominateUntriagedBatch::new(dark.base.clone())
            .invoke(&args(5, true), &ctx())
            .await;
        assert!(res.is_err(), "{res:?}");
        assert!(dark.writes().is_empty());
    }

    /// A refusal stops the batch and names how many landed before it.
    #[tokio::test]
    async fn the_first_refusal_stops_the_batch_and_names_what_landed() {
        use axum::{Router, extract::Path, http::StatusCode, routing::get, routing::post};
        use std::sync::{Arc, Mutex};
        let tried: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = tried.clone();
        let app = Router::new()
            .route("/api/agents", get(|| async { axum::Json(agents()) }))
            .route(
                "/api/jobs",
                get(
                    |q: axum::extract::Query<std::collections::HashMap<String, String>>| async move {
                        if q.contains_key("unassigned_ready_step") {
                            axum::Json(untriaged_page(vec![
                                item("a", "ready", None),
                                item("b", "ready", None),
                                item("c", "ready", None),
                            ]))
                        } else {
                            axum::Json(json!({"data": [], "total": 0}))
                        }
                    },
                ),
            )
            .route(
                "/api/jobs/{job}/steps/{step}/nominate-if-unassigned",
                post(move |Path((job, _step)): Path<(String, String)>| {
                    let seen = seen.clone();
                    async move {
                        seen.lock().unwrap().push(job.clone());
                        if job == "b" {
                            (StatusCode::UNPROCESSABLE_ENTITY, "refused".to_string())
                        } else {
                            (StatusCode::OK, "{}".to_string())
                        }
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let res = JobsNominateUntriagedBatch::new(format!("http://{addr}"))
            .invoke(&args(3, true), &ctx())
            .await;
        match res {
            Err(HandlerError::Permanent(why)) => {
                assert!(why.contains("nominated 1 of the batch"), "{why}");
                assert!(why.contains("packet b"), "{why}");
            }
            other => panic!("a refusal must stop the batch: {other:?}"),
        }
        assert_eq!(*tried.lock().unwrap(), vec!["a", "b"], "c is never tried");
    }

    /// The authored rule and this handler agree, read through the
    /// registry's own parser: a clock rule, hourly, whose args are this
    /// handler's declaration, naming the station the backlog-item
    /// protocol names as its owner.
    #[test]
    fn the_authored_rule_declares_what_this_handler_reads() {
        use boss_dispatcher::rules::{
            expr::{Context, NoHelpers, eval},
            registry::Registry,
        };
        let root = boss_testing::repo_root();
        let src = std::fs::read_to_string(root.join(format!("infra/dispatcher/rules/{RULE}.toml")))
            .expect("the rule file");
        let registry = Registry::from_toml(&src).expect("the rule parses");
        assert_eq!(registry.rules().len(), 1);
        let rule = &registry.rules()[0];
        assert_eq!(rule.name, RULE);
        assert_eq!(rule.do_steps[0].handler, HANDLER);
        assert!(rule.schedule().is_some(), "a clock rule, not a reaction");
        let payload = json!({});
        let values: Vec<(String, ArgValue)> = rule.do_steps[0]
            .args
            .iter()
            .map(|(k, e)| {
                let v = eval(
                    e,
                    &Context {
                        payload: &payload,
                        helpers: &NoHelpers,
                    },
                )
                .expect("an arg evaluates");
                (k.clone(), v)
            })
            .collect();
        let d = declaration(&values).expect("the authored args are a declaration");
        assert_eq!(d, declaration(&args(20, true)).expect("parses"));
        let station = std::fs::read_to_string(
            root.join(format!("infra/platform/stations/{}.toml", d.station)),
        )
        .expect("the station row");
        let owner = boss_jobs::registry::seedable_platform_workflows()
            .into_iter()
            .find(|w| w.kind == ITEM_KIND)
            .and_then(|w| {
                w.metadata
                    .get("owner")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .expect("the backlog-item protocol names its owner station");
        assert!(
            station.contains(&format!("id = \"{owner}\"")),
            "the station whose seat triages is the one the protocol says owns the backlog"
        );
    }

    /// The cascade graph draws what this handler writes: the same
    /// nomination door as the alarm rule's, so the same two marks.
    #[test]
    fn the_cascade_draws_what_this_handler_writes() {
        assert_eq!(
            crate::cascade::handler_emits().get(HANDLER).cloned(),
            Some(vec!["jobs.step.updated", "step.assigned.*"])
        );
    }
}
