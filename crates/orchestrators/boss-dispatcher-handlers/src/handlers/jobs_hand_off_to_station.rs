//! `jobs.hand_off_to_station` — a protocol step that names only a
//! station is handed to that station the moment it is ready (backlog
//! 074cb7c8 car 2; design ac03ddee; the hand-off step David approved
//! 2026-12-05T18:34:44Z).
//!
//! THE CASE. Car 1 (train #2181) gave a protocol a step kind,
//! `at-station`, whose metadata names a station and nothing else, and a
//! door, `POST /api/jobs/{id}/steps/{step}/admit`, that hands the packet
//! to that station: the station's own declared protocol is admitted as a
//! frame in one transaction, the step goes active, and the frame's return
//! completes it with the outcome. Until now the door was called by a
//! caller. A ready at-station step that no one hands off waits forever:
//! nothing else completes it (its completion is external, and the step
//! door refuses a manual completion).
//!
//! WHAT IT DOES. On `step.ready.at-station` it calls the admit door for
//! that step, attributed to the rule. The door does every judgement:
//! which station, whether it declares a protocol, whether a trust
//! boundary holds the packet for David, and the idempotent push id that
//! makes a redelivered event one admission. This handler decides nothing.
//!
//! WHAT IT ANSWERS. 2xx: handed off. 409: the station refused (no
//! protocol, a trust boundary, a retired station) and the door has
//! recorded why on the step, which stays ready — retrying cannot change
//! that, so the firing is answered and journalled, not dead-lettered.
//! 404: the step is gone or no longer this packet's — nothing to hand
//! off. Anything else is a downstream fault to retry.

use async_trait::async_trait;
use boss_dispatcher::rules::expr::Value;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext};
use std::sync::Arc;

use super::common::{StepEvent, dispatcher_actor_header, sim_origin_value};

/// The handler's registered name.
pub const HANDLER: &str = "jobs.hand_off_to_station";

/// The step kind this handler hands off: `station_frames::AT_STATION`.
pub const KIND: &str = boss_jobs::station_frames::AT_STATION;

pub struct JobsHandOffToStation {
    client: boss_core::machine_token::Client,
    jobs_base: String,
}

impl JobsHandOffToStation {
    pub fn new(jobs_base: impl Into<String>) -> Arc<Self> {
        Self::with_client(crate::handlers::common::api_client(), jobs_base)
    }

    pub fn with_client(
        client: boss_core::machine_token::Client,
        jobs_base: impl Into<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            client,
            jobs_base: jobs_base.into(),
        })
    }
}

