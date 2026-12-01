//! `jobs.end_qualification_with_its_car` — an open `car-qualification`
//! packet nobody holds ends `refused`, saying why, once its car has left
//! the set a qualification may be opened on (backlog d5676e2d, finding N2
//! of car 9df91203).
//!
//! THE CASE. A car gets a registered probe, or is proven, abandoned or
//! closed some other way, while its qualification waits for a run. The
//! next `--qualify` refuses the car before it reaches the packet, so
//! nothing but a hand ended it.
//!
//! WHAT IT JUDGES. [`left_the_set`] on the car read now: the same
//! judgement `boss dispatch <car> --qualify` refuses on, so a packet ends
//! here only where that door would hand out no run for it.
//!
//! WHAT IT LEAVES ALONE. A packet whose `qualify` is held: its run reads
//! the car itself, and a qualification that PROVES its car closes the car
//! while its own run still holds the step, with its `proven` to record.
//! The write is the conditional door's ([`ending`]), so a run that claims
//! between the read and the write keeps the packet. A run that dies is
//! reclaimed by its own rules and the next tick judges the packet again.
//!
//! A car that cannot be read is never one that left (builder rule 21.2):
//! that packet is refused and named, and the others are still judged.

use std::sync::Arc;

use async_trait::async_trait;
use boss_core::partition::Partition;
use boss_dispatcher::rules::expr::Value as ExprValue;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext};
use boss_jobs::car_qualification::{Ending, KIND, answer, ending, left_the_set, unheld};
use serde_json::Value;
use uuid::Uuid;

use super::common::{
    api_client, dispatcher_actor_header, get_json, jobs_where, row_or_refuse, sim_origin_value,
};

/// The handler's registered name.
pub const HANDLER: &str = "jobs.end_qualification_with_its_car";

pub struct JobsEndQualificationWithItsCar {
    client: boss_core::machine_token::Client,
    jobs_base: String,
}

impl JobsEndQualificationWithItsCar {
    pub fn new(jobs_base: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            client: api_client(),
            jobs_base: jobs_base.into(),
        })
    }

    fn base(&self) -> &str {
        self.jobs_base.trim_end_matches('/')
    }

    /// Judge one packet; `true` when this call ended it.
    async fn judge(&self, packet: &Value, rule: &str) -> Result<bool, HandlerError> {
        let Some(waiting) = unheld(packet) else {
            return Ok(false);
        };
        let uuid = |v: &Value, what: &str| {
            v.as_str()
                .and_then(|id| id.parse::<Uuid>().ok())
                .ok_or_else(|| HandlerError::Downstream(format!("its {what} is not a full id")))
        };
        let id = uuid(&packet["id"], "id")?;
        let sid = uuid(&waiting["id"], "step")?;
        let car_id = uuid(&packet["metadata"]["car"], "car")?;
        let car = get_json(
            &self.client,
            &format!("{}/api/jobs/{car_id}", self.base()),
            rule,
        )
        .await?;
        let car = row_or_refuse(car, "the car").map_err(HandlerError::Downstream)?;
        if car["id"].as_str() != Some(&car_id.to_string())
            || car["kind"] != boss_jobs::regions::CAR_KIND
            || !car["status"].is_string()
        {
            return Err(HandlerError::Downstream(format!(
                "the read of its car {car_id} answered no such car"
            )));
        }
        let Some(why) = left_the_set(&car) else {
            return Ok(false);
        };
        let findings = format!(
            "Car {car_id} is no longer one a qualification may be opened on: {why}. No run held \
             this packet, and nothing of the car was judged. Ended by the dispatcher rule {rule}."
        );
        let url = format!("{}/api/jobs/{id}/steps/{sid}/complete-if", self.base());
        let response = self
            .client
            .post(&url)
            .header("x-boss-user", dispatcher_actor_header(rule))
            .header("x-sim-origin", sim_origin_value())
            .json(&ending(waiting, "refused", &findings, Uuid::new_v4()))
            .send()
            .await
            .map_err(|e| HandlerError::Downstream(format!("POST {url}: {e}")))?;
        let status = response.status();
        let said = response.text().await.unwrap_or_default();
        let body = serde_json::from_str(&said).unwrap_or(Value::Null);
        match answer(status.as_u16(), &body) {
            Some(Ending::Ended) => {
                tracing::info!(rule, packet = %id, car = %car_id, why, "{HANDLER}: ended");
                Ok(true)
            }
            Some(Ending::Taken) => {
                tracing::info!(rule, packet = %id, "{HANDLER}: taken as it was read, left alone");
                Ok(false)
            }
            None => Err(HandlerError::Downstream(format!(
                "POST {url} returned {status}: {said}"
            ))),
        }
    }
}

