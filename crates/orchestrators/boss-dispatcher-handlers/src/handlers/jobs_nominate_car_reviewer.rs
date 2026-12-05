//! `jobs.nominate_car_reviewer` — a held or landed car's review is
//! nominated by rule to an eligible agent that did not build it, and a
//! car no agent may review raises ONE alarm naming its builders and what
//! would satisfy it (backlog 95f660c1, slice 2 of design 3f6b579f,
//! decided by David 2026-11-25).
//!
//! THE CASE. Held cars went 14 to 17 on the evening of 2026-11-24 and
//! 17 to 24 overnight to 2026-11-25, and reviews moved only when an
//! order listed cars by hand. Measured again on 2026-11-28: six or seven
//! held cars stood at the dock with no reviewer dispatched (b13b8de9,
//! 0966b9e0, 909a8593, 9c4ec971, 7d6b1f68, 0789df44), and review steps
//! sat nominated to a seat the doors would refuse.
//!
//! THE JUDGEMENT IS NOT THIS FILE'S. `boss_jobs::review_nominee::nominate`
//! (car 1dbe5d7b, landed at 4053a538e; hardened by dbdd8d76) decides who
//! may be nominated by the review door's own predicates: factory
//! rotation, never a builder in any spelling the registry ties to it
//! (MIXED AUTHORSHIP excludes both `built_by` and the builder run's
//! agent), the step's pinned executor demand, and — for the held
//! `review` — the release door's provenance check. This handler only
//! reads what that function needs, fresh, and writes what it concluded:
//!
//! - `Nominate`: the `nomination_requested` record and the assignee in
//!   one conditional write (`nominate-if-unassigned`, the door
//!   `jobs.nominate_station_seat` uses), so a hand that named a reviewer
//!   first wins and this write is superseded, never an overwrite.
//! - `NoneEligible` (the third-principal case): one telemetry alarm per
//!   car, deduplicated by the alarm staying open
//!   (`alarm_item::raise`), naming the car, its builders and the
//!   requirement the function wrote. The telemetry lane is what
//!   `an-alarm-item-is-nominated-to-its-owning-seat` reads, so the alarm
//!   reaches the seat that owns factory health (slice 5).
//!
//! WHEN IT FIRES. Two rules name this handler. `step.ready.*` on a
//! ship-a-change reviewer step catches the `landed-review` opening and a
//! `review` that was already held when it became ready. A car's hold is
//! a later metadata merge onto `review` (`jobs.auto_park`'s
//! `hold_write`), so the second rule fires on `jobs.step.updated` of a
//! `review` carrying `hold_sha`, which the auto-park's bound hold writes
//! beside `hold`.
//!
//! WHAT IT REFUSES TO LOOP ON. A step this handler already nominated
//! (a nomination whose `by` names one of [`RULES`]) is left: if it
//! stands ready and nobody's again, the stranded-review return
//! (`a-stranded-review-nomination-returns-to-its-station`) put it back
//! after two unclaimed hours, and nominating the same first eligible row
//! again would undo that rule every two hours. The return RETRACTS
//! `nomination_requested` and keeps a copy in its note, and its own step
//! PUT fires this rule again, so the nomination is read from both places
//! (review 3c6ed082). The note holds the LAST return only: a hand that
//! nominates after ours, and whose nomination is returned too, buys one
//! more from this rule, so a repeat always costs a hand's act. A step
//! left here waits at its station for a pull, and the unheld-review
//! watch alarms it on its bound. Every refusal to judge (`nominate`'s
//! `Err`: no hold, a held step, an unread builder run, an incoherent
//! roster) writes nothing.
//!
//! WHY THIS IS NOT THE MATCHMAKER BACK (`the_dispatcher_nominates_nobody`,
//! e1eaf72b). It nominates only a car's review, only to a row the review
//! doors would admit, never the car's builder, with the reason recorded;
//! the step's role and executor demand still decide who may claim it.
//! It writes no `automatic_assignment` key.

