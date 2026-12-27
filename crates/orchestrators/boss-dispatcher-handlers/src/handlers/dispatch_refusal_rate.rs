//! Design 4338f39d D1, dispatch refusal invariant. Judge one resource and
//! reason per station using the projected reservation attempts from both
//! claim doors. A cadence row supplies the observation and recovery bounds.

use super::alarm_item::{self, Occurrence, Recovery};
use super::common::{
    api_client, get_json, hold_window, jobs_where_slim, lane_label, owner_for_filing,
};
use async_trait::async_trait;
use boss_core::actor::ActorId;
use boss_core::platform_owner::PlatformOwner;
use boss_dispatcher::rules::{
    expr::Value,
    handler::{Handler, HandlerError, InvocationContext, arg},
};
use boss_jobs::channels::InputChannel;
use boss_jobs::opened_by::OPENED_BY_KEY;
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value as Json, json};
use std::sync::Arc;

const HANDLER: &str = "jobs.dispatch_refusal_rate";
const STATION_KEY: &str = "dispatch_refusal_rate_station";

struct Rule<'a> {
    station: &'a str,
    pool: &'a str,
    reason: &'a str,
    window_hours: i64,
    limit: u64,
    recovery_window: TimeDelta,
    max_read_age_minutes: i64,
}