#[async_trait]
impl Handler for JobsEndQualificationWithItsCar {
    fn name(&self) -> &'static str {
        HANDLER
    }

    async fn invoke(
        &self,
        _args: &[(String, ExprValue)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        // A qualification is real work; a simulated hour is not its firing.
        if !Partition::from_event_payload(&ctx.event_payload).is_real() {
            return Ok(());
        }
        let rule = ctx.rule_name.as_str();
        let filter = format!("kind={KIND}&status=open&partition=real");
        let open = jobs_where(&self.client, self.base(), &filter, rule).await?;
        let mut ended = 0usize;
        let mut errors: Vec<String> = Vec::new();
        // One packet's failed read or refused write never costs the others
        // theirs; every failure is the one error at the end.
        for packet in open
            .iter()
            .filter(|p| p["kind"] == KIND && p["status"] == "open")
        {
            match self.judge(packet, rule).await {
                Ok(true) => ended += 1,
                Ok(false) => {}
                Err(e) => errors.push(format!("packet {}: {e}", packet["id"])),
            }
        }
        tracing::info!(
            rule,
            open = open.len(),
            ended,
            failed = errors.len(),
            "{HANDLER} pass done"
        );
        if errors.is_empty() {
            Ok(())
        } else {
            Err(HandlerError::Downstream(format!(
                "{HANDLER}: {} packet(s) not judged this pass: {}",
                errors.len(),
                errors.join(" | ")
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::body::Bytes;
    use axum::http::{Method, StatusCode, Uri};
    use axum::response::IntoResponse;
    use boss_dispatcher::rules::registry::parse_raw_path;
    use boss_testing::dispatcher_rules_dir;
    use serde_json::json;
    use std::sync::Mutex;

    const RULE: &str = "a-qualification-ends-when-its-car-leaves-the-set";
    const LIST: &str =
        "/api/jobs?kind=car-qualification&status=open&partition=real&full=true&limit=500&offset=0";

    fn ctx() -> InvocationContext {
        InvocationContext {
            rule_name: RULE.into(),
            triggering_event_id: "clock-tick:2026-12-01T14".into(),
            triggering_topic: "clock.tick".into(),
            event_payload: json!({ "_at": "2026-12-01T14:00:00Z" }),
            event_timestamp: None,
        }
    }

    fn id(n: u128) -> String {
        Uuid::from_u128(n).to_string()
    }

    /// Packet `n` on car `n + 100`, `qualify` at `status`.
    fn packet(n: u128, status: &str) -> Value {
        json!({
            "id": id(n), "kind": KIND, "status": "open",
            "metadata": { "car": id(n + 100), "commit": "c" },
            "steps": [{ "id": id(n + 200), "spec_slug": "qualify", "status": status,
                        "assignee_id": null, "metadata": {} }],
        })
    }

    fn car(n: u128) -> Value {
        json!({
            "id": id(n + 100), "kind": "ship-a-change", "status": "open",
            "metadata": { "merged": "true", "proof_event": "an event" },
            "steps": [{ "spec_slug": "proven", "status": "ready" }],
        })
    }

    type Writes = Arc<Mutex<Vec<(String, Value)>>>;

    /// The jobs API holding `packets` and `cars`, whose conditional door
    /// answers `door`.
    async fn serving(
        packets: Vec<Value>,
        cars: Vec<Value>,
        door: (StatusCode, &'static str),
    ) -> (String, Writes) {
        let writes: Writes = Arc::default();
        let log = writes.clone();
        let app = Router::new().fallback(move |method: Method, uri: Uri, body: Bytes| {
            let answer = if method != Method::GET {
                let sent = serde_json::from_slice(&body).unwrap_or(Value::Null);
                log.lock().unwrap().push((format!("{method} {uri}"), sent));
                (door.0, axum::Json(json!({ "outcome": door.1 }))).into_response()
            } else if uri == LIST {
                axum::Json(json!({ "total": packets.len(), "data": packets })).into_response()
            } else {
                match cars
                    .iter()
                    .find(|c| uri.path() == format!("/api/jobs/{}", c["id"].as_str().unwrap()))
                {
                    Some(car) => axum::Json(car.clone()).into_response(),
                    None => StatusCode::NOT_FOUND.into_response(),
                }
            };
            async move { answer }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, writes)
    }

    const DONE: (StatusCode, &str) = (StatusCode::OK, "completed");

    async fn firing(
        packets: Vec<Value>,
        cars: Vec<Value>,
        door: (StatusCode, &'static str),
    ) -> (Result<(), HandlerError>, Vec<(String, Value)>) {
        let (base, writes) = serving(packets, cars, door).await;
        let answer = JobsEndQualificationWithItsCar::new(base)
            .invoke(&[], &ctx())
            .await;
        let wrote = writes.lock().unwrap().clone();
        (answer, wrote)
    }

    /// N2 itself: the forge proved the car, and the packet waiting for a
    /// run ends by itself, saying so, on the status and holder it read.
    #[tokio::test]
    async fn a_packet_whose_car_left_the_set_ends_refused_and_says_why() {
        let mut proven = car(1);
        proven["status"] = json!("closed");
        proven["metadata"]["outcome"] = json!("merged");
        let mut probed = car(2);
        probed["metadata"]["proof_probe"] = json!("true");
        let (answer, wrote) = firing(
            vec![packet(1, "ready"), packet(2, "ready"), packet(3, "ready")],
            vec![proven, probed, car(3)],
            DONE,
        )
        .await;
        answer.expect("every packet is judged");
        assert_eq!(wrote.len(), 2, "{wrote:?}");
        for (n, (path, body)) in (1u128..).zip(&wrote) {
            assert_eq!(
                *path,
                format!("POST /api/jobs/{}/steps/{}/complete-if", id(n), id(n + 200))
            );
            assert_eq!(
                body["expected"],
                json!({ "status": "ready", "assignee_id": null })
            );
            assert_eq!(body["evidence"]["outcome"], "refused");
            let says = body["evidence"]["findings"].as_str().unwrap();
            assert!(says.contains(&id(n + 100)) && says.contains(RULE), "{says}");
        }
        let says = |n: usize| wrote[n].1["evidence"]["findings"].as_str().unwrap();
        assert!(says(0).contains("outcome merged"), "{}", says(0));
        assert!(says(1).contains("registered probe"), "{}", says(1));
    }

    /// A qualification that proves its car closes the car while its run
    /// still holds the step: that packet is its run's to end.
    #[tokio::test]
    async fn a_packet_somebody_holds_or_has_ended_is_left_alone() {
        for status in ["active", "completed", "pending"] {
            let mut closed = car(1);
            closed["status"] = json!("closed");
            let (answer, wrote) = firing(vec![packet(1, status)], vec![closed], DONE).await;
            answer.expect(status);
            assert_eq!(wrote, vec![], "{status}");
        }
    }

    #[tokio::test]
    async fn a_claim_that_lands_first_keeps_the_packet() {
        let mut closed = car(1);
        closed["status"] = json!("closed");
        let taken = (StatusCode::CONFLICT, "precondition_failed");
        let (answer, wrote) = firing(vec![packet(1, "ready")], vec![closed], taken).await;
        answer.expect("a refusal of the precondition is an answer");
        assert_eq!(wrote.len(), 1);
    }

    /// An unread car is never one that left, and it costs no other packet
    /// its judgement.
    #[tokio::test]
    async fn a_packet_whose_car_cannot_be_read_is_named_and_the_others_are_judged() {
        let mut closed = car(3);
        closed["status"] = json!("closed");
        let mut stranger = car(2);
        stranger["kind"] = json!("user-feedback");
        stranger["status"] = json!("closed");
        let mut unnamed = packet(4, "ready");
        unnamed["metadata"]["car"] = json!("77fb2bb2");
        let (answer, wrote) = firing(
            vec![
                packet(1, "ready"),
                packet(2, "ready"),
                unnamed,
                packet(3, "ready"),
            ],
            vec![stranger, closed],
            DONE,
        )
        .await;
        let why = answer.expect_err("three could not be judged").to_string();
        for n in [1, 2, 4] {
            assert!(why.contains(&id(n)), "{n}: {why}");
        }
        assert_eq!(wrote.len(), 1, "{wrote:?}");
        assert!(wrote[0].0.contains(&id(3)));
    }

    #[tokio::test]
    async fn an_answer_that_is_not_the_doors_is_a_failure_the_firing_reports() {
        let mut closed = car(1);
        closed["status"] = json!("closed");
        let failed = (StatusCode::INTERNAL_SERVER_ERROR, "completed");
        let (answer, _) = firing(vec![packet(1, "ready")], vec![closed], failed).await;
        assert!(answer.unwrap_err().to_string().contains("500"));
        // A listing that did not answer is no listing.
        let dark = JobsEndQualificationWithItsCar::new("http://127.0.0.1:9");
        assert!(dark.invoke(&[], &ctx()).await.is_err());
    }

    #[tokio::test]
    async fn a_simulated_tick_reads_nothing() {
        let mut simulated = ctx();
        simulated.event_payload["_partition"] = json!("simulated");
        let dark = JobsEndQualificationWithItsCar::new("http://127.0.0.1:9");
        dark.invoke(&[], &simulated).await.expect("it returns");
    }

    /// The shipped rule runs this handler on the hour.
    #[test]
    fn the_shipped_rule_runs_it_hourly() {
        let rule = parse_raw_path(dispatcher_rules_dir())
            .expect("the shipped rules parse")
            .rules
            .into_iter()
            .find(|r| r.name == RULE)
            .expect("the rule ships");
        assert_eq!(
            rule.schedule.expect("a clock rule").cadence,
            boss_core::calendar::Cadence::Hourly
        );
        assert_eq!(rule.do_steps[0].handler, HANDLER);
    }
}