use async_trait::async_trait;
use boss_dispatcher::rules::expr::Value as ArgValue;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext, arg_string};
use boss_jobs::channels::InputChannel;
use boss_jobs::registry::WorkflowSpec;
use boss_jobs::review_nominee::{Nomination, REFUSED_BOUND, nominate};
use serde_json::{Value, json};
use std::sync::Arc;

use super::alarm_item::{self, Occurrence};
use super::common::{
    api_client, dispatcher_actor_header, empty_roster_refusal, get_json, jobs_where_slim,
    owner_for_filing, sim_origin_value, with_lane,
};
use super::jobs_return_stranded_review::NOTE_KEY as RETURN_NOTE;

/// The handler's registered name.
pub const HANDLER: &str = "jobs.nominate_car_reviewer";

/// The rules that invoke this handler. A nomination whose `by` names one
/// of them is this handler's own ([`nominated_by_rule`]).
pub const RULES: [&str; 2] = [
    "a-car-review-is-nominated-by-rule-when-it-opens",
    "a-held-car-review-is-nominated-when-its-hold-is-placed",
];

/// The alarm's dedup key: the car it is about, one open alarm per car.
pub const ALARM_KEY: &str = "review_unstaffed_car";

/// The workflow kind whose review steps this handler nominates.
const CAR_KIND: &str = "ship-a-change";

fn text<'a>(v: &'a Value, pointer: &str) -> &'a str {
    v.pointer(pointer).and_then(Value::as_str).unwrap_or("")
}

/// PURE: why the triggering event needs no read at all, or `None`. The
/// payload is the step as written (`jobs.step.updated`) or as it became
/// ready (`step.ready.*`): a step someone holds, or one no longer ready,
/// is not this rule's to nominate.
pub fn left_by_payload(payload: &Value) -> Option<String> {
    let holder = text(payload, "/assignee_id").trim();
    if !holder.is_empty() {
        return Some(format!("the step is already held by {holder}"));
    }
    match payload.get("status").and_then(Value::as_str) {
        None | Some("ready") => None,
        Some(other) => Some(format!("the step is {other:?}, not ready")),
    }
}

/// PURE: is `step`'s nomination this handler's own — the one standing,
/// or the one the stranded-review return last retracted into its note?
pub fn nominated_by_rule(step: &Value) -> bool {
    let returned = format!("/metadata/{RETURN_NOTE}/nomination/by");
    ["/metadata/nomination_requested/by", returned.as_str()]
        .iter()
        .any(|at| {
            let by = text(step, at);
            RULES.iter().any(|rule| by == format!("rule:{rule}"))
        })
}

/// PURE: the `nomination_requested` record, in `boss step nominate`'s
/// shape — who, why, by which rule, and the firing's instant (absent
/// rather than invented). It names the first [`REFUSED_BOUND`] eligible
/// rows and counts the rest: the door refuses a record over 4096 bytes.
pub fn nomination_record(
    agent: &str,
    eligible: &[String],
    car_id: &str,
    slug: &str,
    rule: &str,
    at: Option<chrono::DateTime<chrono::Utc>>,
) -> Value {
    let short = car_id.get(..8).unwrap_or(car_id);
    let mut named = eligible
        .iter()
        .take(REFUSED_BOUND)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    if eligible.len() > REFUSED_BOUND {
        named.push_str(&format!(" and {} more", eligible.len() - REFUSED_BOUND));
    }
    let mut record = json!({
        "assignee_id": agent,
        "why": format!(
            "car {short}'s `{slug}` reviewer, by rule: {agent} is the first of the {} \
             registry row(s) the review doors admit ({named}), none of which built the car \
             (rule {rule}; design 3f6b579f slice 2, backlog 95f660c1)",
            eligible.len()
        ),
        "by": format!("rule:{rule}"),
    });
    if let Some(at) = at {
        record["at"] = json!(at.to_rfc3339());
    }
    record
}

