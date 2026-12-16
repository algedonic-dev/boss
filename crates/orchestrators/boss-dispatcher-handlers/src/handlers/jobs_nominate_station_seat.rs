//! `jobs.nominate_station_seat` — an alarm's item is nominated to the
//! actor seated at the station that owns it (backlog 3eb9526b; design
//! 3f6b579f slice 5, "Alarms have a reader", decided by David
//! 2026-11-25).
//!
//! THE CASE. "Detection was not the gap; the reader was"
//! (`a-factory-idle-past-an-hour-alarms-the-owner.toml`, after the
//! 2026-11-17 stall). Every alarm rule files a backlog item whose first
//! open step, `triage`, is READY for the role `platform-admin` and
//! nobody's. A role-only ready step pages nobody (`messages.notify`
//! prefers a named assignee and has none), and the only reader of such
//! an item was the coordinator session — which had stopped. Measured on
//! the record: `dd89f9b1` (work-floor-unmet) urgent and unread from
//! 2026-10-22, IDLE `d1fe18c7` filed and read by no seat, and on
//! 2026-11-25 /work at 12 GB free, the gate's own minimum, with that
//! alarm still open. Twenty-three factory-idle items were filed, every
//! one with `triage` assigned to nobody.
//!
//! WHAT IT DOES. On `step.ready.task` for the alarm item's step (the
//! rule's `when` names the kind and the slug), it reads the packet and
//! the agents registry, and when
//!
//! - the packet is open and its recorded input lane
//!   (`boss_jobs::channels::RECORDED_KEY`) is one the rule declares —
//!   the machine filers' lanes, telemetry and pipeline failure;
//! - the step is still READY and held by nobody (a redelivery after a
//!   claim, or after a hand's nomination, changes nothing); and
//! - exactly ONE agent's row declares the rule's `station` among its
//!   `stations` — the seat that owns the concern, read from the same
//!   field `boss dispatch --next` reads a pull seat's stations from;
//!
//! it writes the `nomination_requested` record (who, why, by which
//! rule, at the firing's instant) and the assignee in one conditional
//! update. The assignment emits `step.assigned.task`, which `notify-assignee-on-step-assigned`
//! turns into a message to the seat, and a pull seat takes a step
//! nominated to it before anything else (`boss dispatch --next`).
//!
//! WHAT IT REFUSES TO GUESS. No seated agent, or more than one, is a
//! station whose reader the registry does not name: the step is left
//! at its station, and the journal says which. Choosing among several
//! seats would be the matchmaker this crate retired (e1eaf72b); the
//! decided design names ONE reader per concern, so two are a registry
//! defect to correct, not a tie to break.
//!
//! WHY THIS IS NOT THE MATCHMAKER BACK. `the_dispatcher_nominates_nobody`
//! (e1eaf72b) retired a capability pick that put a name on every ready
//! step it saw. This nominates only an alarm's item, only to the one
//! actor the registry seats at the station that owns it. The
//! nomination records its reason, and the step's role still decides
//! who may claim and complete it.

use async_trait::async_trait;
use boss_dispatcher::rules::expr::Value as ArgValue;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext, arg_string};
use serde_json::{Value, json};

use super::common::{
    StepEvent, api_client, dispatcher_actor_header, empty_roster_refusal, get_json, rows_or_refuse,
    sim_origin_value,
};

/// The handler's registered name.
pub const HANDLER: &str = "jobs.nominate_station_seat";

/// The rule's declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declaration {
    /// The station whose seated agent reads the item.
    pub station: String,
    /// The input lanes (`boss_jobs::channels` labels) whose items are
    /// alarms: what a machine filer stamps with `common::with_lane`.
    pub lanes: Vec<String>,
}

