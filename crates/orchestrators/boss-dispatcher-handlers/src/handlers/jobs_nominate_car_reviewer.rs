//! `jobs.nominate_car_reviewer` — leave an eligible review at its station
//! for a claim. A car no agent may review raises one alarm naming its
//! builder and what would satisfy the step (efe5454e, 2026-12-17).
//!
//! THE CASE. Held cars went 14 to 17 on the evening of 2026-11-24 and
//! 17 to 24 overnight to 2026-11-25, and reviews moved only when an
//! order listed cars by hand. Measured again on 2026-11-28: six or seven
//! held cars stood at the dock with no reviewer dispatched (b13b8de9,
//! 0966b9e0, 909a8593, 9c4ec971, 7d6b1f68, 0789df44), and review steps
//! sat nominated to a seat the doors would refuse.
//!
//! `boss_jobs::review_nominee::nominate` judges the recorded eligibility:
//! factory rotation, independence from the latest editor and their
//! aliases, the step's pinned executor demand, and the release door's
//! provenance check on a held review. The claim and release doors remain
//! authoritative when an executor acts.
//!
//! - `Nominate`: an independent agent can serve. The review stays ready
//!   and unnamed for a station pull, including when one agent can serve.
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
//! For earlier nominations by these rules, the stranded-review return
//! can retract `nomination_requested` into its note (review 3c6ed082).
//! A normal return stands without another staffing judgement. A return
//! for `builder` (be65f8ef) or `repaired` (efe5454e) opens a round with a
//! new editor, so judge its staffing again and leave an eligible review
//! ready for a pull.
//! A held review reserved to an operator stop or named releaser, or
//! already decided at its `hold_sha`, needs no alarm (bf4fb1bd). An
//! unread or incoherent input produces no staffing verdict.

use async_trait::async_trait;
use boss_dispatcher::rules::expr::Value as ArgValue;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext, arg_string};
use boss_jobs::channels::InputChannel;
use boss_jobs::registry::WorkflowSpec;
use boss_jobs::review_nominee::{Nomination, nominate};
use serde_json::{Value, json};
use std::sync::Arc;

use super::alarm_item::{self, Occurrence};
use super::common::{
    api_client, empty_roster_refusal, get_json, jobs_where_slim, owner_for_filing, with_lane,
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

/// The workflow kind whose reviews this handler checks for staffing.
const CAR_KIND: &str = "ship-a-change";

fn text<'a>(v: &'a Value, pointer: &str) -> &'a str {
    v.pointer(pointer).and_then(Value::as_str).unwrap_or("")
}

