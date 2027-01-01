//! Design 4338f39d D1, queue growth with slowing landings. Both sources
//! share the flow read's time cut. Review arrivals count steps, while
//! throughput counts distinct cars on trains with an observed merge.

use super::alarm_item::{self, Occurrence, Recovery};
use super::common::{
    api_client, get_json, hold_window, jobs_where_slim, lane_label, owner_for_filing,
};
use async_trait::async_trait;
use boss_core::{actor::ActorId, platform_owner::PlatformOwner};
use boss_dispatcher::rules::{
    expr::Value,
    handler::{Handler, HandlerError, InvocationContext, arg},
};
use boss_jobs::{channels::InputChannel, opened_by::OPENED_BY_KEY};
use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use serde_json::{Value as Json, json};
use std::{collections::BTreeSet, sync::Arc};
use uuid::Uuid;

const HANDLER: &str = "jobs.station_queue_growth";
const STATION_KEY: &str = "station_queue_growth_station";
const BASIS: &str = "step-window-v1";
const FRESHNESS: TimeDelta = TimeDelta::minutes(10);

fn unread(why: &str) -> HandlerError {
    HandlerError::Downstream(format!("{HANDLER}: {why}"))
}

fn stamp(value: &Json, what: &str) -> Result<DateTime<Utc>, HandlerError> {
    value
        .as_str()
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| unread(what))
}

fn whole_page(body: &Json) -> Result<&[Json], HandlerError> {
    body["data"]
        .as_array()
        .filter(|rows| body["total"].as_u64() == Some(rows.len() as u64))
        .map(Vec::as_slice)
        .ok_or_else(|| unread("response is incomplete"))
}

#[derive(Debug, PartialEq, Eq)]
struct FlowWindow {
    since: DateTime<Utc>,
    as_of: DateTime<Utc>,
    arrived: u64,
    departed: u64,
}

impl FlowWindow {
    fn previous_since(&self) -> DateTime<Utc> {
        self.since - (self.as_of - self.since)
    }
}

fn flow_window(
    body: &Json,
    station: &str,
    hours: i64,
    tick: DateTime<Utc>,
) -> Result<FlowWindow, HandlerError> {
    let since = stamp(&body["since"], "flow window start is unread")?;
    let as_of = stamp(&body["as_of"], "flow window end is unread")?;
    if body["basis"] != BASIS
        || body["scope"] != "All"
        || body["window_hours"].as_i64() != Some(hours)
        || (as_of - tick).abs() > FRESHNESS
        || as_of - since != TimeDelta::hours(hours)
    {
        return Err(unread("whole current station-flow window is unread"));
    }
    let mut matches = whole_page(body)?
        .iter()
        .filter(|row| row["station"] == station);
    let (Some(row), None) = (matches.next(), matches.next()) else {
        return Err(unread(
            "expected exactly one configured station in the flow response",
        ));
    };
    // A crossing mark describes a movement, not net queue depth. A
    // missing stay can also change depth, so a partial window judges nothing.
    let arrived = row["arrived"].as_u64();
    let departed = row["departed"].as_u64();
    if let (Some(arrived), Some(departed)) = (arrived, departed)
        && row["basis"] == BASIS
        && row.get("counted_from") == Some(&Json::Null)
        && row.get("caller_binding") == Some(&Json::Null)
        && row["unrecorded"].as_u64() == Some(0)
        && row["net"].as_i64().map(i128::from) == Some(i128::from(arrived) - i128::from(departed))
    {
        return Ok(FlowWindow {
            since,
            as_of,
            arrived,
            departed,
        });
    }
    Err(unread("station flow does not show complete queue stays"))
}

fn train_page(body: &Json) -> Result<&[Json], HandlerError> {
    if body["offset"].as_u64() != Some(0) || body["pick"] != json!(["boarded_jobs"]) {
        return Err(unread(
            "train listing did not serve the requested first page and fields",
        ));
    }
    whole_page(body)
}

