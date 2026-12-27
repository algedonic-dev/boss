//! Board lock starvation is read from firing records, outside the conductor lock.
//! The rule declares the streak length. One newest pending claim is not a
//! completed attempt; an unknown or different outcome inside the streak breaks it.

use super::alarm_item::{self, Occurrence};
use super::common::{
    Retraction, api_client, complete_step, get_json, jobs_where, owner_for_filing, recovery_note,
    retraction, rows_or_refuse, withdrawal_fields, write_json,
};
use async_trait::async_trait;
use boss_dispatcher::rules::{
    expr::Value,
    handler::{Handler, HandlerError, InvocationContext, arg},
};
use serde_json::{Value as Json, json};
use std::{collections::HashSet, sync::Arc};

const HANDLER: &str = "cadence.board_lock_alarm";

fn lock_streak(rows: &[Json], n: usize, min_depth: u64) -> bool {
    // The cadence's per-rule guard permits one newest in-flight attempt.
    // Never skip an older missing outcome inside the completed window.
    let rows = if rows.first().is_some_and(|r| r["detail"]["rc"].is_null()) {
        &rows[1..]
    } else {
        rows
    };
    let mut ids = HashSet::new();
    n > 0
        && rows.len() >= n
        && rows.iter().take(n).all(|row| {
            let detail = &row["detail"];
            row["firing_id"]
                .as_str()
                .is_some_and(|id| !id.is_empty() && ids.insert(id))
                && detail["rc"].as_i64().is_some_and(|rc| rc != 0)
                && detail["dock_depth"]
                    .as_u64()
                    .is_some_and(|d| d >= min_depth)
                && detail["board_decision"]["decision"] == "held"
                && detail["board_decision"]["reason"]
                    .as_str()
                    .is_some_and(|s| {
                        s.starts_with(boss_jobs::board_decision::CONDUCTOR_LOCK_HELD_PREFIX)
                    })
        })
}

pub struct BoardLockAlarm {
    client: boss_core::machine_token::Client,
    base: String,
    owner: Arc<dyn boss_core::platform_owner::PlatformOwner>,
}

impl BoardLockAlarm {
    pub fn new(
        base: impl Into<String>,
        owner: Arc<dyn boss_core::platform_owner::PlatformOwner>,
    ) -> Arc<Self> {
        Arc::new(Self {
            client: api_client(),
            base: base.into(),
            owner,
        })
    }
}