/// PURE: why the triggering event needs no read at all, or `None`. The
/// payload is the step as written (`jobs.step.updated`) or as it became
/// ready (`step.ready.*`): a step someone holds, or one no longer ready,
/// needs no staffing judgement from this rule.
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
///
/// A note whose reason is `builder` does not count (L10, be65f8ef): the
/// reviewer this rule named is now the car's latest editor, because it
/// repaired the car, so the return is a new round with a new editor,
/// not a nomination nobody claimed. Left, the round waited for a pull
/// (car 6b373b45, about an hour). Nor does `repaired`: someone else
/// repaired the car, and since efe5454e that return names nobody, so
/// this judgement is what says a car has no eligible reviewer left. A
/// return of the NEXT nomination, if it
/// then goes unclaimed, writes reason `unclaimed` and is this rule's own
/// again, so the loop guard holds.
pub fn nominated_by_rule(step: &Value) -> bool {
    let by_rule = |at: &str| {
        let by = text(step, at);
        RULES.iter().any(|rule| by == format!("rule:{rule}"))
    };
    let new_editor = matches!(
        text(step, &format!("/metadata/{RETURN_NOTE}/reason")),
        "builder" | "repaired"
    );
    by_rule("/metadata/nomination_requested/by")
        || (!new_editor && by_rule(&format!("/metadata/{RETURN_NOTE}/nomination/by")))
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

    /// Does the held `review` owe NO source review — reserved to an
    /// operator stop or a named releaser, or already decided at its
    /// `hold_sha` by its reviewer of record? The age watch's readings,
    /// from `boss_jobs::car_release` (backlog bf4fb1bd). An unreadable
    /// reviewer run is an error because a decided review owes no alarm.
    async fn owes_no_review(
        &self,
        car: &Value,
        step: &Value,
        rule: &str,
    ) -> Result<bool, HandlerError> {
        use boss_jobs::car_release::{decided_at, hold_sha, review_reserved, reviewer_of_record};
        if review_reserved(&step["metadata"]) {
            return Ok(true);
        }
        let (Some(head), Some(reviewer)) = (hold_sha(car), reviewer_of_record(car)) else {
            return Ok(false);
        };
        let run = self.job(reviewer, rule).await?;
        Ok(decided_at(car, &run, head))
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
        let job_id = text(payload, "/job_id");
        // Resource claims can serialize the stored Step without the marker
        // alias. Only a jobs review update can use the row's id (2fa0f797).
        let step_id = if ctx.triggering_topic == boss_jobs::events::STEP_UPDATED
            && payload.get("step_id").is_none()
            && text(payload, "/spec_slug") == "review"
        {
            text(payload, "/id")
        } else {
            text(payload, "/step_id")
        };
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
        if slug == boss_jobs::car::REVIEW_SLUG && self.owes_no_review(&car, step, rule).await? {
            tracing::debug!(
                rule, packet = %job_id, step = %step_id,
                "left: the held review is reserved, or decided at its hold_sha"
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
            Nomination::Nominate { eligible, .. } => {
                tracing::debug!(
                    rule, packet = %job_id, step = %step_id, eligible_reviewers = eligible.len(),
                    "review waits at its station for an independent claimant"
                );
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
                    "priority": "critical",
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
        let mut firing = ctx(rule, event());
        if rule == RULES[0] {
            firing.triggering_topic = "step.ready.sign-off".into();
        }
        handler(stub)
            .invoke(&args(), &firing)
            .await
            .expect("the handler judges the car");
        stub.sent()
    }

    #[tokio::test]
    async fn an_independent_review_waits_unnamed_for_either_ready_event() {
        for firing in RULES {
            for off in [&[][..], &["agent-codex"][..]] {
                let stub = serve(
                    car(Some("agent-claude"), review("review", json!({}))),
                    run("agent-claude"),
                    agents(off),
                    vec![],
                )
                .await;
                let sent = fire(&stub, firing).await;
                assert_eq!(stub.read_count(SPEC_PATH), 1);
                assert_eq!(stub.read_count(ALARMS), 0);
                assert!(sent.is_empty(), "rotation off {off:?}: {sent:#?}");
            }
        }
    }

    #[tokio::test]
    async fn a_held_review_step_row_without_step_id_reaches_the_staffing_judgement() {
        let mut row = review("review", json!({}));
        row["job_id"] = json!(CAR);
        let stub = serve(
            car(Some("agent-claude"), row.clone()),
            run("agent-claude"),
            agents(&[]),
            vec![],
        )
        .await;

        handler(&stub)
            .invoke(&args(), &ctx(RULES[1], row))
            .await
            .expect("jobs.step.updated can carry the review step's id as a row");

        assert_eq!(stub.read_count(SPEC_PATH), 1);
        assert!(stub.sent().is_empty());
    }

    #[tokio::test]
    async fn a_resource_claim_row_on_a_held_review_is_left_held() {
        let mut row = review("review", json!({}));
        row["job_id"] = json!(CAR);
        row["status"] = json!("active");
        row["assignee_id"] = json!("agent-claude");
        let stub = listing_stub::serve(vec![]).await;

        handler(&stub)
            .invoke(&args(), &ctx(RULES[1], row))
            .await
            .expect("the authoritative row leaves an existing claim alone");

        assert_eq!(stub.read_count(CAR_PATH), 0);
        assert!(stub.writes().is_empty());
    }

    #[tokio::test]
    async fn step_ready_cannot_use_a_row_id_and_an_explicit_marker_stays_authoritative() {
        let mut row = review("review", json!({}));
        row["job_id"] = json!(CAR);
        let stub = listing_stub::serve(vec![]).await;
        let mut ready = ctx(RULES[0], row.clone());
        ready.triggering_topic = "step.ready.sign-off".into();
        assert!(matches!(
            handler(&stub).invoke(&args(), &ready).await,
            Err(HandlerError::Permanent(_))
        ));

        row["spec_slug"] = json!("build");
        assert!(matches!(
            handler(&stub)
                .invoke(&args(), &ctx(RULES[1], row.clone()))
                .await,
            Err(HandlerError::Permanent(_))
        ));

        row["spec_slug"] = json!("review");
        row["step_id"] = Value::Null;
        assert!(matches!(
            handler(&stub).invoke(&args(), &ctx(RULES[1], row)).await,
            Err(HandlerError::Permanent(_))
        ));
        assert!(stub.sent().is_empty());
    }

    /// MIXED AUTHORSHIP: `built_by` names one agent and the builder run
    /// another (a repair re-stamped it). With the earlier editor as
    /// the only independent seat in rotation, the review is staffed
    /// and still waits unnamed (72756166, decision 197882a9).
    #[tokio::test]
    async fn a_mixed_author_cars_landed_review_skips_only_its_latest_editor() {
        let stub = serve(
            car(
                Some("agent-claude-b"),
                review("landed-review", json!({"hold": null, "hold_sha": null})),
            ),
            run("claude@algedonic.dev"),
            agents(&["agent-codex"]),
            vec![],
        )
        .await;
        let sent = fire(&stub, RULES[0]).await;
        assert_eq!(stub.read_count(SPEC_PATH), 1);
        assert_eq!(stub.read_count(ALARMS), 0);
        assert!(sent.is_empty(), "{sent:#?}");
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
        assert_eq!(alarm["priority"], "critical");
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
    /// review return: ITS write, not a copy of it, so this state
    /// cannot drift from the one production leaves (review 3c6ed082,
    /// finding 1: the copy kept a record the return deletes).
    fn stranded_return(step: Value, record: Value) -> Value {
        returned_for(
            step,
            record,
            &jobs_return_stranded_review::Reason::Unclaimed { minutes: 121 },
        )
    }

    fn legacy_nomination(rule: &str) -> Value {
        json!({"assignee_id": "agent-claude-b", "why": "previous automatic nomination",
               "by": format!("rule:{rule}")})
    }

    /// [`stranded_return`] for any of the return's reasons.
    fn returned_for(
        mut step: Value,
        record: Value,
        reason: &jobs_return_stranded_review::Reason,
    ) -> Value {
        let holder = text(&record, "/assignee_id").to_string();
        step["assignee_id"] = json!(holder);
        step["metadata"]["nomination_requested"] = record;
        let merge = jobs_return_stranded_review::return_body(
            &step,
            &holder,
            reason,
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
        let returned = boss_jobs::step_release::StepReturn::Review(Box::new(merge));
        for (key, value) in returned.metadata() {
            if value.is_null() {
                metadata.remove(&key);
            } else {
                metadata.insert(key, value);
            }
        }
        step["status"] = json!("ready");
        step["assignee_id"] = json!(returned.assignee_id());
        step
    }

    /// The return's write fires the hold rule again, and the
    /// record it retracted is in the note alone. The return stands.
    #[tokio::test]
    async fn a_stranded_return_is_not_undone_by_the_rule_that_nominated() {
        for nominating in RULES {
            let record = legacy_nomination(nominating);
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
                assert_eq!(stub.read_count(SPEC_PATH), 0);
                assert!(
                    sent.is_empty(),
                    "{firing} undid the return of {nominating}'s nomination: {sent:#?}"
                );
            }
        }
    }

    /// A returned hand nomination goes through the staffing judgement.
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
        assert_eq!(stub.read_count(SPEC_PATH), 1);
        assert!(sent.is_empty(), "{sent:#?}");
    }

    /// L10, THE LATEST EDITOR NEVER REVIEWS, AND THE RE-REVIEW STILL
    /// MOVES (be65f8ef, design 077a05c6 §4 #1). This rule nominated
    /// agent-claude-b; it asked for changes and then repaired the car
    /// itself, so the car's run now names it, the latest editor. The
    /// stranded-review sweep takes the review off it (reason `builder`),
    /// and the copy of this rule's nomination in that note must not make
    /// the step this rule's own: nominate() could never have chosen the
    /// latest editor, so a `builder` return of its nomination is a new
    /// round with a new editor. The independent seats can pull it.
    /// (Car 6b373b45 waited about an hour that way, its reviewer holding
    /// the review of a car it had repaired.)
    #[tokio::test]
    async fn a_review_its_reviewer_repaired_waits_for_an_independent_claimant() {
        for nominating in RULES {
            let record = legacy_nomination(nominating);
            let returned = returned_for(
                review("review", json!({})),
                record,
                &jobs_return_stranded_review::Reason::Builder,
            );
            assert_eq!(returned["metadata"][RETURN_NOTE]["reason"], "builder");
            assert!(!nominated_by_rule(&returned), "{nominating}");
            for firing in RULES {
                let stub = serve(
                    car(Some("agent-codex"), returned.clone()),
                    run("claude-b@algedonic.dev"),
                    agents(&[]),
                    vec![],
                )
                .await;
                let sent = fire(&stub, firing).await;
                assert_eq!(stub.read_count(SPEC_PATH), 1);
                assert_eq!(stub.read_count(ALARMS), 0);
                assert!(sent.is_empty(), "{firing}, {nominating}: {sent:#?}");
            }
        }
    }

    /// A `repaired` return opens a round with a new editor and is named to
    /// nobody (efe5454e), so its staffing is judged again: a car the
    /// repair left with no eligible reviewer raises its alarm even where
    /// an old nomination of this rule's sits in the note. An `unclaimed`
    /// return of this rule's own nomination is still this rule's own.
    #[tokio::test]
    async fn a_repaired_return_is_judged_for_staffing_again() {
        let repaired = returned_for(
            review("review", json!({})),
            legacy_nomination(RULES[1]),
            &jobs_return_stranded_review::Reason::Repaired {
                run: "run-r".into(),
                reviewed: "aaaa".into(),
                held: "abc".into(),
            },
        );
        assert!(repaired["assignee_id"].is_null(), "{repaired}");
        assert!(!nominated_by_rule(&repaired));
        for (off, alarms) in [(&[][..], 0), (&["agent-claude", "agent-claude-b"][..], 1)] {
            let stub = serve(
                car(Some("agent-claude"), repaired.clone()),
                run("agent-codex"),
                agents(off),
                vec![],
            )
            .await;
            let sent = fire(&stub, RULES[1]).await;
            assert_eq!(sent.len(), alarms, "rotation off {off:?}: {sent:#?}");
            assert!(sent.iter().all(|(to, _)| to == "POST /api/jobs"));
        }
        let unclaimed = stranded_return(review("review", json!({})), legacy_nomination(RULES[1]));
        assert!(nominated_by_rule(&unclaimed));
    }

    /// The head car 909a8593 was held at when its review was decided.
    const HEAD: &str = "037590d5ab3ee9f12e5e58ae97ede1c0a6459087";
    const REVIEWER: &str = "3fdce11b-0000-4000-8000-000000000000";
    const REVIEWER_PATH: &str = "/api/jobs/3fdce11b-0000-4000-8000-000000000000";

    /// Car 909a8593 as it stood on 2026-12-09 (backlog bf4fb1bd): built
    /// by claude@algedonic.dev with builder run agent-claude-b, held at
    /// `HEAD`, its release reserved to codex@algedonic.dev, and a hand's
    /// nomination of agent-codex returned unclaimed after two hours. The
    /// return's step PUT fired the hold rule, which read a step no rule
    /// had nominated and either nominated it again or, with no eligible
    /// row, filed a NO ELIGIBLE REVIEWER alarm: five such alarms for a
    /// review agent-codex had already decided at that head.
    fn reserved_909a8593() -> Value {
        let hand = json!({"assignee_id": "agent-codex", "why": "distinct fresh review",
                          "by": "claude@algedonic.dev", "at": "2026-12-09T00:43:35Z"});
        stranded_return(
            review(
                "review",
                json!({"hold_sha": HEAD, "releaser": "codex@algedonic.dev"}),
            ),
            hand,
        )
    }

    /// A review whose release is reserved to a named releaser owes no
    /// source review and skips the staffing judgement. Removing the
    /// reservation restores the judgement and its zero-eligible alarm.
    #[tokio::test]
    async fn a_review_reserved_to_a_named_releaser_is_neither_nominated_nor_alarmed() {
        for (off, expected_writes) in [
            (&[][..], 0),
            // The run's agent (agent-claude-b) is the latest editor; the
            // earlier editor and the third seat out of rotation leave
            // nobody (backlog 72756166).
            (&["agent-codex", "agent-claude"][..], 1),
        ] {
            let stub = serve(
                car(Some("claude@algedonic.dev"), reserved_909a8593()),
                run("agent-claude-b"),
                agents(off),
                vec![],
            )
            .await;
            let sent = fire(&stub, RULES[1]).await;
            assert!(sent.is_empty(), "rotation off {off:?}: {sent:#?}");
            assert_eq!(stub.read_count(SPEC_PATH), 0);

            let mut unreserved = reserved_909a8593();
            if let Some(metadata) = unreserved["metadata"].as_object_mut() {
                metadata.remove("releaser");
            }
            let stub = serve(
                car(Some("claude@algedonic.dev"), unreserved),
                run("agent-claude-b"),
                agents(off),
                vec![],
            )
            .await;
            let sent = fire(&stub, RULES[1]).await;
            assert_eq!(stub.read_count(SPEC_PATH), 1);
            assert_eq!(
                sent.len(),
                expected_writes,
                "control, rotation off {off:?}: {sent:#?}"
            );
            if let Some((write, _)) = sent.first() {
                assert_eq!(write, "POST /api/jobs");
            }
        }
    }

    /// The step's reviewer of record, recording `verdict` on this car at
    /// `reviewed`.
    fn reviewer_run(verdict: &str, reviewed: &str) -> Value {
        json!({"id": REVIEWER, "kind": "agent-run", "metadata": {"agent": "agent-codex",
               "review": {"car": CAR, "verdict": verdict, "reviewed_sha": reviewed}}})
    }

    async fn serve_reviewed(step: Value, reviewer: Value, off: &[&str]) -> listing_stub::Stub {
        listing_stub::serve(vec![
            (CAR_PATH, car(Some("claude@algedonic.dev"), step)),
            (RUN_PATH, run("agent-claude-b")),
            (REVIEWER_PATH, reviewer),
            ("/api/agents", agents(off)),
            (SPEC_PATH, spec()),
            (ALARMS, json!({"data": [], "total": 0})),
        ])
        .await
    }

    /// A review whose run of record already returned RELEASE or CHANGES
    /// at the held head is decided there: no nomination, no alarm. A
    /// verdict at an EARLIER head still leaves a review owed at this one.
    #[tokio::test]
    async fn a_review_decided_at_its_hold_sha_is_neither_nominated_nor_alarmed() {
        let step = || review("review", json!({"hold_sha": HEAD, "agent_run": REVIEWER}));
        for verdict in ["release", "changes"] {
            for off in [&[][..], &["agent-codex"][..]] {
                let stub = serve_reviewed(step(), reviewer_run(verdict, HEAD), off).await;
                let sent = fire(&stub, RULES[1]).await;
                assert!(
                    sent.is_empty(),
                    "{verdict}, rotation off {off:?}: {sent:#?}"
                );
            }
        }
        // Returned unclaimed since (car 360f2842, backlog 6d28de49): the
        // step names no run, the release record still does.
        let returned = review(
            "review",
            json!({"hold_sha": HEAD,
                   boss_jobs::step_release::KEY: {
                       boss_jobs::step_release::FROM: "agent-codex",
                       boss_jobs::step_release::FROM_RUN: REVIEWER}}),
        );
        let stub = serve_reviewed(returned, reviewer_run("changes", HEAD), &[]).await;
        let sent = fire(&stub, RULES[1]).await;
        assert!(sent.is_empty(), "returned unclaimed: {sent:#?}");
        let older = "6200c9d629864fb59cb338612edd9728c5c3f9de";
        let stub = serve_reviewed(step(), reviewer_run("release", older), &[]).await;
        let sent = fire(&stub, RULES[1]).await;
        assert_eq!(stub.read_count(SPEC_PATH), 1);
        assert!(sent.is_empty(), "a verdict at an older head: {sent:#?}");
    }

    /// A released car keeps `hold_sha` and has no hold: it owes no review
    /// and is not staffed. Held again at that head, its release is spent
    /// and the fresh review the dispatch door admits is staffed here
    /// (backlog 8493ca22).
    #[tokio::test]
    async fn a_released_car_is_staffed_again_only_when_it_is_held_again() {
        let release = json!({"sha": HEAD, "review": REVIEWER});
        for (hold, judged) in [(Value::Null, 0), (json!("its boarding check failed"), 1)] {
            let step = review(
                "review",
                json!({"hold": hold, "hold_sha": HEAD, "agent_run": REVIEWER,
                       boss_jobs::car::RELEASE: release}),
            );
            let stub = serve_reviewed(step, reviewer_run("release", HEAD), &[]).await;
            let sent = fire(&stub, RULES[1]).await;
            assert_eq!(stub.read_count(SPEC_PATH), judged, "hold {hold}");
            assert!(sent.is_empty(), "hold {hold}: {sent:#?}");
        }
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