pub struct JobsNominateCarReviewer {
    client: boss_core::machine_token::Client,
    jobs_base: String,
    owner: Arc<dyn boss_core::platform_owner::PlatformOwner>,
}

impl JobsNominateCarReviewer {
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

    async fn get(&self, path: &str, rule: &str) -> Result<Value, HandlerError> {
        get_json(&self.client, &format!("{}{path}", self.base()), rule).await
    }

    /// One packet, refusing a body that is not one (backlog 602640e1):
    /// a car read as "not a car" was left without a word.
    async fn job(&self, id: &str, rule: &str) -> Result<Value, HandlerError> {
        super::common::get_row(
            &self.client,
            &format!("{}/api/jobs/{id}", self.base()),
            rule,
        )
        .await
    }

    async fn post_nomination(
        &self,
        job_id: &str,
        step_id: &str,
        record: &Value,
        rule: &str,
    ) -> Result<bool, HandlerError> {
        let url = format!(
            "{}/api/jobs/{job_id}/steps/{step_id}/nominate-if-unassigned",
            self.base()
        );
        let response = self
            .client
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
            return Ok(false);
        }
        let message = format!("POST {url} returned {status}: {text}");
        Err(if status == reqwest::StatusCode::UNPROCESSABLE_ENTITY {
            HandlerError::Permanent(message)
        } else {
            HandlerError::Downstream(message)
        })
    }
}

