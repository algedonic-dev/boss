//! Revisit open CHANGES alarms even after their cars leave the held lane.

use std::sync::Arc;

use async_trait::async_trait;
use boss_core::job::Step;
use boss_dispatcher::rules::{
    expr::Value,
    handler::{Handler, HandlerError, InvocationContext},
};
use boss_jobs::changes_alarm_retirement::{
    CAR_KEY, FILER, RETIREMENT_ACTOR, Retirement, SCOPE, retirement_step,
};
use serde_json::Value as Json;

use super::{
    common::{
        Retraction, api_client, dispatcher_actor_header, jobs_where, retraction, sim_origin_value,
    },
    jobs_changes_return_the_build::read_job,
};

pub use boss_jobs::changes_alarm_retirement::{StaleReason, classify_stale_alarm};

pub const HANDLER: &str = "jobs.changes_alarm_retirement";

pub struct JobsChangesAlarmRetirement {
    client: boss_core::machine_token::Client,
    jobs_base: String,
}

impl JobsChangesAlarmRetirement {
    pub fn new(jobs_base: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            client: api_client(),
            jobs_base: jobs_base.into().trim_end_matches('/').to_string(),
        })
    }

    async fn retire(&self, alarm: &Json, rule: &str) -> Result<(), HandlerError> {
        let Some(alarm_id) = alarm["id"].as_str() else {
            return Ok(());
        };
        let Some(car_id) = alarm["metadata"][CAR_KEY].as_str() else {
            return Ok(());
        };
        let Some(review_id) = alarm["metadata"]["review_run"].as_str() else {
            return Ok(());
        };
        let (Ok(car), Ok(review)) = (
            serde_json::from_value(alarm["metadata"][CAR_KEY].clone()),
            serde_json::from_value(alarm["metadata"]["review_run"].clone()),
        ) else {
            return Ok(());
        };
        let Some(Retraction::Complete { step_id, .. }) = retraction(alarm) else {
            return Ok(());
        };
        let step = alarm["steps"].as_array().and_then(|steps| {
            steps
                .iter()
                .find(|step| step["id"].as_str() == Some(step_id.as_str()))
        });
        let Some(step) = step.and_then(|step| serde_json::from_value::<Step>(step.clone()).ok())
        else {
            return Ok(());
        };
        if !retirement_step(&step) {
            return Ok(());
        }
        let Some(car_row) = read_job(&self.client, &self.jobs_base, car_id).await? else {
            return Ok(());
        };
        let Some(review_row) = read_job(&self.client, &self.jobs_base, review_id).await? else {
            return Ok(());
        };
        let Some(reason) = classify_stale_alarm(alarm, &review_row, &car_row) else {
            return Ok(());
        };
        let url = format!(
            "{}/api/jobs/{alarm_id}/steps/{step_id}/retire-changes-alarm",
            self.jobs_base
        );
        let response = self
            .client
            .post(&url)
            .header("x-boss-user", dispatcher_actor_header(rule))
            .header("x-sim-origin", sim_origin_value())
            .json(&Retirement {
                car,
                review,
                reason,
                assignee_id: step.assignee_id,
            })
            .send()
            .await
            .map_err(|error| HandlerError::Downstream(format!("POST {url}: {error}")))?;
        let status = response.status();
        let body = response
            .text()
            .await
            .map_err(|error| HandlerError::Downstream(format!("POST {url}: {error}")))?;
        if status.is_success() {
            tracing::info!(
                rule,
                alarm = alarm_id,
                car = car_id,
                ?reason,
                "Recorded CHANGES alarm retirement"
            );
        } else if status == reqwest::StatusCode::CONFLICT
            && serde_json::from_str::<Json>(&body)
                .ok()
                .and_then(|body| body["outcome"].as_str().map(str::to_string))
                .is_some_and(|outcome| {
                    matches!(
                        outcome.as_str(),
                        "precondition_failed" | "terminal_conflict"
                    )
                })
        {
            tracing::info!(rule, alarm = alarm_id, car = car_id, %body, "CHANGES alarm changed before its retirement");
        } else {
            let failure = format!("POST {url} returned {status}: {body}");
            return Err(
                if matches!(
                    status,
                    reqwest::StatusCode::FORBIDDEN | reqwest::StatusCode::UNPROCESSABLE_ENTITY
                ) {
                    HandlerError::Permanent(failure)
                } else {
                    HandlerError::Downstream(failure)
                },
            );
        }
        Ok(())
    }
}

#[async_trait]
impl Handler for JobsChangesAlarmRetirement {
    fn name(&self) -> &'static str {
        HANDLER
    }

    async fn invoke(
        &self,
        _args: &[(String, Value)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let rule = ctx.rule_name.as_str();
        if RETIREMENT_ACTOR.strip_prefix("rule:") != Some(rule) {
            return Err(HandlerError::Permanent(
                "CHANGES alarm retirement requires its own rule".into(),
            ));
        }
        let alarms = jobs_where(
            &self.client,
            &self.jobs_base,
            &format!("kind=backlog-item&status=open&metadata_has={CAR_KEY}"),
            rule,
        )
        .await?;
        for alarm in alarms.iter().filter(|alarm| {
            alarm["metadata"]["scope"] == SCOPE && alarm["metadata"]["opened_by"] == FILER
        }) {
            self.retire(alarm, rule).await?;
        }
        Ok(())
    }
}