#[async_trait]
impl Handler for BoardLockAlarm {
    fn name(&self) -> &'static str {
        HANDLER
    }

    async fn invoke(
        &self,
        args: &[(String, Value)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let n = match arg(args, "n") {
            Some(Value::Int(n)) if (1..=48).contains(n) => *n as usize,
            _ => {
                return Err(HandlerError::Permanent(
                    "board lock alarm needs n in 1..=48".into(),
                ));
            }
        };
        let rule = &ctx.rule_name;
        let base = self.base.trim_end_matches('/');
        let at = ctx
            .event_payload
            .get("_at")
            .and_then(Json::as_str)
            .ok_or_else(|| {
                HandlerError::Permanent("board lock alarm needs a sub-day _at".into())
            })?;
        chrono::DateTime::parse_from_rfc3339(at)
            .map_err(|e| HandlerError::Permanent(e.to_string()))?;
        let rules = get_json(&self.client, &format!("{base}/api/cadence/rules"), rule).await?;
        let rules = rules.as_array().ok_or_else(|| {
            HandlerError::Downstream("cadence rules did not answer an array".into())
        })?;
        let dock = get_json(
            &self.client,
            &format!("{base}/api/stations/loading-dock/queue"),
            rule,
        )
        .await?;
        let cars: Vec<Json> =
            rows_or_refuse(&dock, "loading-dock queue").map_err(HandlerError::Downstream)?;
        if dock["total"].as_u64() != Some(cars.len() as u64) {
            return Err(HandlerError::Downstream(
                "loading-dock queue is incomplete or has no total; current depth is unknown".into(),
            ));
        }
        // The station's predicate is the dock definition; like cadence's
        // depth probe, exclude only red re-gates still being retried.
        let current_depth = cars
            .iter()
            .filter(|car| {
                car.get("metadata")
                    .and_then(boss_jobs::dock_red::regate_red)
                    .is_none_or(|r| r.garaged)
            })
            .count() as u64;
        let trains = jobs_where(&self.client, base, "kind=pr-train&status=open", rule).await?;
        let track_clear = !trains
            .iter()
            .any(boss_jobs::board_decision::train_holds_track);
        // A paged read, not a truncated dedup window. Each alarm is keyed by
        // cadence name; a completed streak after recovery is a new incident.
        let open = jobs_where(
            &self.client,
            base,
            "kind=backlog-item&status=open&metadata_has=board_lock_rule",
            rule,
        )
        .await?;
        for cadence in rules.iter().filter(|r| {
            r["basis"] == "queue-depth"
                && boss_jobs::cadence::departs_a_train(r["verb"].as_str().unwrap_or(""))
        }) {
            let name = cadence["name"]
                .as_str()
                .filter(|s| s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
                .ok_or_else(|| HandlerError::Downstream("cadence name unread or unsafe".into()))?;
            let depth = cadence["min_dock_depth"]
                .as_u64()
                .filter(|d| *d > 0)
                .ok_or_else(|| HandlerError::Downstream("cadence threshold unread".into()))?;
            let history_limit = n + 1;
            let history = get_json(
                &self.client,
                &format!("{base}/api/cadence/rules/{name}/firings?limit={history_limit}"),
                rule,
            )
            .await?;
            let rows = history.as_array().ok_or_else(|| {
                HandlerError::Downstream("cadence history did not answer an array".into())
            })?;
            if rows.iter().any(|r| r["rule_name"] != name) {
                return Err(HandlerError::Downstream(
                    "cadence history answered another rule".into(),
                ));
            }
            let alarms: Vec<_> = open
                .iter()
                .filter(|j| {
                    j["metadata"]["board_lock_rule"] == name
                        && j["metadata"]["recovered_at"].is_null()
                })
                .collect();
            if lock_streak(rows, n, depth) && current_depth >= depth && track_clear {
                // Through the one helper every alarm raises with (backlog
                // f4b0ad41): no open item files; a streak still standing on
                // the open item writes nothing; a streak back on an item told
                // RECOVERED is a relapse appended to it, never a second item.
                let owner = owner_for_filing(self.owner.as_ref(), rule).await;
                let body = json!({"kind":"backlog-item","title":format!("BOARDING HELD: {name} lost the conductor lock {n} consecutive times"),
                    "subject":{"subject_kind":"custom","id":name},"owner_id":owner,"priority":"critical","status":"open","tags":[],
                    "metadata":{"input_channel":super::common::lane_label(boss_jobs::channels::InputChannel::Telemetry),"area":"delivery","board_lock_rule":name,
                    "description":format!("At {at}, the newest {n} completed firings each found the conductor lock held with dock depth at least {depth} (one newest pending claim may be set aside). The complete firing evidence below names the holder and waited time; no board ran. Investigate the holder and its runtime; do not hand remove the lock."),
                    "board_lock_evidence":rows,"dock_depth_observed":current_depth,"track_clear_observed":track_clear,"reporter":HANDLER}});
                let newest = rows
                    .iter()
                    .find_map(|r| r["detail"]["board_decision"]["reason"].as_str())
                    .unwrap_or("reason unread");
                let occ = Occurrence::new(
                    at,
                    format!(
                        "the newest {n} completed firings of {name} found the conductor lock held at dock depth {current_depth}; newest: {newest}"
                    ),
                );
                alarm_item::raise(
                    &self.client,
                    base,
                    alarm_item::open_item(&open, "board_lock_rule", name),
                    body,
                    &occ,
                    Default::default(),
                    rule,
                )
                .await?;
            } else if rows.first().is_some_and(|r| {
                r["detail"]["rc"].as_i64().is_some()
                    && r["detail"]["dock_depth"].as_u64().is_some()
                    && boss_jobs::board_decision::BoardDecision::of_detail(&r["detail"]).is_some()
                    && !lock_streak(std::slice::from_ref(r), 1, depth)
            }) {
                // Pending/absent telemetry is not recovery. A completed
                // decision breaking the consecutive streak is evidence.
                for alarm in alarms {
                    let id = alarm["id"]
                        .as_str()
                        .ok_or_else(|| HandlerError::Downstream("alarm id unread".into()))?;
                    let evidence = format!(
                        "{name}'s newest completed firing {} broke the lock-contention streak: {}",
                        rows[0]["firing_id"], rows[0]["detail"]
                    );
                    match retraction(alarm) {
                        Some(Retraction::Complete { step_id, .. }) => {
                            complete_step(
                                &self.client,
                                base,
                                id,
                                &step_id,
                                withdrawal_fields(&evidence, HANDLER, at),
                                rule,
                            )
                            .await?
                        }
                        Some(Retraction::Annotate { why_open }) => {
                            write_json(
                                &self.client,
                                reqwest::Method::PATCH,
                                &format!("{base}/api/jobs/{id}/metadata"),
                                &json!(recovery_note(&evidence, HANDLER, at, &why_open)),
                                rule,
                            )
                            .await?
                        }
                        None => {
                            return Err(HandlerError::Downstream(format!(
                                "alarm {id} has no retractable step"
                            )));
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn held(id: &str) -> serde_json::Value {
        json!({"firing_id":id,"rule_name":"board","detail":{"rc":4,"dock_depth":8,
            "board_decision":{"decision":"held","reason":"BOARDING HELD — conductor lock: refresh pid 42"}}})
    }

    #[test]
    fn only_consecutive_lock_refusals_at_threshold_alarm() {
        let rows = vec![held("c"), held("b"), held("a")];
        assert!(lock_streak(&rows, 3, 1));
        assert!(!lock_streak(&rows[..2], 3, 1));
        let mut mixed = rows.clone();
        mixed[1]["detail"]["board_decision"] = json!({"decision":"boarded","cars":2});
        assert!(!lock_streak(&mixed, 3, 1));
        mixed[1] = held("b");
        mixed[1]["detail"]["dock_depth"] = json!(0);
        assert!(!lock_streak(&mixed, 3, 1));
        mixed[1] = held("b");
        mixed[1]["detail"]["rc"] = serde_json::Value::Null;
        assert!(!lock_streak(&mixed, 3, 1));
        mixed[1] = held("b");
        mixed[1]["detail"]["board_decision"]["reason"] = json!("track occupied");
        assert!(!lock_streak(&mixed, 3, 1));
        assert!(!lock_streak(&rows, 0, 1));
    }

    #[test]
    fn a_new_board_still_waiting_does_not_hide_the_completed_refusal_streak() {
        let pending = json!({"firing_id":"d","rule_name":"board","detail":{"dock_depth":8}});
        assert!(lock_streak(
            &[pending, held("c"), held("b"), held("a")],
            3,
            1
        ));
    }

    /// AN OPEN ALARM UPDATES ITS ITEM (backlog f4b0ad41). An alarm a
    /// machine told RECOVERED but that stays open on its chosen route is
    /// still THE item for that cadence: a returning streak is a relapse
    /// appended to it, never a second urgent item beside it.
    #[tokio::test]
    async fn a_streak_back_on_an_alarm_told_recovered_appends_to_it_and_files_nothing() {
        use axum::{
            Json as Body, Router,
            extract::{Path, RawQuery, State},
            routing::{get, patch, put},
        };
        use std::sync::Mutex;
        #[derive(Default)]
        struct Record {
            posts: usize,
            patches: Vec<Json>,
        }
        type Shared = Arc<Mutex<Record>>;
        async fn rules() -> Body<Json> {
            Body(json!([{"name":"board","verb":"board","basis":"queue-depth","min_dock_depth":1}]))
        }
        async fn history() -> Body<Json> {
            Body(json!([held("c"), held("b"), held("a")]))
        }
        async fn dock() -> Body<Json> {
            Body(
                json!({"total":2,"data":[{"id":"car-0","metadata":{}},{"id":"car-1","metadata":{}}]}),
            )
        }
        async fn jobs(RawQuery(query): RawQuery) -> Body<Json> {
            if query.unwrap_or_default().contains("kind=pr-train") {
                return Body(json!({"total":0,"data":[]}));
            }
            Body(
                json!({"total":1,"data":[{"id":"alarm-1","status":"open","priority":"urgent",
                "metadata":{"board_lock_rule":"board","recovered_at":"2026-11-13T16:00:00Z",
                    "recovered_by":HANDLER,"recovery":"RECOVERED — a board boarded"},
                "steps":[{"id":"triage","spec_slug":"triage","status":"completed",
                    "metadata":{"disposition":"build"}}]}]}),
            )
        }
        async fn file(State(s): State<Shared>) -> Body<Json> {
            s.lock().unwrap().posts += 1;
            Body(json!({"id":"alarm-2"}))
        }
        async fn merge(
            State(s): State<Shared>,
            Path(_): Path<String>,
            Body(body): Body<Json>,
        ) -> axum::http::StatusCode {
            s.lock().unwrap().patches.push(body);
            axum::http::StatusCode::NO_CONTENT
        }
        async fn priority(Path(_): Path<String>) -> axum::http::StatusCode {
            axum::http::StatusCode::NO_CONTENT
        }
        let state: Shared = Arc::default();
        let app = Router::new()
            .route("/api/cadence/rules", get(rules))
            .route("/api/cadence/rules/board/firings", get(history))
            .route("/api/stations/loading-dock/queue", get(dock))
            .route("/api/jobs", get(jobs).post(file))
            .route("/api/jobs/{id}/metadata", patch(merge))
            .route("/api/jobs/{id}/priority", put(priority))
            .with_state(state.clone());
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", socket.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
        let handler = BoardLockAlarm::new(
            base,
            Arc::new(boss_core::platform_owner::Fixed("owner".into())),
        );
        let ctx = InvocationContext {
            rule_name: "board-lock-starvation-is-alarmed".into(),
            triggering_event_id: "tick".into(),
            triggering_topic: "clock.tick".into(),
            event_timestamp: None,
            event_payload: json!({"_at":"2026-11-13T17:00:00Z"}),
        };
        let args = vec![("n".into(), Value::Int(3))];
        handler.invoke(&args, &ctx).await.unwrap();
        let r = state.lock().unwrap();
        assert_eq!(
            r.posts, 0,
            "the open item takes the relapse; no second item"
        );
        let appended = r
            .patches
            .iter()
            .find(|p| p.get(super::super::alarm_item::OCCURRENCES).is_some())
            .expect("the relapse is appended to the open item");
        assert_eq!(appended[super::super::alarm_item::OCCURRENCES], 2);
        assert_eq!(
            appended[super::super::alarm_item::OCCURRENCE_LOG][0]["relapse"],
            true
        );
        assert_eq!(
            appended["recovered_at"],
            Json::Null,
            "the RECOVERED note is withdrawn"
        );
        drop(r);
        server.abort();
    }

    #[tokio::test]
    async fn the_alarm_files_once_recovers_and_rearms_without_the_conductor_lock() {
        use axum::{
            Json as Body, Router,
            extract::{Path, RawQuery, State},
            routing::{get, patch, put},
        };
        use std::sync::Mutex;
        #[derive(Default)]
        struct Record {
            history: Vec<Json>,
            jobs: Vec<Json>,
            posts: usize,
            unread: bool,
            depth: usize,
            trains: Vec<Json>,
        }
        type Shared = Arc<Mutex<Record>>;
        async fn rules() -> Body<Json> {
            Body(json!([{"name":"board","verb":"board","basis":"queue-depth","min_dock_depth":1}]))
        }
        async fn history(State(s): State<Shared>) -> axum::response::Response {
            use axum::response::IntoResponse;
            let r = s.lock().unwrap();
            if r.unread {
                return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            Body(json!(r.history)).into_response()
        }
        async fn dock(State(s): State<Shared>) -> Body<Json> {
            let depth = s.lock().unwrap().depth;
            let rows: Vec<_> = (0..depth)
                .map(|i| json!({"id":format!("car-{i}"),"metadata":{}}))
                .collect();
            Body(json!({"total":depth,"data":rows}))
        }
        async fn jobs(State(s): State<Shared>, RawQuery(query): RawQuery) -> Body<Json> {
            let r = s.lock().unwrap();
            if query.unwrap_or_default().contains("kind=pr-train") {
                return Body(json!({"total":r.trains.len(),"data":r.trains}));
            }
            let open: Vec<_> = r
                .jobs
                .iter()
                .filter(|j| j["status"] == "open")
                .cloned()
                .collect();
            Body(json!({"total":open.len(),"data":open}))
        }
        async fn file(State(s): State<Shared>, Body(mut body): Body<Json>) -> Body<Json> {
            let mut r = s.lock().unwrap();
            r.posts += 1;
            body["id"] = json!(format!("alarm-{}", r.posts));
            body["steps"] =
                json!([{"id":"triage","spec_slug":"triage","status":"ready","metadata":{}}]);
            r.jobs.push(body.clone());
            Body(body)
        }
        async fn fields(
            State(s): State<Shared>,
            Path((id, _)): Path<(String, String)>,
            Body(body): Body<Json>,
        ) -> axum::http::StatusCode {
            let mut r = s.lock().unwrap();
            let job = r.jobs.iter_mut().find(|j| j["id"] == id).unwrap();
            job["steps"][0]["metadata"] = body;
            axum::http::StatusCode::NO_CONTENT
        }
        async fn done(
            State(s): State<Shared>,
            Path((id, _)): Path<(String, String)>,
            Body(body): Body<Json>,
        ) -> axum::http::StatusCode {
            assert_eq!(body["status"], "completed");
            let mut r = s.lock().unwrap();
            let job = r.jobs.iter_mut().find(|j| j["id"] == id).unwrap();
            assert_eq!(job["steps"][0]["metadata"]["disposition"], "stale");
            job["status"] = json!("closed");
            job["steps"][0]["status"] = json!("completed");
            axum::http::StatusCode::NO_CONTENT
        }
        let state = Arc::new(Mutex::new(Record {
            history: vec![held("b"), held("a")],
            depth: 8,
            ..Record::default()
        }));
        let app = Router::new()
            .route("/api/cadence/rules", get(rules))
            .route("/api/cadence/rules/board/firings", get(history))
            .route("/api/stations/loading-dock/queue", get(dock))
            .route("/api/jobs", get(jobs).post(file))
            .route("/api/jobs/{id}/steps/{step}/metadata", patch(fields))
            .route("/api/jobs/{id}/steps/{step}", put(done))
            .with_state(state.clone());
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", socket.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
        let handler = BoardLockAlarm::new(
            base,
            Arc::new(boss_core::platform_owner::Fixed("owner".into())),
        );
        let ctx = InvocationContext {
            rule_name: "board-lock-starvation-is-alarmed".into(),
            triggering_event_id: "tick".into(),
            triggering_topic: "clock.tick".into(),
            event_timestamp: None,
            event_payload: json!({"_at":"2026-11-13T17:00:00Z"}),
        };
        let args = vec![("n".into(), Value::Int(3))];
        handler.invoke(&args, &ctx).await.unwrap();
        assert_eq!(state.lock().unwrap().posts, 0, "N-1 is quiet");
        state.lock().unwrap().history = vec![held("c"), held("b"), held("a")];
        state.lock().unwrap().depth = 0;
        handler.invoke(&args, &ctx).await.unwrap();
        assert_eq!(
            state.lock().unwrap().posts,
            0,
            "historical refusals do not alarm an empty dock"
        );
        state.lock().unwrap().depth = 8;
        state.lock().unwrap().trains = vec![
            json!({"id":"train","status":"open","steps":[{"spec_slug":"merged","status":"pending"}]}),
        ];
        handler.invoke(&args, &ctx).await.unwrap();
        assert_eq!(
            state.lock().unwrap().posts,
            0,
            "a current train explains why boarding is held"
        );
        state.lock().unwrap().trains.clear();
        handler.invoke(&args, &ctx).await.unwrap();
        handler.invoke(&args, &ctx).await.unwrap();
        assert_eq!(state.lock().unwrap().posts, 1, "one standing alarm");
        assert!(state.lock().unwrap().jobs[0]["metadata"]["board_lock_evidence"][0]["detail"]["board_decision"]["reason"].as_str().unwrap().contains("refresh pid 42"));
        state.lock().unwrap().unread = true;
        assert!(handler.invoke(&args, &ctx).await.is_err());
        assert_eq!(
            state.lock().unwrap().jobs[0]["status"],
            "open",
            "unread is not recovery"
        );
        state.lock().unwrap().unread = false;
        state.lock().unwrap().history[0]["detail"]["board_decision"] = Json::Null;
        handler.invoke(&args, &ctx).await.unwrap();
        assert_eq!(
            state.lock().unwrap().jobs[0]["status"],
            "open",
            "a completed firing with no readable decision is not recovery"
        );
        state.lock().unwrap().history[0]["detail"]["board_decision"] =
            json!({"decision":"boarded","cars":2});
        handler.invoke(&args, &ctx).await.unwrap();
        assert_eq!(state.lock().unwrap().jobs[0]["status"], "closed");
        state.lock().unwrap().history = vec![held("f"), held("e"), held("d")];
        handler.invoke(&args, &ctx).await.unwrap();
        assert_eq!(
            state.lock().unwrap().posts,
            2,
            "a recurrence is a new alarm"
        );
        server.abort();
    }
}