#[async_trait]
impl Handler for JobsHandOffToStation {
    fn name(&self) -> &'static str {
        HANDLER
    }

    async fn invoke(
        &self,
        _args: &[(String, Value)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let ev = StepEvent::from_payload(&ctx.event_payload)?;
        // The rule listens on this kind's topic; a payload of another
        // kind is not this rule's to hand off.
        if ev.kind != KIND {
            return Ok(());
        }
        let url = format!(
            "{}/api/jobs/{}/steps/{}/admit",
            self.jobs_base.trim_end_matches('/'),
            ev.job_id,
            ev.step_id,
        );
        let resp = self
            .client
            .post(&url)
            .header("x-boss-user", dispatcher_actor_header(&ctx.rule_name))
            .header("x-sim-origin", sim_origin_value())
            .send()
            .await
            .map_err(|e| HandlerError::Downstream(format!("POST {url}: {e}")))?;
        let status = resp.status();
        if status.is_success() {
            return Ok(());
        }
        let text = resp.text().await.unwrap_or_default();
        match status.as_u16() {
            409 => {
                // The station refused and the door recorded why on the
                // step (admission_refused), which stays ready for a
                // person or a republished station: a retry reads the
                // same refusal.
                tracing::info!(
                    job_id = %ev.job_id, step_id = %ev.step_id,
                    "hand_off_to_station: the station refused the hand-off (recorded on the step) — {text}"
                );
                Ok(())
            }
            404 => {
                tracing::info!(
                    job_id = %ev.job_id, step_id = %ev.step_id,
                    "hand_off_to_station: the step is not this packet's now — nothing to hand off: {text}"
                );
                Ok(())
            }
            _ => Err(HandlerError::Downstream(format!(
                "POST {url} returned {status}: {text}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Json;
    use axum::extract::Path;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::post;
    use serde_json::json;
    use std::sync::Mutex;

    const JOB: &str = "11111111-1111-1111-1111-111111111111";
    const STEP: &str = "22222222-2222-2222-2222-222222222222";
    const RULE: &str = "a-ready-at-station-step-is-handed-to-its-station";

    type Calls = Arc<Mutex<Vec<(String, String, String)>>>;

    /// A jobs API whose admit door answers `status` with `body`, and
    /// records each call: job, step and the acting header.
    async fn mock_admit(status: StatusCode, body: serde_json::Value) -> (String, Calls) {
        let calls: Calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        let app = axum::Router::new().route(
            "/api/jobs/{id}/steps/{step}/admit",
            post(
                move |Path((id, step)): Path<(String, String)>, headers: HeaderMap| {
                    let seen = seen.clone();
                    let body = body.clone();
                    async move {
                        let who = headers
                            .get("x-boss-user")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or_default()
                            .to_string();
                        seen.lock().unwrap().push((id, step, who));
                        (status, Json(body)).into_response()
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}"), calls)
    }

    fn ctx(kind: &str) -> InvocationContext {
        InvocationContext {
            event_timestamp: None,
            rule_name: RULE.into(),
            triggering_event_id: "evt-1".into(),
            triggering_topic: format!("step.ready.{kind}"),
            event_payload: json!({
                "job_id": JOB, "step_id": STEP, "kind": kind,
                "subject_kind": "custom", "subject_id": "bosspipeline",
                "metadata": {"station": "8b0c7a52-5d43-4f2e-9a43-3d1f0c2f2a10"}
            }),
        }
    }

    #[tokio::test]
    async fn a_ready_at_station_step_is_handed_to_its_station_by_the_rule() {
        let (base, calls) =
            mock_admit(StatusCode::OK, json!({"admitted": {"frame_id": "f"}})).await;
        let h = JobsHandOffToStation::with_client(crate::handlers::common::api_client(), base);
        h.invoke(&[], &ctx(KIND)).await.expect("handed off");
        let calls = calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "one admit call: {calls:?}");
        assert_eq!((calls[0].0.as_str(), calls[0].1.as_str()), (JOB, STEP));
        assert_eq!(
            calls[0].2,
            dispatcher_actor_header(RULE),
            "attributed to the rule, never a person"
        );
    }

    #[tokio::test]
    async fn a_station_that_refuses_is_answered_once_not_retried() {
        let (base, calls) = mock_admit(
            StatusCode::CONFLICT,
            json!({"refused": "station declares no admits_with"}),
        )
        .await;
        let h = JobsHandOffToStation::with_client(crate::handlers::common::api_client(), base);
        let r = h.invoke(&[], &ctx(KIND)).await;
        assert!(
            r.is_ok(),
            "the door recorded why; a retry changes nothing: {r:?}"
        );
        assert_eq!(calls.lock().unwrap().len(), 1, "it asked the door");
    }

    #[tokio::test]
    async fn a_step_that_left_is_nothing_to_hand_off() {
        let (base, calls) = mock_admit(StatusCode::NOT_FOUND, json!("step not found")).await;
        let h = JobsHandOffToStation::with_client(crate::handlers::common::api_client(), base);
        assert!(h.invoke(&[], &ctx(KIND)).await.is_ok());
        assert_eq!(calls.lock().unwrap().len(), 1, "it asked the door");
    }

    #[tokio::test]
    async fn a_door_fault_is_retried() {
        let (base, calls) = mock_admit(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!("database unavailable"),
        )
        .await;
        let h = JobsHandOffToStation::with_client(crate::handlers::common::api_client(), base);
        let r = h.invoke(&[], &ctx(KIND)).await;
        assert!(
            matches!(r, Err(HandlerError::Downstream(ref m)) if m.contains("500")),
            "a fault is a retry, naming the status: {r:?}"
        );
        assert_eq!(calls.lock().unwrap().len(), 1, "it asked the door");
    }

    #[tokio::test]
    async fn another_kind_is_not_this_rules_to_hand_off() {
        let (base, calls) = mock_admit(StatusCode::OK, json!({})).await;
        let h = JobsHandOffToStation::with_client(crate::handlers::common::api_client(), base);
        assert!(h.invoke(&[], &ctx("task")).await.is_ok());
        assert!(calls.lock().unwrap().is_empty(), "no door call");
    }
}