/// PURE: the rule's args, or the refusal naming the bad one.
pub fn declaration(args: &[(String, ArgValue)]) -> Result<Declaration, HandlerError> {
    let station = arg_string(args, "station")?.trim().to_string();
    if station.is_empty() {
        return Err(HandlerError::Permanent(format!(
            "{HANDLER}: `station` is empty — the rule must name the station whose seat reads \
             the item"
        )));
    }
    let lanes: Vec<String> = arg_string(args, "lanes")?
        .split(',')
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    if let Some(bad) = lanes
        .iter()
        .find(|l| boss_jobs::channels::InputChannel::parse(l).is_none())
    {
        return Err(HandlerError::Permanent(format!(
            "{HANDLER}: lane `{bad}` is not an input lane `boss_jobs::channels` declares"
        )));
    }
    if lanes.is_empty() {
        return Err(HandlerError::Permanent(format!(
            "{HANDLER}: `lanes` names no lane — an empty list would nominate nothing, ever"
        )));
    }
    Ok(Declaration { station, lanes })
}

/// Who sits at a station, as the agents registry declares it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Seat {
    /// Exactly one agent declares the station: its registered id.
    One(String),
    /// No agent declares it.
    Empty,
    /// Several do, by id: the registry names no single reader.
    Several(Vec<String>),
}

