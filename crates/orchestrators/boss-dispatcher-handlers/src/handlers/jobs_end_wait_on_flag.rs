//! `jobs.end_wait_on_flag`: an answered flag ends the step wait that named
//! it (backlog 0c41987b). A step that waits on a person says so in its own
//! `waiting_on` (`boss_jobs::step_wait`). When the wait was for a flag, the
//! person's answer cleared the flag and left the wait standing: dispatch
//! passed over an item whose question had been answered.
//!
//! ONLY A WAIT THAT NAMES THE FLAG, in its `flag` field. A wait with
//! another flag, or with none, is not this answer's to end.
//!
//! WHAT IT WAS STAYS on the step, under [`ENDED`], with who answered. A
//! redelivery finds no such wait and writes nothing. Each write lands only
//! while the wait still reads as judged; one that moved is read again.

use async_trait::async_trait;
use boss_dispatcher::rules::expr::Value as Arg;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext};
use boss_jobs::block::WAITING_ON;
use boss_jobs::step_wait::Declaration;
use serde_json::{Map, Value, json};
use std::sync::Arc;

use super::common::{Judged, api_client, get_row, write_json_expecting};

/// Where a step keeps the last wait an answer ended.
const ENDED: &str = "waiting_on_ended";

pub struct JobsEndWaitOnFlag {
    client: boss_core::machine_token::Client,
    jobs_base: String,
}

impl JobsEndWaitOnFlag {
    pub fn new(jobs_base: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            client: api_client(),
            jobs_base: jobs_base.into().trim_end_matches('/').to_string(),
        })
    }
}

/// The open steps of `job` that wait for `flag`: each step's id and its
/// wait, as stored.
fn waiting<'a>(job: &'a Value, flag: &str) -> Vec<(&'a str, &'a Value)> {
    let steps = job["steps"].as_array().map_or(&[][..], Vec::as_slice);
    steps
        .iter()
        .filter(|step| !matches!(step["status"].as_str(), Some("completed" | "skipped")))
        .filter_map(|step| {
            let wait = &step["metadata"][WAITING_ON];
            let named = Declaration::parse(wait)?.flag?;
            (named == flag).then_some((step["id"].as_str()?, wait))
        })
        .collect()
}

#[async_trait]
impl Handler for JobsEndWaitOnFlag {
    fn name(&self) -> &'static str {
        "jobs.end_wait_on_flag"
    }

    async fn invoke(
        &self,
        _args: &[(String, Arg)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let said = |key: &str| {
            ctx.event_payload[key]
                .as_str()
                .ok_or_else(|| HandlerError::Permanent(format!("a cleared flag names no {key}")))
        };
        let (packet, flag) = (said("job_id")?, said("flag_id")?);
        let url = format!("{}/api/jobs/{packet}", self.jobs_base);
        let job = get_row(&self.client, &url, &ctx.rule_name).await?;
        for (step, wait) in waiting(&job, flag) {
            let ended = json!({
                "wait": wait,
                "why": "its flag was answered",
                "decision_key": ctx.event_payload["decision_key"],
                "answered_by": ctx.event_payload["decision"]["by"],
                "at": ctx.event_timestamp.map(|at| at.to_rfc3339()),
                "by": format!("rule:{}", ctx.rule_name),
            });
            let judged = Map::from_iter([(WAITING_ON.to_string(), wait.clone())]);
            let landed = write_json_expecting(
                &self.client,
                reqwest::Method::PATCH,
                &format!("{url}/steps/{step}/metadata"),
                &json!({ WAITING_ON: null, ENDED: ended }),
                &judged,
                &ctx.rule_name,
            )
            .await?;
            if landed == Judged::Moved {
                return Err(HandlerError::Downstream(format!(
                    "the wait of step {step} changed as it was being ended; it is read again"
                )));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(flag: Option<&str>) -> Value {
        let mut wait = json!({"on": "person", "id": "emp-1", "since": "2026-12-28T10:00:00Z",
                              "why": "a flag asks which way"});
        if let Some(flag) = flag {
            wait["flag"] = json!(flag);
        }
        wait
    }

    async fn end(steps: Value) -> Vec<(String, Value)> {
        let job = json!({"id": "p-1", "kind": "backlog-item", "status": "open", "steps": steps});
        let jobs = crate::handlers::listing_stub::serve(vec![("/api/jobs/p-1", job)]).await;
        let ctx = InvocationContext {
            event_timestamp: Some("2026-12-28T23:55:00Z".parse().unwrap()),
            rule_name: "jobs-end-wait-on-answered-flag".into(),
            triggering_event_id: "evt-1".into(),
            triggering_topic: boss_jobs::flags::CLEARED.into(),
            event_payload: json!({"job_id": "p-1", "flag_id": "f-1",
                "decision_key": "decision_x_emp-1", "decision": {"by": "emp-1"}}),
        };
        JobsEndWaitOnFlag::new(&jobs.base)
            .invoke(&[], &ctx)
            .await
            .unwrap();
        jobs.sent()
    }

    fn step(id: &str, status: &str, metadata: Value) -> Value {
        json!({"id": id, "status": status, "metadata": metadata})
    }

    #[tokio::test]
    async fn an_answer_ends_the_wait_that_named_its_flag_and_keeps_what_it_was() {
        let named = wait(Some("f-1"));
        let sent = end(json!([step("s-1", "ready", json!({ WAITING_ON: named }))])).await;
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].0, "PATCH /api/jobs/p-1/steps/s-1/metadata");
        let written = sent[0].1.as_object().unwrap();
        assert_eq!(written.get(WAITING_ON), Some(&Value::Null));
        let kept = &written[ENDED];
        assert_eq!(kept["wait"], named);
        assert_eq!(kept["answered_by"], "emp-1");
        assert_eq!(kept["decision_key"], "decision_x_emp-1");
        assert_eq!(kept["at"], "2026-12-28T23:55:00+00:00");
    }

    #[tokio::test]
    async fn no_other_wait_is_touched_and_a_second_delivery_writes_nothing() {
        let sent = end(json!([
            step("s-1", "ready", json!({ WAITING_ON: wait(None) })),
            step("s-2", "ready", json!({ WAITING_ON: wait(Some("f-2")) })),
            step("s-3", "completed", json!({ WAITING_ON: wait(Some("f-1")) })),
            step(
                "s-4",
                "ready",
                json!({ ENDED: {"wait": wait(Some("f-1"))} })
            ),
        ]))
        .await;
        assert!(sent.is_empty(), "{sent:?}");
    }
}
