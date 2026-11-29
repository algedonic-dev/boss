//! The weekly roster check ends outstanding retros for departments no longer
//! listed, and keeps collection and human review evidence untouched.
//!
//! A retro whose row declares the `superseded` terminal ends there (design
//! 47c74967 Q4, backlog 21679131): its department's retirement superseded it.
//! One pinned to a version from before that terminal ends on its declared
//! `cancelled` abort, as it did (backlog d8c0d47b).

use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use boss_core::partition::Partition;
use boss_dispatcher::rules::expr::Value as ExprValue;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext};
use boss_jobs::department::http::RETRO_KIND;
use chrono::{DateTime, Utc};
use reqwest::Method;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::common::{Judged, api_client, get_json, jobs_where, write_json, write_json_expecting};
use super::jobs_complete_linked_step::step_by_slug;
use super::jobs_supersede_by_next::{
    already_superseded, declares_superseded, explicit_hold, markers, row_id,
};
use super::retro_open::{departments, departments_floor};

const ROSTER_ABSENCE: &str = "department_roster_absence";

pub struct RetroCancelAbsent {
    client: boss_core::machine_token::Client,
    jobs_base: String,
}

impl RetroCancelAbsent {
    pub fn new(jobs_base: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            client: api_client(),
            jobs_base: jobs_base.into(),
        })
    }

    /// Name the department's absence as what superseded the retro; its own
    /// `superseded` terminal closes it. The first firing's words stand, and
    /// so does a newer retro already named by `jobs.supersede_by_next`.
    async fn supersede(
        &self,
        job: &Value,
        id: Uuid,
        department: &str,
        firing_start: DateTime<Utc>,
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        if already_superseded(job) {
            return Ok(());
        }
        let translation = format!(
            "Department {department} was absent from GET /api/departments on the {day} firing \
             {firing} of the dispatcher rule {rule}, so its retro is superseded by the \
             retirement. Design 47c74967 Q4.",
            day = firing_start.date_naive(),
            firing = ctx.triggering_event_id,
            rule = ctx.rule_name,
        );
        write_json(
            &self.client,
            Method::PATCH,
            &format!(
                "{}/api/jobs/{id}/metadata",
                self.jobs_base.trim_end_matches('/')
            ),
            &markers(&format!("department-retired:{department}"), translation),
            &ctx.rule_name,
        )
        .await
    }

    async fn cancel(
        &self,
        job: &Value,
        department: &str,
        firing_start: DateTime<Utc>,
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let id = row_id(job).ok_or_else(|| {
            HandlerError::Downstream("a matching department-retro has no valid job id".into())
        })?;
        let opened_at = job
            .get("opened_at")
            .and_then(Value::as_str)
            .and_then(|value| value.parse::<DateTime<Utc>>().ok())
            .ok_or_else(|| {
                HandlerError::Downstream(format!("retro {id} has no readable admission instant"))
            })?;
        if opened_at >= firing_start {
            return Ok(());
        }
        if explicit_hold(job)
            || job["steps"]
                .as_array()
                .is_some_and(|steps| steps.iter().any(explicit_hold))
        {
            tracing::info!(job = %id, rule = %ctx.rule_name, "retro cancellation held");
            return Ok(());
        }
        if declares_superseded(job) {
            return self.supersede(job, id, department, firing_start, ctx).await;
        }
        let terminal = step_by_slug(job, "cancelled")
            .filter(|step| {
                step["kind"] == "outcome" && step["metadata"]["outcome_kind"] == "aborted"
            })
            .ok_or_else(|| {
                HandlerError::Downstream(format!("retro {id} has no declared cancelled abort"))
            })?;

        let status = terminal["status"].as_str();
        let recorded = &terminal["metadata"][ROSTER_ABSENCE];
        // A completed outcome may still owe settlement if the first PUT
        // failed after writing the step. Re-send only our own completion.
        if status == Some("skipped") || (status == Some("completed") && recorded.is_null()) {
            return Ok(());
        }
        if !matches!(status, Some("pending" | "ready" | "active" | "completed")) {
            return Err(HandlerError::Downstream(format!(
                "retro {id} has no readable cancelled step status"
            )));
        }
        let step_id = row_id(terminal).ok_or_else(|| {
            HandlerError::Downstream(format!("retro {id} has no valid cancelled step id"))
        })?;
        let evidence = if recorded.is_null() {
            json!({
                "department": department,
                "rule": ctx.rule_name,
                "firing_id": ctx.triggering_event_id,
                "firing_day": firing_start.date_naive(),
                "reason": "the department was absent from GET /api/departments",
            })
        } else if recorded["department"] == department
            && recorded["rule"] == ctx.rule_name
            && recorded["firing_id"]
                .as_str()
                .is_some_and(|id| !id.is_empty())
        {
            // A subsequent week can finish a partial cancellation without
            // overwriting the original roster observation.
            recorded.clone()
        } else {
            return Err(HandlerError::Downstream(format!(
                "retro {id}: cancelled step already records different roster evidence"
            )));
        };
        let url = format!(
            "{}/api/jobs/{id}/steps/{step_id}",
            self.jobs_base.trim_end_matches('/')
        );
        let hold = terminal["metadata"]["hold"].clone();
        if recorded.is_null() {
            let expect = Map::from_iter([
                (ROSTER_ABSENCE.into(), Value::Null),
                ("hold".into(), hold.clone()),
            ]);
            if write_json_expecting(
                &self.client,
                Method::PATCH,
                &format!("{url}/metadata"),
                &json!({ROSTER_ABSENCE: evidence}),
                &expect,
                &ctx.rule_name,
            )
            .await?
                == Judged::Moved
            {
                return Err(HandlerError::Downstream(format!(
                    "retro {id}: cancelled step changed before the roster evidence was written"
                )));
            }
        }

        let expect = Map::from_iter([(ROSTER_ABSENCE.into(), evidence), ("hold".into(), hold)]);
        match write_json_expecting(
            &self.client,
            Method::PUT,
            &url,
            &json!({"status": "completed"}),
            &expect,
            &ctx.rule_name,
        )
        .await
        {
            Ok(Judged::Written) => Ok(()),
            Ok(Judged::Moved) => Err(HandlerError::Downstream(format!(
                "retro {id}: roster evidence was recorded, but the cancelled step changed before completion"
            ))),
            Err(error) => Err(HandlerError::Downstream(format!(
                "retro {id}: roster evidence was recorded, but cancelled has no successful completion receipt: {error}"
            ))),
        }
    }
}