/// PURE: the agent seated at `station` — every row whose `stations`
/// holds the name, by its registered `id`.
pub fn seat_at(agents: &[Value], station: &str) -> Seat {
    let mut ids: Vec<String> = agents
        .iter()
        .filter(|a| {
            a.get("stations")
                .and_then(Value::as_array)
                .is_some_and(|s| s.iter().any(|n| n.as_str() == Some(station)))
        })
        .filter_map(|a| a.get("id").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    ids.sort();
    ids.dedup();
    match ids.len() {
        0 => Seat::Empty,
        1 => Seat::One(ids.remove(0)),
        _ => Seat::Several(ids),
    }
}

/// PURE: why the packet's step is NOT this rule's to nominate, or `None`
/// when it is — the packet open, filed in a declared lane, the step
/// still ready and held by nobody.
pub fn not_ours(job: &Value, step_id: &str, decl: &Declaration) -> Option<String> {
    let status = job.get("status").and_then(Value::as_str).unwrap_or("");
    if status != "open" {
        return Some(format!("the packet is {status:?}, not open"));
    }
    let lane = job
        .pointer(&format!("/metadata/{}", boss_jobs::channels::RECORDED_KEY))
        .and_then(Value::as_str)
        .unwrap_or("");
    if !decl.lanes.iter().any(|l| l == lane) {
        return Some(format!(
            "its input lane {lane:?} is not one this rule reads as an alarm"
        ));
    }
    let Some(step) = job
        .get("steps")
        .and_then(Value::as_array)
        .and_then(|steps| {
            steps
                .iter()
                .find(|s| s.get("id").and_then(Value::as_str) == Some(step_id))
        })
    else {
        return Some("the packet does not hold the step the event names".into());
    };
    let step_status = step.get("status").and_then(Value::as_str).unwrap_or("");
    if step_status != "ready" {
        return Some(format!("the step is {step_status:?}, no longer ready"));
    }
    if let Some(holder) = step
        .get("assignee_id")
        .and_then(Value::as_str)
        .filter(|h| !h.trim().is_empty())
    {
        return Some(format!("the step is already held by {holder}"));
    }
    None
}

/// PURE: the `nomination_requested` record, in `boss step nominate`'s
/// shape: who, why, by whom, and when — the firing's instant, never
/// this process's clock, and absent rather than invented.
pub fn nomination_record(
    seat: &str,
    station: &str,
    rule: &str,
    at: Option<chrono::DateTime<chrono::Utc>>,
) -> Value {
    let mut record = json!({
        "assignee_id": seat,
        "why": format!(
            "the alarm's reader: {seat} is the agent seated at station {station}, which owns \
             this concern (rule {rule}; design 3f6b579f slice 5, backlog 3eb9526b)"
        ),
        "by": format!("rule:{rule}"),
    });
    if let Some(at) = at {
        record["at"] = json!(at.to_rfc3339());
    }
    record
}

/// Who sits at `station`, read off the agents registry. An EMPTY read is
/// refused, never read as "nobody seated": every instance runs at least
/// one registered agent, so empty is a dark or narrowed registry, and
/// read as nobody it would leave every reader unnamed in silence. Shared
/// with `maintenance.sweep.judge`, which names a finding's reader the
/// same way (backlog 0f93c8d9).
pub(crate) async fn read_seat(
    client: &boss_core::machine_token::Client,
    base: &str,
    station: &str,
    handler: &str,
    rule: &str,
) -> Result<Seat, HandlerError> {
    let listing = get_json(client, &format!("{base}/api/agents"), rule).await?;
    let agents: Vec<Value> =
        rows_or_refuse(&listing, "GET /api/agents").map_err(HandlerError::Downstream)?;
    if agents.is_empty() {
        return Err(empty_roster_refusal(
            handler,
            "agents",
            "every instance runs at least one registered agent, so an empty read is a dark \
             or narrowed registry, and read as 'nobody seated' it would leave every alarm \
             unread in silence",
        ));
    }
    Ok(seat_at(&agents, station))
}

/// The conditional nomination door: `record` names the seat, and the
/// jobs API writes it with the holder in one update only while the step
/// is unassigned. `Ok(true)` when it landed, `Ok(false)` when the door
/// answered that a holder got there first (superseded), which is an
/// answer and not an error.
pub(crate) async fn nominate_if_unassigned(
    client: &boss_core::machine_token::Client,
    base: &str,
    job_id: &str,
    step_id: &str,
    record: &Value,
    rule: &str,
) -> Result<bool, HandlerError> {
    let url = format!("{base}/api/jobs/{job_id}/steps/{step_id}/nominate-if-unassigned");
    let response = client
        .post(&url)
        .header("x-boss-user", dispatcher_actor_header(rule))
        .header("x-sim-origin", sim_origin_value())
        .json(record)
        .send()
        .await
        .map_err(|error| HandlerError::Downstream(format!("POST {url}: {error}")))?;
    let status = response.status();
    if status.is_success() {
        return Ok(true);
    }
    let text = response.text().await.unwrap_or_default();
    if status == reqwest::StatusCode::CONFLICT
        && serde_json::from_str::<Value>(&text).is_ok_and(|body| {
            body["code"] == boss_jobs::step_release::AUTOMATIC_ASSIGNMENT_SUPERSEDED
        })
    {
        tracing::debug!(rule, packet = %job_id, step = %step_id, "automatic nomination superseded: {text}");
        return Ok(false);
    }
    let message = format!("POST {url} returned {status}: {text}");
    Err(if status == reqwest::StatusCode::UNPROCESSABLE_ENTITY {
        HandlerError::Permanent(message)
    } else {
        HandlerError::Downstream(message)
    })
}

pub struct JobsNominateStationSeat {
    client: boss_core::machine_token::Client,
    jobs_base: String,
}

impl JobsNominateStationSeat {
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

#[async_trait]
impl Handler for JobsNominateStationSeat {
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
        let ev = StepEvent::from_payload(&ctx.event_payload)?;
        // Named before it was ready: someone chose a reader already.
        if ev.assignee_id.is_some_and(|a| !a.trim().is_empty()) {
            return Ok(());
        }
        let job = super::common::get_row(
            &self.client,
            &format!("{}/api/jobs/{}", self.base(), ev.job_id),
            rule,
        )
        .await?;
        if let Some(why) = not_ours(&job, ev.step_id, &decl) {
            tracing::debug!(rule, packet = %ev.job_id, step = %ev.step_id, "left: {why}");
            return Ok(());
        }
        let seat = match read_seat(&self.client, self.base(), &decl.station, HANDLER, rule).await? {
            Seat::One(id) => id,
            Seat::Empty => {
                tracing::warn!(
                    rule, packet = %ev.job_id, station = %decl.station,
                    "left at its station: no agent row declares station {} among its \
                     `stations`, so this alarm has no seated reader",
                    decl.station
                );
                return Ok(());
            }
            Seat::Several(ids) => {
                tracing::warn!(
                    rule, packet = %ev.job_id, station = %decl.station,
                    "left at its station: {} agents declare station {} ({}), and one concern \
                     has one reader — correct the agents registry",
                    ids.len(),
                    decl.station,
                    ids.join(", ")
                );
                return Ok(());
            }
        };
        let record = nomination_record(&seat, &decl.station, rule, ctx.event_timestamp);
        if !nominate_if_unassigned(
            &self.client,
            self.base(),
            ev.job_id,
            ev.step_id,
            &record,
            rule,
        )
        .await?
        {
            return Ok(());
        }
        tracing::info!(
            rule, packet = %ev.job_id, step = %ev.step_id, seat = %seat,
            "nominated to the seat at station {}", decl.station
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::listing_stub;
    use super::*;

    const RULE: &str = "an-alarm-item-is-nominated-to-its-owning-seat";
    const JOB: &str = "11111111-1111-1111-1111-111111111111";
    const STEP: &str = "22222222-2222-2222-2222-222222222222";

    fn args() -> Vec<(String, ArgValue)> {
        vec![
            ("station".into(), ArgValue::String("algedonic".into())),
            (
                "lanes".into(),
                ArgValue::String("telemetry/monitoring,pipeline-failure".into()),
            ),
        ]
    }

    fn decl() -> Declaration {
        declaration(&args()).expect("the rule's own args parse")
    }

    fn ctx(assignee: Option<&str>) -> InvocationContext {
        InvocationContext {
            rule_name: RULE.into(),
            triggering_event_id: "evt-1".into(),
            triggering_topic: "step.ready.task".into(),
            event_payload: json!({
                "job_id": JOB, "step_id": STEP, "kind": "task",
                "subject_kind": "custom", "subject_id": "factory",
                "workflow_kind": "backlog-item", "spec_slug": "triage",
                "assignee_id": assignee, "metadata": {},
            }),
            event_timestamp: Some(
                chrono::DateTime::parse_from_rfc3339("2026-11-24T21:15:00Z")
                    .expect("a stamp")
                    .with_timezone(&chrono::Utc),
            ),
        }
    }

    /// The packet as the jobs API answers it: the FACTORY IDLE item's
    /// shape as filed on the record (lane telemetry/monitoring, `filed`
    /// completed, `triage` ready and nobody's).
    fn alarm(lane: &str, step_status: &str, holder: Option<&str>) -> Value {
        json!({
            "id": JOB, "status": "open", "priority": "urgent",
            "metadata": { "input_channel": lane },
            "steps": [
                {"id": "s-filed", "spec_slug": "filed", "status": "completed", "assignee_id": null},
                {"id": STEP, "spec_slug": "triage", "status": step_status, "assignee_id": holder},
            ],
        })
    }

    /// The agents registry as it read on 2026-11-25: one seat at
    /// `algedonic` (agent-claude-b), one at `engineering`, one at none.
    fn agents() -> Value {
        json!({"data": [
            {"id": "agent-claude", "aliases": ["claude@algedonic.dev"], "stations": []},
            {"id": "agent-claude-b", "aliases": ["claude-b@algedonic.dev"], "stations": ["algedonic"]},
            {"id": "agent-codex", "aliases": ["codex@algedonic.dev"], "stations": ["engineering"]},
        ], "total": 3})
    }

    fn handler(stub: &listing_stub::Stub) -> std::sync::Arc<JobsNominateStationSeat> {
        JobsNominateStationSeat::new(stub.base.clone())
    }

    #[test]
    fn the_declaration_names_a_station_and_known_lanes() {
        let d = decl();
        assert_eq!(d.station, "algedonic");
        assert_eq!(d.lanes, vec!["telemetry/monitoring", "pipeline-failure"]);
        let unknown = vec![
            ("station".into(), ArgValue::String("algedonic".into())),
            ("lanes".into(), ArgValue::String("telemetry".into())),
        ];
        assert!(
            matches!(declaration(&unknown), Err(HandlerError::Permanent(_))),
            "a lane the vocabulary does not declare would match nothing, silently"
        );
        let empty = vec![
            ("station".into(), ArgValue::String(" ".into())),
            ("lanes".into(), ArgValue::String("pipeline-failure".into())),
        ];
        assert!(matches!(
            declaration(&empty),
            Err(HandlerError::Permanent(_))
        ));
    }

    #[test]
    fn the_seat_is_the_one_agent_declaring_the_station() {
        let rows = agents()["data"].as_array().cloned().unwrap_or_default();
        assert_eq!(
            seat_at(&rows, "algedonic"),
            Seat::One("agent-claude-b".into())
        );
        assert_eq!(seat_at(&rows, "finance"), Seat::Empty);
        let mut two = rows.clone();
        two.push(json!({"id": "agent-other", "stations": ["algedonic"]}));
        assert_eq!(
            seat_at(&two, "algedonic"),
            Seat::Several(vec!["agent-claude-b".into(), "agent-other".into()])
        );
    }

    #[test]
    fn only_an_open_alarm_whose_step_is_still_ready_and_nobodys_is_ours() {
        let d = decl();
        assert_eq!(
            not_ours(&alarm("telemetry/monitoring", "ready", None), STEP, &d),
            None
        );
        assert_eq!(
            not_ours(&alarm("pipeline-failure", "ready", None), STEP, &d),
            None
        );
        assert!(
            not_ours(&alarm("user-feedback", "ready", None), STEP, &d).is_some(),
            "a person's report is not an alarm"
        );
        assert!(not_ours(&alarm("telemetry/monitoring", "active", None), STEP, &d).is_some());
        assert!(
            not_ours(
                &alarm("telemetry/monitoring", "ready", Some("agent-codex")),
                STEP,
                &d
            )
            .is_some(),
            "a hand's nomination stands"
        );
        let mut closed = alarm("telemetry/monitoring", "ready", None);
        closed["status"] = json!("closed");
        assert!(not_ours(&closed, STEP, &d).is_some());
        assert!(not_ours(&alarm("telemetry/monitoring", "ready", None), "other", &d).is_some());
    }

    /// The finish line's first clause: the alarm's item has a nominated
    /// actor and its reason through one conditional write.
    #[tokio::test]
    async fn an_alarm_item_is_nominated_to_the_seat_at_its_owning_station() {
        let stub = listing_stub::serve(vec![
            (
                "/api/jobs/11111111-1111-1111-1111-111111111111",
                alarm("telemetry/monitoring", "ready", None),
            ),
            ("/api/agents", agents()),
        ])
        .await;
        handler(&stub)
            .invoke(&args(), &ctx(None))
            .await
            .expect("the nomination lands");
        let sent = stub.sent();
        assert_eq!(sent.len(), 1, "{sent:#?}");
        assert_eq!(
            sent[0].0,
            format!("POST /api/jobs/{JOB}/steps/{STEP}/nominate-if-unassigned")
        );
        let record = &sent[0].1;
        assert_eq!(record["assignee_id"], "agent-claude-b");
        assert_eq!(record["by"], format!("rule:{RULE}"));
        assert_eq!(record["at"], "2026-11-24T21:15:00+00:00");
        assert!(
            record["why"]
                .as_str()
                .is_some_and(|w| w.contains("station algedonic")),
            "{record}"
        );
    }

    #[tokio::test]
    async fn a_step_named_before_it_was_ready_is_left_without_a_read() {
        let stub = listing_stub::serve(vec![]).await;
        handler(&stub)
            .invoke(&args(), &ctx(Some("agent-codex")))
            .await
            .expect("nothing to do");
        assert!(stub.writes().is_empty());
        assert_eq!(stub.read_count(&format!("/api/jobs/{JOB}")), 0);
    }

    #[tokio::test]
    async fn no_seat_or_two_seats_nominate_nobody() {
        for station in ["finance", "both"] {
            let mut rows = agents();
            if station == "both"
                && let Some(data) = rows["data"].as_array_mut()
            {
                data.push(json!({"id": "agent-other", "stations": ["both"]}));
                data.push(json!({"id": "agent-third", "stations": ["both"]}));
            }
            let stub = listing_stub::serve(vec![
                (
                    "/api/jobs/11111111-1111-1111-1111-111111111111",
                    alarm("telemetry/monitoring", "ready", None),
                ),
                ("/api/agents", rows),
            ])
            .await;
            let a = vec![
                ("station".into(), ArgValue::String(station.into())),
                (
                    "lanes".into(),
                    ArgValue::String("telemetry/monitoring".into()),
                ),
            ];
            handler(&stub)
                .invoke(&a, &ctx(None))
                .await
                .expect("left at its station, not an error");
            assert!(stub.writes().is_empty(), "{station}: {:?}", stub.writes());
        }
    }

    #[tokio::test]
    async fn an_empty_or_dark_agents_read_is_refused_not_read_as_nobody() {
        for body in [listing_stub::empty_listing(), listing_stub::no_data_array()] {
            let stub = listing_stub::serve(vec![
                (
                    "/api/jobs/11111111-1111-1111-1111-111111111111",
                    alarm("telemetry/monitoring", "ready", None),
                ),
                ("/api/agents", body),
            ])
            .await;
            let res = handler(&stub).invoke(&args(), &ctx(None)).await;
            assert!(res.is_err(), "{res:?}");
            assert!(stub.writes().is_empty());
        }
    }

    /// The authored rule and this handler agree, read through the
    /// registry's own parser: its `when` admits the alarm item's triage
    /// step and nothing else of the kind, its args are this handler's
    /// declaration, and the station it names is a station of the tree
    /// that the backlog-item protocol names as its owner.
    #[test]
    fn the_authored_rule_declares_what_this_handler_reads() {
        use boss_dispatcher::rules::{
            expr::{Context, NoHelpers, eval},
            registry::Registry,
        };
        let root = boss_testing::repo_root();
        let src = std::fs::read_to_string(
            root.join("infra/dispatcher/rules/an-alarm-item-is-nominated-to-its-owning-seat.toml"),
        )
        .expect("the rule file");
        let registry = Registry::from_toml(&src).expect("the rule parses");
        assert_eq!(registry.rules().len(), 1);
        let rule = &registry.rules()[0];
        assert_eq!(rule.name, RULE);
        assert_eq!(rule.do_steps[0].handler, HANDLER);
        let when = rule.when.as_ref().expect("the rule names its step");
        let admits = |slug: &str| {
            let mut payload = ctx(None).event_payload;
            payload["spec_slug"] = json!(slug);
            eval(
                when,
                &Context {
                    payload: &payload,
                    helpers: &NoHelpers,
                },
            )
            .expect("the when evaluates")
            .as_bool()
                == Some(true)
        };
        assert!(admits("triage"));
        assert!(
            !admits("build"),
            "only the item's first step is the reader's"
        );
        let payload = ctx(None).event_payload;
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
        assert_eq!(d, decl());
        let station = std::fs::read_to_string(
            root.join(format!("infra/platform/stations/{}.toml", d.station)),
        )
        .expect("the station row");
        assert!(station.contains(&format!("name = \"{}\"", d.station)));
        let owner = boss_jobs::registry::seedable_platform_workflows()
            .into_iter()
            .find(|w| w.kind == "backlog-item")
            .and_then(|w| {
                w.metadata
                    .get("owner")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .expect("the backlog-item protocol names its owner station");
        assert!(
            station.contains(&format!("id = \"{owner}\"")),
            "the station whose seat reads the item is the one the protocol says owns it"
        );
    }

    /// The cascade graph draws what this handler writes: the nomination
    /// updates the step and changes its assignee, emitting the
    /// `step.assigned.<kind>` marker the notifier
    /// listens on. Gate 126c846b went red on `cascade_handlers_match_rules`
    /// because the handler shipped without this entry (run 66050260).
    #[test]
    fn the_cascade_draws_what_this_handler_writes() {
        assert_eq!(
            crate::cascade::handler_emits().get(HANDLER).cloned(),
            Some(vec!["jobs.step.updated", "step.assigned.*"])
        );
    }
}