#[async_trait]
impl Handler for JobsNominateCarReviewer {
    fn name(&self) -> &'static str {
        HANDLER
    }

    async fn invoke(
        &self,
        args: &[(String, ArgValue)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let rule = ctx.rule_name.as_str();
        let station = arg_string(args, "station")?.trim().to_string();
        if station.is_empty() {
            return Err(HandlerError::Permanent(format!(
                "{HANDLER}: `station` is empty — the rule must name the station whose seat \
                 reads a car no agent may review"
            )));
        }
        let payload = &ctx.event_payload;
        let (job_id, step_id) = (text(payload, "/job_id"), text(payload, "/step_id"));
        if job_id.is_empty() || step_id.is_empty() {
            return Err(HandlerError::Permanent(format!(
                "{HANDLER}: the event names no job_id and step_id"
            )));
        }
        if let Some(why) = left_by_payload(payload) {
            tracing::debug!(rule, packet = %job_id, step = %step_id, "left: {why}");
            return Ok(());
        }
        // THE CAR AS IT STANDS NOW: the event's row may be a write behind.
        let car = self.job(job_id, rule).await?;
        if text(&car, "/kind") != CAR_KIND
            || text(&car, "/status") != "open"
            || !matches!(text(&car, "/partition"), "" | "real")
        {
            return Ok(());
        }
        let Some(step) = car
            .get("steps")
            .and_then(Value::as_array)
            .and_then(|steps| steps.iter().find(|s| text(s, "/id") == step_id))
        else {
            return Ok(());
        };
        let slug = text(step, "/spec_slug");
        if nominated_by_rule(step) {
            tracing::debug!(
                rule, packet = %job_id, step = %step_id,
                "left: this rule's own nomination; a return to its station stands"
            );
            return Ok(());
        }
        let builder_run = match boss_jobs::car_release::builder_run(&car) {
            Some(run) => Some(self.job(run, rule).await?),
            None => None,
        };
        let listing = self.get("/api/agents", rule).await?;
        let agents = boss_jobs::car_release::agents_snapshot(Some(listing))
            .map_err(|e| HandlerError::Downstream(format!("GET /api/agents: {e}")))?;
        if agents.is_empty() {
            return Err(empty_roster_refusal(
                HANDLER,
                "agents",
                "every instance runs at least one registered agent, so an empty read is a dark \
                 or narrowed registry, and read as 'nobody eligible' it would alarm every car",
            ));
        }
        let version = car
            .get("workflow_version")
            .and_then(Value::as_i64)
            .ok_or_else(|| {
                HandlerError::Downstream(format!("car {job_id} names no workflow_version"))
            })?;
        let spec_body = self
            .get(
                &format!("/api/workflows/{CAR_KIND}/versions/{version}"),
                rule,
            )
            .await?;
        let spec: WorkflowSpec = serde_json::from_value(spec_body)
            .map_err(|e| HandlerError::Downstream(format!("decode {CAR_KIND}@{version}: {e}")))?;
        let demand = boss_jobs::step_executor::demanded_by(&spec, Some(slug));
        let verdict = match nominate(&car, slug, builder_run.as_ref(), &agents, &demand) {
            Ok(verdict) => verdict,
            Err(why) => {
                tracing::debug!(rule, packet = %job_id, step = %step_id, "left unjudged: {why}");
                return Ok(());
            }
        };
        match verdict {
            Nomination::Nominate { agent, eligible } => {
                let record =
                    nomination_record(&agent, &eligible, job_id, slug, rule, ctx.event_timestamp);
                if self.post_nomination(job_id, step_id, &record, rule).await? {
                    tracing::info!(
                        rule, packet = %job_id, step = %step_id, nominee = %agent,
                        "car review nominated by rule"
                    );
                }
                Ok(())
            }
            Nomination::NoneEligible {
                builders,
                requirement,
                refused,
            } => {
                let alarms = jobs_where_slim(
                    &self.client,
                    self.base(),
                    &format!("kind=backlog-item&status=open&metadata_has={ALARM_KEY}"),
                    rule,
                )
                .await?;
                let open = alarm_item::open_item(&alarms, ALARM_KEY, job_id);
                let short = job_id.get(..8).unwrap_or(job_id);
                let occurrence = match ctx.event_timestamp {
                    Some(at) => Occurrence::new(at.to_rfc3339(), &requirement),
                    None => Occurrence::unstamped(&requirement),
                };
                let body = json!({
                    "kind": "backlog-item",
                    "title": format!(
                        "NO ELIGIBLE REVIEWER: car {short} ({}) `{slug}`, built by {}",
                        text(&car, "/metadata/branch"),
                        builders.join(", ")
                    ),
                    "subject": {"subject_kind": "custom", "id": station},
                    "owner_id": owner_for_filing(self.owner.as_ref(), rule).await,
                    "priority": "urgent",
                    "status": "open",
                    "tags": [],
                    "metadata": with_lane(json!({
                        "area": "dispatcher",
                        "scope": "review-unstaffed",
                        ALARM_KEY: job_id,
                        "step": step_id,
                        "review_step": slug,
                        "builders": builders,
                        "requirement": requirement,
                        "refused": refused,
                    }), InputChannel::Telemetry),
                });
                alarm_item::raise(
                    &self.client,
                    self.base(),
                    open,
                    body,
                    &occurrence,
                    Default::default(),
                    rule,
                )
                .await?;
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::jobs_reclaim_abandoned_step::release_put;
    use super::super::jobs_return_stranded_review;
    use super::super::listing_stub;
    use super::*;

    const CAR: &str = "c0ffee00-0000-4000-8000-000000000000";
    const STEP: &str = "00000000-0000-4000-8000-000000000003";
    const RUN: &str = "b0b0b0b0-0000-4000-8000-000000000000";
    const CAR_PATH: &str = "/api/jobs/c0ffee00-0000-4000-8000-000000000000";
    const RUN_PATH: &str = "/api/jobs/b0b0b0b0-0000-4000-8000-000000000000";
    const SPEC_PATH: &str = "/api/workflows/ship-a-change/versions/7";
    const ALARMS: &str =
        "/api/jobs?kind=backlog-item&status=open&metadata_has=review_unstaffed_car";
    const NOMINATE: &str = "POST /api/jobs/c0ffee00-0000-4000-8000-000000000000/steps/00000000-0000-4000-8000-000000000003/nominate-if-unassigned";

    fn args() -> Vec<(String, ArgValue)> {
        vec![("station".into(), ArgValue::String("algedonic".into()))]
    }

    fn ctx(rule: &str, payload: Value) -> InvocationContext {
        InvocationContext {
            rule_name: rule.into(),
            triggering_event_id: "evt-1".into(),
            triggering_topic: "jobs.step.updated".into(),
            event_payload: payload,
            event_timestamp: Some(
                chrono::DateTime::parse_from_rfc3339("2026-11-28T06:00:00Z")
                    .expect("a stamp")
                    .with_timezone(&chrono::Utc),
            ),
        }
    }

    fn event() -> Value {
        json!({"job_id": CAR, "step_id": STEP, "spec_slug": "review", "status": "ready",
               "assignee_id": null, "metadata": {"hold_sha": "abc"}})
    }

    /// The review step as ship-a-change projects it, HELD for a
    /// trust-boundary review unless `extra` says otherwise.
    fn review(slug: &str, extra: Value) -> Value {
        let title = if slug == "landed-review" {
            boss_jobs::car::LANDED_REVIEW
        } else {
            boss_jobs::car::REVIEW
        };
        let mut metadata = json!({
            "authority_role": "platform-admin",
            "agent_profile": "reviewer", "agent_model": "opus-5-5",
            "agent_budget_usd": 3.0, "agent_effort": "high",
            "hold": "trust-boundary car (area policy): waits for its adversarial review",
            "hold_sha": "abc"
        });
        if let (Some(m), Some(e)) = (metadata.as_object_mut(), extra.as_object()) {
            for (k, v) in e {
                if v.is_null() {
                    m.remove(k);
                } else {
                    m.insert(k.clone(), v.clone());
                }
            }
        }
        json!({"id": STEP, "spec_slug": slug, "title": title, "status": "ready",
               "assignee_id": null, "metadata": metadata})
    }

    fn car(built_by: Option<&str>, step: Value) -> Value {
        let mut metadata = json!({"branch": "feat/x", "agent_run": RUN});
        if let Some(b) = built_by {
            metadata["built_by"] = json!(b);
        }
        json!({"id": CAR, "kind": "ship-a-change", "status": "open", "partition": "real",
               "workflow_version": 7, "metadata": metadata, "steps": [step]})
    }

    fn run(agent: &str) -> Value {
        json!({"id": RUN, "kind": "agent-run", "metadata": {"agent": agent}})
    }

    /// The registry as it reads live on 2026-11-25, every row in
    /// rotation unless a test turns one off.
    fn agents(off: &[&str]) -> Value {
        let rows: Vec<Value> = [
            ("agent-claude", "claude@algedonic.dev", "opus", "opus-5-5"),
            (
                "agent-claude-b",
                "claude-b@algedonic.dev",
                "opus",
                "opus-5-5",
            ),
            ("agent-codex", "codex@algedonic.dev", "sol", "gpt-6.1-sol"),
        ]
        .iter()
        .map(|(id, alias, class, model)| {
            json!({"id": id, "aliases": [alias], "role": "platform-admin",
                   "model_class": class, "default_model": model,
                   "factory_rotation": !off.contains(id)})
        })
        .collect();
        json!({"data": rows, "total": rows.len()})
    }

    /// ship-a-change's two review steps as the pinned version declares
    /// them: `executor = "model:opus|sol"`.
    fn spec() -> Value {
        let step = |title: &str| boss_jobs::registry::StepSpec {
            title: title.into(),
            kind: "sign-off".into(),
            ready_when: "true".into(),
            executor: Some("model:opus|sol".into()),
            ..Default::default()
        };
        let mut spec = boss_jobs::registry::WorkflowSpec::platform_seed(
            "ship-a-change",
            "Ship a change",
            "engineering",
            vec!["custom".into()],
            vec![step("review"), step("landed-review")],
        );
        spec.version = 7;
        serde_json::to_value(spec).expect("a spec serialises")
    }

    async fn serve(
        car: Value,
        run: Value,
        agents: Value,
        alarms: Vec<Value>,
    ) -> listing_stub::Stub {
        let total = alarms.len();
        listing_stub::serve(vec![
            (CAR_PATH, car),
            (RUN_PATH, run),
            ("/api/agents", agents),
            (SPEC_PATH, spec()),
            (ALARMS, json!({"data": alarms, "total": total})),
        ])
        .await
    }

    fn handler(stub: &listing_stub::Stub) -> Arc<JobsNominateCarReviewer> {
        JobsNominateCarReviewer::new(
            stub.base.clone(),
            Arc::new(boss_core::platform_owner::Fixed("emp-owner".into())),
        )
    }

    /// The writes the stub accepted, as `(METHOD /path, body)`.
    async fn fire(stub: &listing_stub::Stub, rule: &str) -> Vec<(String, Value)> {
        handler(stub)
            .invoke(&args(), &ctx(rule, event()))
            .await
            .expect("the handler judges the car");
        stub.sent()
    }

    /// SINGLE AUTHOR: a car held for review is nominated, without any
    /// order, to the first row the doors admit — never its builder.
    #[tokio::test]
    async fn a_held_single_author_car_is_nominated_to_a_row_that_did_not_build_it() {
        let stub = serve(
            car(Some("agent-claude"), review("review", json!({}))),
            run("agent-claude"),
            agents(&[]),
            vec![],
        )
        .await;
        let sent = fire(&stub, RULES[1]).await;
        assert_eq!(sent.len(), 1, "{sent:#?}");
        assert_eq!(sent[0].0, NOMINATE);
        let record = &sent[0].1;
        assert_eq!(record["assignee_id"], "agent-claude-b");
        assert_eq!(record["by"], format!("rule:{}", RULES[1]));
        assert_eq!(record["at"], "2026-11-28T06:00:00+00:00");
        assert!(
            record["why"]
                .as_str()
                .is_some_and(|w| w.contains("agent-claude-b, agent-codex")),
            "{record}"
        );
    }

    /// MIXED AUTHORSHIP: `built_by` names one agent and the builder run
    /// another (a repair re-stamped it); neither is nominated.
    #[tokio::test]
    async fn a_mixed_author_cars_landed_review_skips_both_builders() {
        let stub = serve(
            car(
                Some("agent-claude-b"),
                review("landed-review", json!({"hold": null, "hold_sha": null})),
            ),
            run("claude@algedonic.dev"),
            agents(&[]),
            vec![],
        )
        .await;
        let sent = fire(&stub, RULES[0]).await;
        assert_eq!(sent.len(), 1, "{sent:#?}");
        assert_eq!(sent[0].0, NOMINATE);
        assert_eq!(sent[0].1["assignee_id"], "agent-codex");
    }

    /// TRUST BOUNDARY: an UNHELD pre-board review is owed by nobody, so
    /// nothing is written; a held one whose pinned provenance asks a
    /// FORMAL executor no door can attest raises one alarm naming the
    /// builder and the requirement, and a second firing adds no second.
    #[tokio::test]
    async fn a_trust_boundary_car_with_no_eligible_reviewer_raises_exactly_one_alarm() {
        let unheld = serve(
            car(
                Some("agent-claude"),
                review("review", json!({"hold": null, "hold_sha": null})),
            ),
            run("agent-claude"),
            agents(&[]),
            vec![],
        )
        .await;
        assert!(fire(&unheld, RULES[0]).await.is_empty());

        let verified = || {
            car(
                Some("agent-codex"),
                review("review", json!({"agent_executor_provenance": "verified"})),
            )
        };
        let stub = serve(verified(), run("agent-codex"), agents(&[]), vec![]).await;
        let sent = fire(&stub, RULES[1]).await;
        assert_eq!(sent.len(), 1, "{sent:#?}");
        assert_eq!(sent[0].0, "POST /api/jobs");
        let alarm = &sent[0].1;
        assert_eq!(alarm["priority"], "urgent");
        assert!(
            alarm["title"]
                .as_str()
                .is_some_and(|t| t.contains("agent-codex")),
            "{alarm}"
        );
        let md = &alarm["metadata"];
        assert_eq!(md[ALARM_KEY], CAR);
        assert_eq!(md["builders"], json!(["agent-codex"]));
        assert_eq!(md["input_channel"], "telemetry/monitoring");
        assert!(
            md["requirement"]
                .as_str()
                .is_some_and(|r| r.contains("provenance") && r.contains("agent-codex")),
            "{md}"
        );

        let open = json!({"id": "alarm-1", "status": "open", "metadata": {ALARM_KEY: CAR}});
        let again = serve(verified(), run("agent-codex"), agents(&[]), vec![open]).await;
        assert!(
            fire(&again, RULES[1]).await.is_empty(),
            "the open alarm already reports this car"
        );
    }

    /// No row in rotation but the builder: the third-principal case.
    #[tokio::test]
    async fn a_car_only_its_builder_could_review_names_the_builder() {
        let stub = serve(
            car(Some("agent-codex"), review("review", json!({}))),
            run("agent-codex"),
            agents(&["agent-claude", "agent-claude-b"]),
            vec![],
        )
        .await;
        let sent = fire(&stub, RULES[0]).await;
        assert_eq!(sent.len(), 1, "{sent:#?}");
        assert_eq!(sent[0].0, "POST /api/jobs");
        let refused = sent[0].1["metadata"]["refused"].as_array().cloned();
        assert_eq!(refused.map(|r| r.len()), Some(3));
    }

    #[tokio::test]
    async fn a_held_step_or_one_this_rule_nominated_before_is_left() {
        let stub = listing_stub::serve(vec![]).await;
        let mut held = event();
        held["assignee_id"] = json!("agent-codex");
        handler(&stub)
            .invoke(&args(), &ctx(RULES[1], held))
            .await
            .expect("nothing to do");
        assert!(stub.writes().is_empty());
        assert_eq!(stub.read_count(CAR_PATH), 0, "a held step costs no read");

        // Nominated by this rule and put back to nobody's by a door that
        // leaves the record standing.
        let before = review(
            "review",
            json!({"nomination_requested": {"assignee_id": "agent-claude-b",
                    "by": format!("rule:{}", RULES[1]), "why": "w"}}),
        );
        let stub = serve(
            car(Some("agent-claude"), before),
            run("agent-claude"),
            agents(&[]),
            vec![],
        )
        .await;
        assert!(fire(&stub, RULES[1]).await.is_empty());
    }

    /// `step` nominated with `record`, then put back by the stranded-
    /// review return: ITS two writes, not a copy of them, so this state
    /// cannot drift from the one production leaves (review 3c6ed082,
    /// finding 1: the copy kept a record the return deletes).
    fn stranded_return(mut step: Value, record: Value) -> Value {
        let holder = text(&record, "/assignee_id").to_string();
        step["assignee_id"] = json!(holder);
        step["metadata"]["nomination_requested"] = record;
        let merge = jobs_return_stranded_review::return_body(
            &step,
            &holder,
            &jobs_return_stranded_review::Reason::Unclaimed { minutes: 121 },
            Some("agent-claude"),
            None,
            &jobs_return_stranded_review::Declaration {
                kind: CAR_KIND.into(),
                profile: "reviewer".into(),
                unclaimed_minutes: Some(120),
            },
            "2026-11-28T08:01:00Z",
            "a-stranded-review-nomination-returns-to-its-station",
        );
        let metadata = step["metadata"].as_object_mut().expect("step metadata");
        for (key, value) in merge.as_object().expect("a merge body") {
            if value.is_null() {
                metadata.remove(key);
            } else {
                metadata.insert(key.clone(), value.clone());
            }
        }
        for (key, value) in release_put().as_object().expect("a put body") {
            step[key.as_str()] = value.clone();
        }
        step
    }

    /// The return's `release_put` fires the hold rule again, and the
    /// record it retracted is in the note alone. A held car is nominated
    /// once, not once per unclaimed bound.
    #[tokio::test]
    async fn a_stranded_return_is_not_undone_by_the_rule_that_nominated() {
        for nominating in RULES {
            let record = nomination_record(
                "agent-claude-b",
                &["agent-claude-b".into(), "agent-codex".into()],
                CAR,
                "review",
                nominating,
                None,
            );
            let returned = stranded_return(review("review", json!({})), record);
            assert_eq!(returned["status"], "ready");
            assert!(returned["assignee_id"].is_null());
            assert!(returned["metadata"].get("nomination_requested").is_none());
            for firing in RULES {
                let stub = serve(
                    car(Some("agent-claude"), returned.clone()),
                    run("agent-claude"),
                    agents(&[]),
                    vec![],
                )
                .await;
                let sent = fire(&stub, firing).await;
                assert!(
                    sent.is_empty(),
                    "{firing} undid the return of {nominating}'s nomination: {sent:#?}"
                );
            }
        }
    }

    /// CONTROL: the same return of a nomination a HAND made is not this
    /// rule's own, so it nominates, and `by` is what was read.
    #[tokio::test]
    async fn a_returned_hand_nomination_is_not_read_as_this_rules() {
        let hand = json!({"assignee_id": "agent-codex", "why": "rebalance",
                          "by": "claude@algedonic.dev", "at": "2026-11-28T06:00:00Z"});
        let returned = stranded_return(review("review", json!({})), hand);
        let stub = serve(
            car(Some("agent-claude"), returned),
            run("agent-claude"),
            agents(&[]),
            vec![],
        )
        .await;
        let sent = fire(&stub, RULES[1]).await;
        assert_eq!(sent.len(), 1, "{sent:#?}");
        assert_eq!(sent[0].0, NOMINATE);
    }

    /// The door refuses a record over 4096 bytes (422, Permanent here),
    /// so the list of eligible rows is bounded and the rest counted.
    #[test]
    fn a_large_registry_still_yields_a_record_the_door_admits() {
        let eligible: Vec<String> = (0..400)
            .map(|n| format!("agent-reviewer-{n:04}-of-the-registry"))
            .collect();
        let record = nomination_record(&eligible[0], &eligible, CAR, "review", RULES[1], None);
        let size = record.to_string().len();
        assert!(size <= 4096, "{size} bytes");
        let why = record["why"].as_str().expect("a why");
        assert!(why.contains("the 400 registry row(s)"), "{why}");
        assert!(why.contains(&eligible[REFUSED_BOUND - 1]), "{why}");
        assert!(!why.contains(&eligible[REFUSED_BOUND]), "{why}");
        assert!(
            why.contains(&format!("and {} more", 400 - REFUSED_BOUND)),
            "{why}"
        );
    }

    #[test]
    fn the_shipped_rules_name_this_handler_and_its_station() {
        let root = boss_testing::repo_root();
        for rule in RULES {
            let path = root.join(format!("infra/dispatcher/rules/{rule}.toml"));
            let text = std::fs::read_to_string(&path).expect("the rule file exists");
            assert!(text.contains(&format!("name = \"{rule}\"")), "{rule}");
            assert!(text.contains(&format!("handler = \"{HANDLER}\"")), "{rule}");
            assert!(text.contains("station = \"\\\"algedonic\\\"\""), "{rule}");
        }
    }
}
