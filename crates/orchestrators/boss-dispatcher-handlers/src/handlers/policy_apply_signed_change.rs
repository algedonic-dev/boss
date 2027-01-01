//! `policy.apply_signed_change`: ask the policy service to make the one
//! change a person signed, and write down what it answered (design 71f1113a
//! D3 and D4, David 2026-11-30; backlog 844aa03d).
//!
//! IT LENDS NOTHING AND DECIDES NOTHING. It names the packet, the signed
//! step, the signer and the hash they signed, as it read them. The policy
//! service reads the packet itself and judges the write on what the SIGNER
//! may grant.
//!
//! ONLY AN ANSWER IS RECORDED. 200 is `applied`; 403, 409 and 422 are the
//! service saying no, `refused`, and nothing was written. No answer, 401 or
//! any 5xx is not a refusal: the step stays open, and the event is delivered
//! again. A write whose answer was lost is answered with the audit row it
//! left.
//!
//! A 409 IS ASKED ONCE MORE. Two deliveries of one event can race, and the
//! loser is told 409 while the winner writes. By the second ask the winner's
//! row answers 200; a change that is really refused is refused again.

use async_trait::async_trait;
use boss_dispatcher::rules::expr::Value as Arg;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext};
use boss_policy_client::privilege_change::{APPLY_STEP, KIND, SIGNED_STEP, WRITER};
use serde_json::{Map, Value, json};
use std::sync::Arc;

use super::common::{
    api_client, complete_step, dispatcher_actor_header, get_row, sim_origin_value,
};

pub struct PolicyApplySignedChange {
    client: boss_core::machine_token::Client,
    jobs_base: String,
    policy_base: String,
}

impl PolicyApplySignedChange {
    pub fn new(jobs_base: impl Into<String>, policy_base: impl Into<String>) -> Arc<Self> {
        let trimmed = |base: String| base.trim_end_matches('/').to_string();
        Arc::new(Self {
            client: api_client(),
            jobs_base: trimmed(jobs_base.into()),
            policy_base: trimmed(policy_base.into()),
        })
    }

    async fn ask(&self, ticket: &Value, rule: &str) -> Result<(u16, String), HandlerError> {
        let url = format!("{}/api/policy/changes", self.policy_base);
        let dark = |e: reqwest::Error| HandlerError::Downstream(format!("POST {url}: {e}"));
        let answer = self
            .client
            .post(&url)
            .header("x-boss-user", dispatcher_actor_header(rule))
            .header("x-sim-origin", sim_origin_value())
            .json(ticket)
            .send()
            .await
            .map_err(dark)?;
        let status = answer.status().as_u16();
        Ok((status, answer.text().await.map_err(dark)?))
    }
}

/// The ticket for the packet as read, or `None` when there is nothing left
/// to ask: another decision, or an `apply` step already finished. Two
/// signatures leave the newest; the service judges it, not this.
fn ticket(job: &Value) -> Option<(Value, &str)> {
    let step = |slug: &str| {
        job["steps"]
            .as_array()?
            .iter()
            .find(|step| step["spec_slug"] == slug)
    };
    let (signed, apply) = (step(SIGNED_STEP)?, step(APPLY_STEP)?);
    let finished = matches!(apply["status"].as_str(), Some("completed" | "skipped"));
    if job["kind"] != KIND || signed["metadata"]["decision"] != "approved" || finished {
        return None;
    }
    let stamp = signed["sign_offs"]
        .as_array()?
        .iter()
        .max_by_key(|stamp| stamp["stamped_at"].as_str())?;
    Some((
        json!({
            "packet_id": job["id"],
            "step_id": signed["id"],
            "approver": stamp["authority_id"],
            "shape_hash": stamp["shape_hash"],
        }),
        apply["id"].as_str()?,
    ))
}

/// What `apply` records for one answer, or the reason it is no answer.
fn recorded(status: u16, body: &str) -> Result<Map<String, Value>, HandlerError> {
    let mut fields = Map::new();
    let mut put = |key: &str, value: Value| {
        fields.insert(key.into(), value);
    };
    put("door_status", json!(status));
    put("door_body", json!(body));
    match status {
        200 => {
            let written: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let Some(row) = written["audit_row"].as_i64() else {
                // It may have written. Asked again, it says the same row.
                return Err(HandlerError::Downstream(format!(
                    "the policy service answered 200 and named no audit row: {body}"
                )));
            };
            put("disposition", json!("applied"));
            put("audit_row", json!(row.to_string()));
            // Fields of type object: a row that was not there is said, not
            // left out as if nobody had looked.
            put("before_read", json!({"row": written["before"]}));
            put("after_written", json!({"row": written["after"]}));
        }
        403 | 409 | 422 => {
            put("disposition", json!("refused"));
            put("audit_row", json!("none"));
            put(
                "before_read",
                json!({"not_read": "the policy service refused and wrote nothing"}),
            );
        }
        _ => {
            return Err(HandlerError::Downstream(format!(
                "the policy service gave no answer to record: {status}: {body}"
            )));
        }
    }
    Ok(fields)
}