fn merged_cars(body: &Json, window: &FlowWindow) -> Result<(usize, usize), HandlerError> {
    let mut train_ids = BTreeSet::new();
    let mut previous = BTreeSet::new();
    let mut current = BTreeSet::new();
    for train in train_page(body)? {
        let id = train["id"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            .filter(|id| train_ids.insert(*id));
        if train["kind"] != "pr-train" || id.is_none() {
            return Err(unread(
                "wrong kind, missing identity or duplicate train in listing",
            ));
        }
        let mut merged = train["steps"]
            .as_array()
            .ok_or_else(|| unread("train steps are unread"))?
            .iter()
            .filter(|step| step["spec_slug"] == "merged");
        let (Some(step), None) = (merged.next(), merged.next()) else {
            return Err(unread("expected exactly one train merge step"));
        };
        let at = match step["status"].as_str() {
            Some("completed") => {
                stamp(&step["completed_at"], "completed train merge is unstamped")?
            }
            Some("pending" | "ready" | "active" | "skipped")
                if step.get("completed_at") == Some(&Json::Null) =>
            {
                continue;
            }
            _ => return Err(unread("train merge status is unread or inconsistent")),
        };
        // The job filter covers ANY completed step. It also admits a
        // later completion while this read is in progress. Neither
        // changes which merges belong to the flow response's time cut.
        if at < window.previous_since() || at > window.as_of {
            continue;
        }
        let consist = train["picked"]["boarded_jobs"]
            .as_array()
            .filter(|cars| !cars.is_empty())
            .ok_or_else(|| unread("merged train's consist is unread"))?;
        let cars = if at < window.since {
            &mut previous
        } else {
            &mut current
        };
        for car in consist {
            let id = car
                .as_str()
                .and_then(|id| Uuid::parse_str(id).ok())
                .ok_or_else(|| unread("merged train's car identity is unread"))?;
            cars.insert(id);
        }
    }
    Ok((previous.len(), current.len()))
}

fn should_alarm(window: &FlowWindow, (previous, current): (usize, usize), min_growth: u64) -> bool {
    window.arrived.saturating_sub(window.departed) >= min_growth && current < previous
}

pub struct StationQueueGrowth {
    client: boss_core::machine_token::Client,
    base: String,
    owner: Arc<dyn PlatformOwner>,
}

impl StationQueueGrowth {
    pub fn new(base: impl Into<String>, owner: Arc<dyn PlatformOwner>) -> Arc<Self> {
        Arc::new(Self {
            client: api_client(),
            base: base.into(),
            owner,
        })
    }

    async fn train_read(
        &self,
        rule: &str,
        since: DateTime<Utc>,
        limit: u16,
    ) -> Result<Json, HandlerError> {
        let lower = since.to_rfc3339_opts(SecondsFormat::Nanos, true);
        let base = self.base.trim_end_matches('/');
        get_json(&self.client, &format!(
            "{base}/api/jobs?kind=pr-train&step_completed_since={lower}&pick=boarded_jobs&limit={limit}"
        ), rule)
        .await
    }
}

#[async_trait]
impl Handler for StationQueueGrowth {
    fn name(&self) -> &'static str {
        HANDLER
    }

    async fn invoke(
        &self,
        args: &[(String, Value)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let station = match arg(args, "station") {
            Some(Value::String(name))
                if !name.is_empty()
                    && name.len() <= 96
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') =>
            {
                name
            }
            _ => {
                return Err(HandlerError::Permanent(format!(
                    "{HANDLER} requires a station slug"
                )));
            }
        };
        let positive = |name, max| match arg(args, name) {
            Some(Value::Int(value)) if (1..=max).contains(value) => Ok(*value),
            _ => Err(HandlerError::Permanent(format!(
                "{HANDLER} requires {name} in 1..={max}"
            ))),
        };
        let hours = positive("window_hours", 24)?;
        let min_growth = positive("min_queue_growth", i64::MAX)? as u64;
        let hold = hold_window(args).map_err(HandlerError::Permanent)?;
        let rule = &ctx.rule_name;
        let tick = ctx.firing_instant()?;
        let base = self.base.trim_end_matches('/');
        let flow = get_json(
            &self.client,
            &format!("{base}/api/stations/flow?window_hours={hours}"),
            rule,
        )
        .await?;
        let window = flow_window(&flow, station, hours, tick)?;
        // A future frontier must have no rows. A server ignoring it
        // cannot turn an apparently complete train list into evidence.
        let control = self
            .train_read(rule, window.as_of + TimeDelta::hours(1), 1)
            .await?;
        if !train_page(&control)?.is_empty() {
            return Err(unread("future-only train filter returned rows"));
        }
        let trains = self.train_read(rule, window.previous_since(), 500).await?;
        let (previous, current) = merged_cars(&trains, &window)?;
        let evidence = format!(
            "From {} to {}, {station} recorded {} arrivals and {} departures (net {:+}; growth bound {min_growth}). Trains merged {current} distinct cars in this window after {previous} in the preceding {hours} hours (starting {}).",
            window.since,
            window.as_of,
            window.arrived,
            window.departed,
            i128::from(window.arrived) - i128::from(window.departed),
            window.previous_since(),
        );
        let alarms = jobs_where_slim(
            &self.client,
            base,
            &format!("kind=backlog-item&status=open&metadata_has={STATION_KEY}"),
            rule,
        )
        .await?;
        let filer = ActorId::automation(format!("rule:{rule}")).to_string();
        let alarm = alarms.iter().find(|item| {
            alarm_item::is_open(item)
                && item["metadata"][OPENED_BY_KEY] == filer
                && item["metadata"][STATION_KEY] == station.as_str()
        });
        if should_alarm(&window, (previous, current), min_growth) {
            let owner = owner_for_filing(self.owner.as_ref(), rule).await;
            alarm_item::raise(
                &self.client, base, alarm,
                json!({
                    "kind": "backlog-item",
                    "title": format!("Queue growing at {station} while fewer cars merge"),
                    "subject": {"subject_kind":"custom","id":format!("{station}:queue-growth")},
                    "owner_id": owner, "priority":"critical", "status":"open", "tags":[],
                    "metadata": {
                        "input_channel":lane_label(InputChannel::Telemetry), "area":"dispatcher",
                        (STATION_KEY):station, "description":evidence, "reporter":HANDLER,
                        "station_queue_growth":{
                            "previous_since":window.previous_since(), "since":window.since,
                            "as_of":window.as_of, "arrived":window.arrived, "departed":window.departed,
                            "min_queue_growth":min_growth, "previous_merged_cars":previous,
                            "current_merged_cars":current
                        }
                    }
                }),
                &Occurrence::new(tick.to_rfc3339(), &evidence), Default::default(), rule,
            ).await?;
        } else if let Some(alarm) = alarm {
            Recovery {
                client: &self.client,
                base,
                handler: HANDLER,
                key: STATION_KEY,
                rule,
            }
            .note(alarm, &evidence, tick, hold)
            .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SINCE: &str = "2026-11-30T05:26:00Z";
    const AS_OF: &str = "2026-11-30T14:26:00Z";
    const CAR_A: &str = "022a44f6-52be-4e67-acda-e4b4a2a0e4c1";
    const CAR_B: &str = "b67814fe-ada1-4cf0-a421-7ac4e3b7ba83";
    const CAR_C: &str = "1e8fa7af-f972-42a8-9696-4f58fd2e5fc1";

    fn flow() -> Json {
        json!({
            "basis":"step-window-v1","window_hours":9,"scope":"All",
            "since":SINCE,"as_of":AS_OF,"total":1,"data":[
                {"station":"review","basis":"step-window-v1","arrived":25,"departed":17,
                 "net":8,"counted_from":null,"unrecorded":0,"caller_binding":null}
            ]
        })
    }

    fn train(id: u64, stamp: Json, cars: Json) -> Json {
        json!({"id":uuid::Uuid::from_u128(id.into()), "kind":"pr-train",
        "picked":{"boarded_jobs":cars}, "steps":[
            {"spec_slug":"merged","status":if stamp.is_null() {"ready"} else {"completed"},
             "completed_at":stamp}
        ]})
    }

    fn trains() -> Json {
        json!({"total":4,"offset":0,"pick":["boarded_jobs"],"data":[
            train(1,json!("2026-11-30T01:26:00Z"),json!([CAR_A,CAR_B])),
            train(2,json!(SINCE),json!([CAR_C,CAR_C])),
            train(3,Json::Null,json!([CAR_A])),
            train(4,json!("2026-11-30T14:26:01Z"),json!([CAR_B]))
        ]})
    }

    fn tick() -> DateTime<Utc> {
        AS_OF.parse().unwrap()
    }

    #[test]
    fn a_growing_queue_and_fewer_merges_alarm_on_the_same_time_cut() {
        let window = flow_window(&flow(), "review", 9, tick()).unwrap();
        let counts = merged_cars(&trains(), &window).unwrap();
        assert_eq!(counts, (2, 1));
        assert!(should_alarm(&window, counts, 8));
        assert!(!should_alarm(&window, counts, 9));
        assert!(!should_alarm(&window, (2, 2), 8));
    }

    #[test]
    fn incomplete_or_proxy_reads_are_not_recovery() {
        let window = flow_window(&flow(), "review", 9, tick()).unwrap();
        for (path, value) in [
            ("/scope", json!("None")),
            ("/total", json!(2)),
            ("/data/0/unrecorded", json!(1)),
            ("/data/0/counted_from", json!("boarding marks")),
            ("/data/0/net", json!(0)),
        ] {
            let mut body = flow();
            *body.pointer_mut(path).unwrap() = value;
            assert!(flow_window(&body, "review", 9, tick()).is_err(), "{path}");
        }
        for (path, value) in [
            ("/total", json!(5)),
            ("/data/1/steps/0/completed_at", Json::Null),
            ("/data/1/picked/boarded_jobs", json!(["not-a-car-id"])),
        ] {
            let mut body = trains();
            *body.pointer_mut(path).unwrap() = value;
            assert!(merged_cars(&body, &window).is_err(), "{path}");
        }
    }

    #[tokio::test]
    async fn one_alarm_recovers_only_on_complete_quiet_reads() {
        use axum::{
            Json as Body, Router,
            extract::{Query, State},
            http::StatusCode,
            routing::{get, patch, put},
        };
        use std::{collections::BTreeMap, sync::Mutex};

        const RULE: &str = "a-growing-queue-with-slowing-merges-is-alarmed";
        struct Record {
            flow: Json,
            trains: Json,
            alarm: Option<Json>,
            filed: u64,
        }
        type Shared = Arc<Mutex<Record>>;
        async fn flow_read(State(state): State<Shared>) -> Body<Json> {
            Body(state.lock().unwrap().flow.clone())
        }
        async fn listed(
            State(state): State<Shared>,
            Query(query): Query<BTreeMap<String, String>>,
        ) -> Body<Json> {
            let r = state.lock().unwrap();
            if query["kind"] == "pr-train" {
                assert!(query.contains_key("step_completed_since"));
                return Body(if query["limit"] == "1" {
                    json!({"data":[],"offset":0,"total":0,"pick":["boarded_jobs"]})
                } else {
                    r.trains.clone()
                });
            }
            let mut items = vec![json!({"id":"foreign","status":"open","metadata":{
                (STATION_KEY):"review",(OPENED_BY_KEY):"emp-observer"
            }})];
            items.extend(r.alarm.iter().cloned());
            Body(json!({"total":items.len(),"data":items}))
        }
        async fn file(State(state): State<Shared>, Body(mut alarm): Body<Json>) -> Body<Json> {
            let mut r = state.lock().unwrap();
            r.filed += 1;
            alarm["id"] = json!("alarm");
            alarm["metadata"][OPENED_BY_KEY] =
                json!(ActorId::automation(format!("rule:{RULE}")).to_string());
            alarm["steps"] = json!([{"id":"triage","spec_slug":"triage","status":"ready"}]);
            r.alarm = Some(alarm.clone());
            Body(alarm)
        }
        async fn alarm(State(state): State<Shared>) -> Body<Json> {
            Body(state.lock().unwrap().alarm.clone().unwrap())
        }
        async fn merge(State(state): State<Shared>, Body(note): Body<Json>) -> StatusCode {
            let mut r = state.lock().unwrap();
            r.alarm = r
                .alarm
                .as_ref()
                .map(|item| super::super::common::with_note(item, &note));
            StatusCode::NO_CONTENT
        }
        async fn fields(State(state): State<Shared>, Body(note): Body<Json>) -> StatusCode {
            state.lock().unwrap().alarm.as_mut().unwrap()["steps"][0]["metadata"] = note;
            StatusCode::NO_CONTENT
        }
        async fn done(State(state): State<Shared>, Body(step): Body<Json>) -> StatusCode {
            let mut r = state.lock().unwrap();
            let alarm = r.alarm.as_mut().unwrap();
            assert_eq!(alarm["steps"][0]["metadata"]["disposition"], "stale");
            assert_eq!(step["status"], "completed");
            alarm["status"] = json!("closed");
            StatusCode::NO_CONTENT
        }
        let state = Arc::new(Mutex::new(Record {
            flow: flow(),
            trains: trains(),
            alarm: None,
            filed: 0,
        }));
        let app = Router::new()
            .route("/api/stations/flow", get(flow_read))
            .route("/api/jobs", get(listed).post(file))
            .route("/api/jobs/alarm", get(alarm))
            .route("/api/jobs/alarm/metadata", patch(merge))
            .route(
                "/api/jobs/alarm/priority",
                put(|| async { StatusCode::NO_CONTENT }),
            )
            .route("/api/jobs/alarm/steps/triage/metadata", patch(fields))
            .route("/api/jobs/alarm/steps/triage", put(done))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let worker = StationQueueGrowth::new(
            format!("http://{}", listener.local_addr().unwrap()),
            Arc::new(boss_core::platform_owner::Fixed("owner".into())),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut ctx = InvocationContext {
            rule_name: RULE.into(),
            triggering_event_id: "tick".into(),
            triggering_topic: "clock.tick".into(),
            event_payload: json!({"_at":AS_OF}),
            event_timestamp: None,
        };
        let args = [
            ("station".into(), Value::String("review".into())),
            ("window_hours".into(), Value::Int(9)),
            ("min_queue_growth".into(), Value::Int(8)),
            ("hold_days".into(), Value::Int(1)),
        ];
        worker.invoke(&args, &ctx).await.unwrap();
        worker.invoke(&args, &ctx).await.unwrap();
        {
            let mut r = state.lock().unwrap();
            assert_eq!(r.filed, 1);
            assert_eq!(r.alarm.as_ref().unwrap()["owner_id"], "owner");
            r.trains["total"] = json!(200);
        }
        assert!(worker.invoke(&args, &ctx).await.is_err());
        {
            let mut r = state.lock().unwrap();
            assert!(r.alarm.as_ref().unwrap()["metadata"]["recovered_at"].is_null());
            r.trains["total"] = json!(4);
            r.flow["data"][0]["departed"] = json!(25);
            r.flow["data"][0]["net"] = json!(0);
        }
        worker.invoke(&args, &ctx).await.unwrap();
        assert!(
            state.lock().unwrap().alarm.as_ref().unwrap()["metadata"]["recovered_at"].is_string()
        );
        ctx.event_payload["_at"] = json!("2026-12-01T14:27:00Z");
        assert!(worker.invoke(&args, &ctx).await.is_err());
        {
            let mut r = state.lock().unwrap();
            r.flow["as_of"] = ctx.event_payload["_at"].clone();
            r.flow["since"] = json!("2026-12-01T05:27:00Z");
            r.trains = json!({"data":[],"offset":0,"total":0,"pick":["boarded_jobs"]});
        }
        worker.invoke(&args, &ctx).await.unwrap();
        assert_eq!(
            state.lock().unwrap().alarm.as_ref().unwrap()["status"],
            "closed"
        );
        server.abort();
    }
}