impl<'a> Rule<'a> {
    fn from_args(args: &'a [(String, Value)]) -> Result<Self, HandlerError> {
        let label = |name| match arg(args, name) {
            Some(Value::String(value))
                if !value.is_empty()
                    && value.len() <= 128
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_:".contains(&b)) =>
            {
                Ok(value.as_str())
            }
            _ => Err(HandlerError::Permanent(format!(
                "{HANDLER} requires a bounded {name} label"
            ))),
        };
        let positive = |name, max| match arg(args, name) {
            Some(Value::Int(value)) if (1..=max).contains(value) => Ok(*value),
            _ => Err(HandlerError::Permanent(format!(
                "{HANDLER} requires {name} in 1..={max}"
            ))),
        };
        Ok(Self {
            station: label("station")?,
            pool: label("pool")?,
            reason: label("reason")?,
            window_hours: positive("window_hours", boss_jobs::regions::MAX_WINDOW_HOURS)?,
            limit: positive("limit", i64::MAX)? as u64,
            recovery_window: hold_window(args).map_err(HandlerError::Permanent)?,
            max_read_age_minutes: positive("max_read_age_minutes", 60)?,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Reading {
    count: u64,
    through: i64,
    at: DateTime<Utc>,
}

fn reading(response: &Json, rule: &Rule<'_>, tick: DateTime<Utc>) -> Result<Reading, HandlerError> {
    let unread = |why: &str| HandlerError::Downstream(format!("{HANDLER}: claims {why}"));
    let projection = &response["projection"];
    let through = response["as_of"]
        .as_i64()
        .filter(|n| *n >= 0)
        .ok_or_else(|| unread("cut unread"))?;
    let at = response["as_of_at"]
        .as_str()
        .and_then(|s| s.parse::<DateTime<Utc>>().ok())
        .ok_or_else(|| unread("cut time unread"))?;
    let observed = projection["source_observed_at"]
        .as_str()
        .and_then(|s| s.parse::<DateTime<Utc>>().ok())
        .ok_or_else(|| unread("source observation unread"))?;
    if response["window_hours"].as_i64() != Some(rule.window_hours)
        || response.get("within") != Some(&Json::Null)
        || projection["through"].as_i64() != Some(through)
        || projection["observed_audit_head"].as_i64() != Some(through)
        || projection["sequence_distance"].as_i64() != Some(0)
        || projection.get("source_unavailable_at") != Some(&Json::Null)
        || tick.signed_duration_since(observed) > TimeDelta::minutes(rule.max_read_age_minutes)
        || tick.signed_duration_since(at) > TimeDelta::minutes(rule.max_read_age_minutes)
    {
        return Err(unread("source, scope or window is incomplete or stale"));
    }
    let mut pools = response["pools"]
        .as_array()
        .ok_or_else(|| unread("pool list unread"))?
        .iter()
        .filter(|p| p["pool_key"] == rule.pool);
    let pool = pools
        .next()
        .ok_or_else(|| unread("configured pool absent"))?;
    if pools.next().is_some() || pool["pool"]["name"] != rule.pool {
        return Err(unread("configured pool declaration unread or ambiguous"));
    }
    let reasons = pool["refusals_by_reason"]
        .as_object()
        .ok_or_else(|| unread("breakdown by refusal reason unread"))?;
    let total = reasons
        .values()
        .try_fold(0u64, |sum, count| sum.checked_add(count.as_u64()?))
        .ok_or_else(|| unread("refusal count invalid"))?;
    if pool["failed_reservations"].as_u64() != Some(total) {
        return Err(unread(
            "refusal reason counts differ from reservation total",
        ));
    }
    Ok(Reading {
        count: reasons.get(rule.reason).and_then(Json::as_u64).unwrap_or(0),
        through,
        at,
    })
}

pub struct DispatchRefusalRate {
    client: boss_core::machine_token::Client,
    base: String,
    owner: Arc<dyn PlatformOwner>,
}

impl DispatchRefusalRate {
    pub fn new(base: impl Into<String>, owner: Arc<dyn PlatformOwner>) -> Arc<Self> {
        Arc::new(Self {
            client: api_client(),
            base: base.into(),
            owner,
        })
    }
}

#[async_trait]
impl Handler for DispatchRefusalRate {
    fn name(&self) -> &'static str {
        HANDLER
    }

    async fn invoke(
        &self,
        args: &[(String, Value)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let config = Rule::from_args(args)?;
        let rule = &ctx.rule_name;
        let tick = ctx.firing_instant()?;
        let base = self.base.trim_end_matches('/');
        // Limit only the unrelated open-claim rows. Pool totals cover the
        // complete projection window regardless of that row limit.
        let response = get_json(
            &self.client,
            &format!("{base}/api/claims?window={}h&limit=1", config.window_hours),
            rule,
        )
        .await?;
        let Reading { count, through, at } = reading(&response, &config, tick)?;
        let open = jobs_where_slim(
            &self.client,
            base,
            &format!("kind=backlog-item&status=open&metadata_has={STATION_KEY}"),
            rule,
        )
        .await?;
        // The station key is mutable. Only the signed, immutable filer
        // permits this rule to adopt and later withdraw the packet.
        let filer = ActorId::automation(format!("rule:{rule}")).to_string();
        let alarm = open.iter().find(|item| {
            alarm_item::is_open(item)
                && item["metadata"][OPENED_BY_KEY] == filer
                && item["metadata"][STATION_KEY] == config.station
        });
        let evidence = format!(
            "At {at}, claims projection sequence {through} records {count} {} refusals on {} in {} hours. The limit is {} for {}.",
            config.reason, config.pool, config.window_hours, config.limit, config.station,
        );
        if count > config.limit {
            let owner = owner_for_filing(self.owner.as_ref(), rule).await;
            alarm_item::raise(
                &self.client,
                base,
                alarm,
                json!({"kind":"backlog-item", "title":format!("Dispatch refusal rate exceeded at {}: {} on {}", config.station, config.reason, config.pool),
                    "subject":{"subject_kind":"custom", "id":format!("{}:dispatch-refusal-rate", config.station)},
                    "owner_id":owner, "priority":"critical", "status":"open", "tags":[],
                    "metadata":{ "input_channel":lane_label(InputChannel::Telemetry), "area":"dispatcher", (STATION_KEY):config.station,
                        "description":evidence, "reporter":HANDLER,
                        "dispatch_refusal_rate":{"pool":config.pool, "reason":config.reason, "count":count,
                            "window_hours":config.window_hours, "limit":config.limit, "through":through, "measured_at":at} }}),
                &Occurrence::new(tick.to_rfc3339(), &evidence),
                Default::default(),
                rule,
            ).await?;
        } else if let Some(alarm) = alarm {
            Recovery {
                client: &self.client,
                base,
                handler: HANDLER,
                key: STATION_KEY,
                rule,
            }
            .note(alarm, &evidence, tick, config.recovery_window)
            .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEASURED: &str = "2026-11-30T14:26:00Z";
    const RULE_NAME: &str = "a-high-dispatch-refusal-rate-is-alarmed";

    fn config() -> Rule<'static> {
        Rule {
            station: "algedonic",
            pool: "host:w-1",
            reason: "capacity-exhausted",
            window_hours: 9,
            limit: 45,
            recovery_window: TimeDelta::days(1),
            max_read_age_minutes: 10,
        }
    }

    fn claims(exhausted: u64, other: u64) -> Json {
        json!({"as_of": 400, "as_of_at": MEASURED, "within": null, "window_hours": 9,
        // The unrelated page contains at most one open claim, as in production.
        "truncated": true,
        "projection":{"through":400, "observed_audit_head":400, "sequence_distance":0,
            "source_observed_at":MEASURED, "source_unavailable_at":null},
        "pools":[
            {"pool_key":"host:w-1", "pool":{"name":"host:w-1"}, "failed_reservations":exhausted + other,
                "refusals_by_reason":{"capacity-exhausted":exhausted, "capacity-unknown":other}},
            {"pool_key":"robots:opus", "pool":{"name":"robots:opus"}, "failed_reservations":200,
                "refusals_by_reason":{"capacity-exhausted":200}}
        ]})
    }

    #[test]
    fn november_burst_is_over_limit_and_other_pool_or_reasons_do_not_count() {
        let tick = MEASURED.parse().unwrap();
        let rule = config();
        let overloaded = reading(&claims(75, 10), &rule, tick).unwrap();
        assert_eq!(
            overloaded,
            Reading {
                count: 75,
                through: 400,
                at: tick
            }
        );
        assert!(overloaded.count > rule.limit);
        assert_eq!(
            reading(&claims(45, 75), &rule, tick).unwrap().count,
            rule.limit
        );

        let mut healthy = claims(0, 75);
        healthy["pools"][0]["refusals_by_reason"] = json!({"capacity-unknown":75});
        assert_eq!(reading(&healthy, &rule, tick).unwrap().count, 0);
    }

    #[test]
    fn partial_old_or_stale_claims_are_unread_instead_of_clear() {
        let tick = MEASURED.parse().unwrap();
        let rule = config();
        let origin = claims(75, 10);
        for (path, value) in [
            ("/window_hours", json!(24)),
            ("/within", json!("build")),
            ("/pools/0/refusals_by_reason", Json::Null),
            ("/pools/0/failed_reservations", json!(0)),
            ("/pools/0/pool", Json::Null),
            ("/projection/observed_audit_head", json!(401)),
            (
                "/projection/source_observed_at",
                json!("2026-11-30T13:00:00Z"),
            ),
            ("/projection/source_unavailable_at", json!(MEASURED)),
        ] {
            let mut incomplete = origin.clone();
            *incomplete.pointer_mut(path).unwrap() = value;
            assert!(reading(&incomplete, &rule, tick).is_err(), "{path}");
        }
        assert!(reading(&origin, &rule, tick + TimeDelta::minutes(11)).is_err());
    }

    #[tokio::test]
    async fn a_refusal_burst_files_once_and_withdraws_only_its_own_alarm() {
        use axum::{
            Json as Body, Router,
            extract::State,
            http::StatusCode,
            routing::{get, patch, put},
        };
        use std::sync::Mutex;

        struct Record {
            claims: Json,
            alarm: Option<Json>,
            filed: usize,
        }
        type Shared = Arc<Mutex<Record>>;
        async fn claims_read(State(state): State<Shared>) -> Body<Json> {
            Body(state.lock().unwrap().claims.clone())
        }
        async fn jobs(State(state): State<Shared>) -> Body<Json> {
            let r = state.lock().unwrap();
            let mut open: Vec<_> = r
                .alarm
                .iter()
                .filter(|job| job["status"] == "open")
                .cloned()
                .collect();
            open.insert(0, json!({"id":"foreign-1","status":"open",
                "metadata":{(STATION_KEY):"algedonic", (boss_jobs::opened_by::OPENED_BY_KEY):"emp-editor"}}));
            Body(json!({"total":open.len(),"data":open}))
        }
        async fn file(State(state): State<Shared>, Body(mut alarm): Body<Json>) -> Body<Json> {
            let mut r = state.lock().unwrap();
            r.filed += 1;
            alarm["id"] = json!("alarm-1");
            alarm["metadata"][boss_jobs::opened_by::OPENED_BY_KEY] = json!(
                boss_core::actor::ActorId::automation(format!("rule:{RULE_NAME}")).to_string()
            );
            alarm["steps"] = json!([{"id":"triage-1","spec_slug":"triage","status":"ready"}]);
            r.alarm = Some(alarm.clone());
            Body(alarm)
        }
        async fn alarm(State(state): State<Shared>) -> Body<Json> {
            Body(state.lock().unwrap().alarm.clone().unwrap())
        }
        async fn merge(State(state): State<Shared>, Body(merge): Body<Json>) -> StatusCode {
            let mut r = state.lock().unwrap();
            let metadata = r.alarm.as_mut().unwrap()["metadata"]
                .as_object_mut()
                .unwrap();
            for (name, value) in merge.as_object().unwrap() {
                if value.is_null() {
                    metadata.remove(name);
                } else {
                    metadata.insert(name.clone(), value.clone());
                }
            }
            StatusCode::NO_CONTENT
        }
        async fn priority() -> StatusCode {
            StatusCode::NO_CONTENT
        }
        async fn fields(State(state): State<Shared>, Body(fields): Body<Json>) -> StatusCode {
            state.lock().unwrap().alarm.as_mut().unwrap()["steps"][0]["metadata"] = fields;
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
            claims: claims(45, 12),
            alarm: None,
            filed: 0,
        }));
        let app = Router::new()
            .route("/api/claims", get(claims_read))
            .route("/api/jobs", get(jobs).post(file))
            .route("/api/jobs/alarm-1", get(alarm))
            .route("/api/jobs/alarm-1/metadata", patch(merge))
            .route("/api/jobs/alarm-1/priority", put(priority))
            .route("/api/jobs/alarm-1/steps/triage-1/metadata", patch(fields))
            .route("/api/jobs/alarm-1/steps/triage-1", put(done))
            .with_state(state.clone());
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let handler = DispatchRefusalRate::new(
            format!("http://{}", socket.local_addr().unwrap()),
            Arc::new(boss_core::platform_owner::Fixed("owner".into())),
        );
        let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
        let mut ctx = InvocationContext {
            rule_name: RULE_NAME.into(),
            triggering_event_id: "tick".into(),
            triggering_topic: "clock.tick".into(),
            event_payload: json!({"_at":MEASURED}),
            event_timestamp: None,
        };
        let rule = config();
        let args = [
            ("station".into(), Value::String(rule.station.into())),
            ("pool".into(), Value::String(rule.pool.into())),
            ("reason".into(), Value::String(rule.reason.into())),
            ("window_hours".into(), Value::Int(rule.window_hours)),
            ("limit".into(), Value::Int(45)),
            ("hold_days".into(), Value::Int(1)),
            (
                "max_read_age_minutes".into(),
                Value::Int(rule.max_read_age_minutes),
            ),
        ];
        handler.invoke(&args, &ctx).await.unwrap();
        assert_eq!(state.lock().unwrap().filed, 0);
        state.lock().unwrap().claims = claims(75, 1);
        handler.invoke(&args, &ctx).await.unwrap();
        handler.invoke(&args, &ctx).await.unwrap();
        {
            let r = state.lock().unwrap();
            let alarm = r.alarm.as_ref().unwrap();
            assert_eq!(r.filed, 1);
            assert_eq!(alarm["owner_id"], "owner");
            assert_eq!(alarm["metadata"][STATION_KEY], "algedonic");
            let finding = &alarm["metadata"]["dispatch_refusal_rate"];
            assert_eq!(finding["pool"], "host:w-1");
            assert_eq!(finding["reason"], "capacity-exhausted");
            assert_eq!(finding["count"], 75);
        }
        state.lock().unwrap().claims = claims(0, 75);
        handler.invoke(&args, &ctx).await.unwrap();
        assert!(
            state.lock().unwrap().alarm.as_ref().unwrap()["metadata"]["recovered_at"].is_string()
        );

        let later = "2026-12-01T14:27:00Z";
        ctx.event_payload["_at"] = json!(later);
        assert!(
            handler.invoke(&args, &ctx).await.is_err(),
            "stale input cannot withdraw the alarm"
        );
        {
            let mut r = state.lock().unwrap();
            assert_eq!(r.alarm.as_ref().unwrap()["status"], "open");
            r.claims["as_of_at"] = json!(later);
            r.claims["projection"]["source_observed_at"] = json!(later);
        }
        handler.invoke(&args, &ctx).await.unwrap();
        assert_eq!(
            state.lock().unwrap().alarm.as_ref().unwrap()["status"],
            "closed"
        );
        server.abort();
    }
}