#[async_trait]
impl Handler for PolicyApplySignedChange {
    fn name(&self) -> &'static str {
        "policy.apply_signed_change"
    }

    async fn invoke(
        &self,
        _args: &[(String, Arg)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        // The door takes this one caller. Under another rule's name every
        // ask would be a 403, recorded as if the change had been judged.
        if format!("rule:{}", ctx.rule_name) != WRITER {
            return Err(HandlerError::Permanent(format!(
                "only {WRITER} asks for a signed change, and this rule is {}",
                ctx.rule_name
            )));
        }
        let packet = ctx.event_payload["job_id"].as_str().ok_or_else(|| {
            HandlerError::Permanent("the signed step's event names no job_id".into())
        })?;
        let url = format!("{}/api/jobs/{packet}", self.jobs_base);
        let job = get_row(&self.client, &url, &ctx.rule_name).await?;
        let Some((ticket, apply)) = ticket(&job) else {
            return Ok(());
        };
        let mut answer = self.ask(&ticket, &ctx.rule_name).await?;
        if answer.0 == 409 {
            answer = self.ask(&ticket, &ctx.rule_name).await?;
        }
        let fields = recorded(answer.0, &answer.1)?;
        complete_step(
            &self.client,
            &self.jobs_base,
            packet,
            apply,
            fields,
            &ctx.rule_name,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, http::StatusCode, routing::post};
    use std::sync::Mutex;

    const RULE: &str = "apply-a-signed-privilege-change";

    fn packet(decision: &str, apply: &str) -> Value {
        json!({"id": "p-1", "kind": KIND, "status": "open", "steps": [
            {"id": "s-1", "spec_slug": SIGNED_STEP, "status": "completed",
             "metadata": {"decision": decision}, "sign_offs": [
                {"authority_id": "emp-old", "stamped_at": "2026-12-28T09:00:00Z", "shape_hash": "h0"},
                {"authority_id": "emp-1", "stamped_at": "2026-12-28T10:00:00Z", "shape_hash": "h1"}]},
            {"id": "a-1", "spec_slug": APPLY_STEP, "status": apply, "metadata": {}},
        ]})
    }

    fn ctx(rule: &str) -> InvocationContext {
        InvocationContext {
            event_timestamp: None,
            rule_name: rule.into(),
            triggering_event_id: "evt-1".into(),
            triggering_topic: "step.done.sign-off".into(),
            event_payload: json!({"job_id": "p-1"}),
        }
    }

    type Asked = Arc<Mutex<Vec<(String, Value)>>>;

    /// A policy service that gives `answers` in turn, the last one for ever.
    async fn door(answers: Vec<(u16, Value)>) -> (String, Asked) {
        let asked: Asked = Arc::default();
        let kept = asked.clone();
        let app = Router::new().route(
            "/api/policy/changes",
            post(
                move |headers: axum::http::HeaderMap, Json(body): Json<Value>| async move {
                    let mut asked = kept.lock().unwrap();
                    let who = headers["x-boss-user"].to_str().unwrap().to_string();
                    let (status, answer) = answers[asked.len().min(answers.len() - 1)].clone();
                    asked.push((who, body));
                    (StatusCode::from_u16(status).unwrap(), Json(answer))
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, asked)
    }

    async fn run(
        job: Value,
        answers: Vec<(u16, Value)>,
        rule: &str,
    ) -> (
        Result<(), HandlerError>,
        Vec<(String, Value)>,
        Vec<(String, Value)>,
    ) {
        let jobs = crate::handlers::listing_stub::serve(vec![("/api/jobs/p-1", job)]).await;
        let (policy, asked) = door(answers).await;
        let ended = PolicyApplySignedChange::new(&jobs.base, policy)
            .invoke(&[], &ctx(rule))
            .await;
        let asked = asked.lock().unwrap().clone();
        (ended, asked, jobs.sent())
    }

    fn written() -> Value {
        json!({"audit_row": 41, "changed_by": "emp-1", "before": null, "after": {"id": "r"}})
    }

    #[tokio::test]
    async fn an_approved_change_is_asked_for_in_the_signers_name_and_its_answer_recorded() {
        let (ended, asked, sent) =
            run(packet("approved", "ready"), vec![(200, written())], RULE).await;
        ended.unwrap();
        assert_eq!(asked.len(), 1);
        assert!(asked[0].0.contains(WRITER), "{}", asked[0].0);
        assert_eq!(
            asked[0].1,
            json!({"packet_id": "p-1", "step_id": "s-1", "approver": "emp-1", "shape_hash": "h1"})
        );
        assert_eq!(sent[0].0, "PATCH /api/jobs/p-1/steps/a-1/metadata");
        let kept = &sent[0].1;
        assert_eq!(
            (&kept["disposition"], &kept["audit_row"]),
            (&json!("applied"), &json!("41"))
        );
        assert_eq!(kept["before_read"], json!({"row": null}));
        assert_eq!(kept["after_written"], json!({"row": {"id": "r"}}));
        assert_eq!(
            sent[1],
            (
                "PUT /api/jobs/p-1/steps/a-1".into(),
                json!({"status": "completed"})
            )
        );
    }

    #[tokio::test]
    async fn a_refusal_is_recorded_and_a_lost_race_is_not_one() {
        for status in [403, 409, 422] {
            let (ended, _, sent) = run(
                packet("approved", "ready"),
                vec![(status, json!("no"))],
                RULE,
            )
            .await;
            ended.unwrap();
            assert_eq!(sent[0].1["disposition"], "refused", "{status}");
            assert_eq!(sent[0].1["audit_row"], "none", "{status}");
        }
        let (ended, asked, sent) = run(
            packet("approved", "ready"),
            vec![(409, json!("ask again")), (200, written())],
            RULE,
        )
        .await;
        ended.unwrap();
        assert_eq!(
            (asked.len(), &sent[0].1["disposition"]),
            (2, &json!("applied"))
        );
    }

    /// The step's completion asks for its declared fields, so an answer
    /// without one of them would be recorded and never close the step.
    #[test]
    fn every_recorded_answer_fills_the_steps_declared_fields() {
        let row =
            boss_testing::repo_root().join("infra/platform/workflows/change-a-privilege.toml");
        let rows = boss_jobs::seed_loader::load_workflows(row).unwrap();
        let step = rows[0]
            .steps
            .iter()
            .find(|step| step.title == APPLY_STEP)
            .unwrap();
        for (status, body) in [(200, written()), (403, json!("no")), (409, json!("no"))] {
            let fields = Value::Object(recorded(status, &body.to_string()).unwrap());
            boss_jobs::step_registry::StepRegistry::validate_authored_fields(&step.fields, &fields)
                .unwrap_or_else(|e| panic!("{status}: {e:?}"));
        }
    }

    #[tokio::test]
    async fn no_answer_leaves_the_step_open() {
        for (status, body) in [
            (401, json!("who")),
            (500, json!("broken")),
            (503, json!("dark")),
            (200, json!({"ok": true})),
        ] {
            let (ended, _, sent) =
                run(packet("approved", "ready"), vec![(status, body)], RULE).await;
            assert!(!ended.unwrap_err().is_permanent(), "{status}");
            assert!(sent.is_empty(), "{status}: {sent:?}");
        }
    }

    /// The policy write and its receipt are two writes. With the second one
    /// lost the change IS made and the step stays open; the next delivery
    /// is answered with the same audit row and records it.
    #[tokio::test]
    async fn an_applied_change_whose_receipt_was_lost_is_recorded_by_the_next_delivery() {
        const RECEIPT: &str = "PATCH /api/jobs/p-1/steps/a-1/metadata";
        const COMPLETION: &str = "PUT /api/jobs/p-1/steps/a-1";
        for lost in [RECEIPT, COMPLETION] {
            let approved = || vec![("/api/jobs/p-1", packet("approved", "ready"))];
            let (policy, asked) = door(vec![(200, written())]).await;
            let dark = crate::handlers::listing_stub::serve(approved()).await;
            dark.refuse(lost);
            let ended = PolicyApplySignedChange::new(&dark.base, &policy)
                .invoke(&[], &ctx(RULE))
                .await;
            assert!(!ended.unwrap_err().is_permanent(), "{lost}: asked again");
            assert_eq!(asked.lock().unwrap().len(), 1, "{lost}: the change is made");
            assert!(dark.sent().iter().all(|(to, _)| to != COMPLETION), "{lost}");

            let back = crate::handlers::listing_stub::serve(approved()).await;
            PolicyApplySignedChange::new(&back.base, &policy)
                .invoke(&[], &ctx(RULE))
                .await
                .unwrap();
            let sent = back.sent();
            assert_eq!(sent[0].1["audit_row"], "41", "{lost}");
            assert_eq!(sent[1].0, COMPLETION, "{lost}");
        }
    }

    #[tokio::test]
    async fn nothing_is_asked_without_an_approval_or_twice_or_under_another_name() {
        for job in [
            packet("rejected", "pending"),
            packet("approved", "completed"),
        ] {
            let (ended, asked, sent) = run(job, vec![(200, written())], RULE).await;
            ended.unwrap();
            assert!(asked.is_empty() && sent.is_empty(), "{asked:?} {sent:?}");
        }
        let (ended, asked, _) = run(
            packet("approved", "ready"),
            vec![(200, written())],
            "another-rule",
        )
        .await;
        assert!(ended.unwrap_err().is_permanent());
        assert!(asked.is_empty());
    }
}