#[async_trait]
impl Handler for RetroCancelAbsent {
    fn name(&self) -> &'static str {
        "retro.cancel_absent"
    }

    async fn invoke(
        &self,
        _args: &[(String, ExprValue)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let payload = &ctx.event_payload;
        if ctx.triggering_topic != "clock.day" || !Partition::from_event_payload(payload).is_real()
        {
            return Ok(());
        }
        let firing_start = ctx.firing_instant_or_day_start()?;
        let base = self.jobs_base.trim_end_matches('/');
        let roster = get_json(
            &self.client,
            &format!("{base}/api/departments"),
            &ctx.rule_name,
        )
        .await?;
        let live = departments(&roster).map_err(HandlerError::Downstream)?;
        if roster["total"].as_u64() != Some(live.len() as u64) {
            return Err(HandlerError::Downstream(
                "department roster count does not match its rows".into(),
            ));
        }
        departments_floor(&live)?;
        let live_codes: HashSet<&str> = live.iter().map(|row| row.code.as_str()).collect();
        if live_codes.len() != live.len() || live_codes.iter().any(|code| code.trim().is_empty()) {
            return Err(HandlerError::Downstream(
                "department roster contains blank or duplicate codes".into(),
            ));
        }
        let filter =
            format!("kind={RETRO_KIND}&status=open&partition=real&metadata_has=department");
        let jobs = jobs_where(&self.client, base, &filter, &ctx.rule_name).await?;
        let mut failure = None;
        for job in jobs.iter().filter(|job| {
            job["kind"] == RETRO_KIND
                && job["status"] == "open"
                && (job["partition"].is_null() || job["partition"] == "real")
                && job["simulated"] != true
        }) {
            let Some(department) = job["metadata"]["department"].as_str().filter(|code| {
                !code.is_empty()
                    && job["subject"]["subject_kind"] == "custom"
                    && job["subject"]["id"] == *code
                    && !live_codes.contains(*code)
            }) else {
                continue;
            };
            if let Err(error) = self.cancel(job, department, firing_start, ctx).await {
                tracing::warn!(job = %job["id"], rule = %ctx.rule_name, %error, "retro cancellation failed");
                failure.get_or_insert(error);
            }
        }
        failure.map_or(Ok(()), Err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::listing_stub::{serve, serve_sequence};
    const LIST: &str =
        "/api/jobs?kind=department-retro&status=open&partition=real&metadata_has=department";

    fn firing(day: &str) -> InvocationContext {
        InvocationContext {
            rule_name: "department-retros-weekly".into(),
            triggering_event_id: format!("clock-day:{day}"),
            triggering_topic: "clock.day".into(),
            event_payload: json!({"_day":day}),
            event_timestamp: None,
        }
    }

    fn roster(departments: &[&str]) -> Value {
        let rows: Vec<Value> = departments
            .iter()
            .map(|code| json!({"code":code}))
            .collect();
        json!({"total":rows.len(), "data":rows})
    }

    fn retro(n: u128, department: &str, opened_at: &str, collect: &str) -> Value {
        json!({
            "id": Uuid::from_u128(n),
            "kind": "department-retro",
            "status": "open",
            "opened_at": opened_at,
            "subject": {"subject_kind":"custom", "id":department},
            "metadata": {"department": department},
            "steps": [
                {"spec_slug": "collect", "status": collect},
                {"spec_slug": "review", "status": "pending"},
                {"id": Uuid::from_u128(n+100), "spec_slug": "cancelled", "status": "pending", "kind": "outcome", "metadata": {"outcome_kind":"aborted"}}
            ],
        })
    }

    #[tokio::test]
    async fn weekly_absence_aborts_earlier_matching_retros_without_signing_the_work() {
        let mut held = retro(5, "receiving", "2026-11-24T10:00:00Z", "completed");
        held["steps"][1]["metadata"]["hold"] = json!("independent approval outstanding");
        let mut simulated = retro(6, "receiving", "2026-11-24T10:00:00Z", "completed");
        simulated["partition"] = json!("simulated");
        let mut mismatched = retro(7, "receiving", "2026-11-24T10:00:00Z", "ready");
        mismatched["subject"]["id"] = json!("finance");
        let stub = serve(vec![
            ("/api/departments", roster(&["finance"])),
            (
                LIST,
                json!({
                    "total":7,
                    "data":[
                        retro(1, "receiving", "2026-11-24T10:00:00Z", "ready"),
                        retro(2, "receiving", "2026-11-24T10:01:00Z", "completed"),
                        retro(3, "finance", "2026-11-24T10:00:00Z", "ready"),
                        retro(4, "receiving", "2026-11-30T10:01:00Z", "ready"),
                        held,
                        simulated,
                        mismatched,
                    ],
                }),
            ),
        ])
        .await;
        let ctx = firing("2026-11-30");
        RetroCancelAbsent::new(&stub.base)
            .invoke(&[], &ctx)
            .await
            .unwrap();
        let writes = stub.sent();
        assert_eq!(writes.len(), 4, "{writes:?}");
        for (index, pair) in writes.chunks_exact(2).enumerate() {
            let n = (index + 1) as u128;
            let path = format!(
                "/api/jobs/{}/steps/{}",
                Uuid::from_u128(n),
                Uuid::from_u128(n + 100)
            );
            assert_eq!(pair[0].0, format!("PATCH {path}/metadata"));
            assert_eq!(
                pair[0].1[ROSTER_ABSENCE]["firing_id"],
                ctx.triggering_event_id
            );
            assert_eq!(
                pair[1],
                (format!("PUT {path}"), json!({"status":"completed"}))
            );
        }
    }

    /// A row that declares the superseded terminal ends there (design
    /// 47c74967 Q4): one merge of the two markers, no step completed, and
    /// a mark already made is not rewritten. A held one stays held.
    #[tokio::test]
    async fn a_retired_departments_retro_is_superseded_where_its_row_declares_it() {
        let carrying = |n: u128| {
            let mut job = retro(n, "receiving", "2026-11-24T10:00:00Z", "ready");
            job["steps"].as_array_mut().unwrap().push(json!({
                "id": Uuid::from_u128(n + 200), "spec_slug": "superseded", "status": "pending",
                "kind": "outcome", "metadata": {"outcome_kind": "withdrawn"},
            }));
            job
        };
        let mut marked = carrying(2);
        marked["metadata"]["superseded_by"] = json!(Uuid::from_u128(9).to_string());
        let mut held = carrying(3);
        held["metadata"]["hold"] = json!("independent approval outstanding");
        let stub = serve(vec![
            ("/api/departments", roster(&["finance"])),
            (LIST, json!({"total":3, "data":[carrying(1), marked, held]})),
        ])
        .await;
        RetroCancelAbsent::new(&stub.base)
            .invoke(&[], &firing("2026-11-30"))
            .await
            .unwrap();
        let sent = stub.sent();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(
            sent[0].0,
            format!("PATCH /api/jobs/{}/metadata", Uuid::from_u128(1))
        );
        assert_eq!(sent[0].1["superseded_by"], "department-retired:receiving");
        let why = sent[0].1["supersession_translation"].as_str().unwrap();
        assert!(why.contains("clock-day:2026-11-30"), "{why}");
    }

    #[tokio::test]
    async fn a_later_firing_resumes_partial_cancellation_without_replacing_evidence() {
        let mut first = retro(1, "receiving", "2026-11-24T10:00:00Z", "ready");
        first["steps"][2]["metadata"][ROSTER_ABSENCE] = json!({
            "department":"receiving",
            "rule":"department-retros-weekly",
            "firing_id":"clock-day:2026-11-30",
            "firing_day":"2026-11-30",
            "reason":"the department was absent from GET /api/departments",
        });
        let mut unsettled = first.clone();
        unsettled["steps"][2]["status"] = json!("completed");
        let mut closed = unsettled.clone();
        closed["status"] = json!("closed");
        let path = "/api/jobs?kind=department-retro&status=open&partition=real&metadata_has=department&full=true&limit=500&offset=0";
        let stub = serve_sequence(
            vec![("/api/departments", roster(&["finance"]))],
            vec![(
                path,
                vec![
                    json!({"total":1,"data":[first]}),
                    json!({"total":1,"data":[unsettled]}),
                    json!({"total":1,"data":[closed]}),
                ],
            )],
        )
        .await;
        let handler = RetroCancelAbsent::new(&stub.base);
        for day in ["2026-12-07", "2026-12-07", "2026-12-14"] {
            handler.invoke(&[], &firing(day)).await.unwrap();
        }
        let write = format!(
            "PUT /api/jobs/{}/steps/{}",
            Uuid::from_u128(1),
            Uuid::from_u128(101)
        );
        assert_eq!(stub.sent(), vec![(write, json!({"status":"completed"})); 2]);
    }

    #[tokio::test]
    async fn an_unreadable_or_empty_roster_cannot_cancel_any_retro() {
        for roster in [
            json!({"total":2,"data":[{"code":"finance"}]}),
            json!({"total":1,"data":[{"display_name":"Unidentified"}]}),
            roster(&["finance", "finance"]),
            roster(&[""]),
            json!({"total":0,"data":[]}),
        ] {
            let stub = serve(vec![("/api/departments", roster)]).await;
            assert!(
                RetroCancelAbsent::new(&stub.base)
                    .invoke(&[], &firing("2026-11-30"))
                    .await
                    .is_err()
            );
            assert!(stub.writes().is_empty());
        }
    }

    #[tokio::test]
    async fn a_firing_rechecks_the_roster_and_preserves_a_reinstated_department() {
        let older = retro(1, "receiving", "2026-11-24T10:00:00Z", "ready");
        let stub = serve_sequence(
            vec![(LIST, json!({"total":1,"data":[older]}))],
            vec![(
                "/api/departments",
                vec![roster(&["finance"]), roster(&["finance", "receiving"])],
            )],
        )
        .await;
        let handler = RetroCancelAbsent::new(&stub.base);
        handler.invoke(&[], &firing("2026-11-30")).await.unwrap();
        handler.invoke(&[], &firing("2026-12-07")).await.unwrap();
        assert_eq!(stub.writes().len(), 2);
    }

    #[tokio::test]
    async fn a_non_day_or_simulated_firing_cannot_read_or_write_live_retros() {
        let stub = serve(vec![]).await;
        let handler = RetroCancelAbsent::new(&stub.base);
        let mut tick = firing("2026-11-30");
        tick.triggering_topic = "clock.tick".into();
        handler.invoke(&[], &tick).await.unwrap();
        let mut simulated = firing("2026-11-30");
        simulated.event_payload["_partition"] = json!("simulated");
        handler.invoke(&[], &simulated).await.unwrap();
        assert_eq!(stub.read_count("/api/departments"), 0);
        assert!(stub.writes().is_empty());
    }
}
