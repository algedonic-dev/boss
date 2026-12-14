//! Report a gate feed at or above its served limit without a car leaving
//! for the configured window (09bf454d D7, backlog 22d20e93).

use std::{collections::BTreeSet, sync::Arc};

use async_trait::async_trait;
use boss_core::actor::ActorId;
use boss_dispatcher::rules::{
    expr::Value,
    handler::{Handler, HandlerError, InvocationContext, arg},
};
use boss_jobs::{
    full_gate_on_main::is_main_gate,
    gate_reservation::{SOURCE_LOCATORS, SUBMISSION, source_metadata},
    metadata_immutability::KEY as IMMUTABLE_METADATA,
    station_feed,
    stranded::is_train_gate,
};
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value as Json, json};

use super::{
    alarm_item::{self, Occurrence},
    common::{api_client, get_json, lane_label, owner_for_filing},
};

const HANDLER: &str = "jobs.station_feed_alarm";
const STATION: &str = "gates";
const SUBJECT_KEY: &str = "stalled_feed_station";
// Gate-run exits through its protocol. Cancelled packets are exceptional,
// unstamped, and need their own audit reads. Never let their fanout grow.
const CANCELLED_AUDIT_LIMIT: usize = 16;

pub struct StationFeedAlarm {
    client: boss_core::machine_token::Client,
    base: String,
    owner: Arc<dyn boss_core::platform_owner::PlatformOwner>,
}

impl StationFeedAlarm {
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

fn complete_rows<'a>(body: &'a Json, source: &str) -> Result<&'a [Json], HandlerError> {
    body["data"]
        .as_array()
        .filter(|rows| body["total"].as_u64() == Some(rows.len() as u64))
        .map(Vec::as_slice)
        .ok_or_else(|| HandlerError::Downstream(format!("{source} returned an incomplete read")))
}

fn instant(value: &Json) -> Option<DateTime<Utc>> {
    value.as_str()?.parse().ok()
}

struct Feed {
    count: usize,
    limit: i32,
    as_of: DateTime<Utc>,
    read_at: DateTime<Utc>,
}

fn full_feed(body: &Json, station: &str) -> Result<Option<Feed>, HandlerError> {
    let unread = || HandlerError::Downstream(format!("{station}: the whole feed is unread"));
    let mut rows = complete_rows(body, "station load")?
        .iter()
        .filter(|row| row["station"] == station);
    let row = rows
        .next()
        .filter(|row| row["workflow_kind"] == "gate-run")
        .filter(|_| rows.next().is_none())
        .ok_or_else(unread)?;
    let feed = &row["feed"];
    let count = feed["count"]
        .as_u64()
        .and_then(|count| usize::try_from(count).ok())
        .ok_or_else(unread)?;
    let limit = feed["limit"]
        .as_i64()
        .and_then(|limit| i32::try_from(limit).ok())
        .filter(|limit| *limit > 0)
        .ok_or_else(unread)?;
    let as_of = instant(&body["as_of"]).ok_or_else(unread)?;
    let read_at = instant(&feed["read_at"]).ok_or_else(unread)?;
    if !feed["unread"].as_array().is_some_and(Vec::is_empty) {
        return Err(unread());
    }
    Ok((!station_feed::may_start(count, limit)).then_some(Feed {
        count,
        limit,
        as_of,
        read_at,
    }))
}

/// The listing projects just the fields the gate source resolver reads.
/// Rebuild their original shape so resident gates need their immutable
/// binding and legacy gates retain their existing classification.
fn is_car_gate(row: &Json) -> Result<bool, String> {
    let mut metadata = row["picked"]
        .as_object()
        .ok_or("gate source projection is missing")?
        .clone();
    let binding = metadata.remove(&format!("{IMMUTABLE_METADATA}.{SUBMISSION}"));
    if metadata.contains_key(SUBMISSION) != binding.is_some() {
        return Err("gate submission or its immutable binding is missing".into());
    }
    if let Some(binding) = binding {
        metadata.insert(IMMUTABLE_METADATA.into(), json!({SUBMISSION: binding}));
    }
    let metadata = Json::Object(metadata);
    source_metadata(&metadata)?;
    Ok(!is_train_gate(&metadata) && !is_main_gate(&metadata))
}

fn terminal_rows<'a>(body: &'a Json, source: &str) -> Result<&'a [Json], HandlerError> {
    let rows = complete_rows(body, source)?;
    if body["offset"].as_u64() != Some(0) {
        return Err(HandlerError::Downstream(format!(
            "{source} does not start at offset zero"
        )));
    }
    let mut seen = BTreeSet::new();
    for gate in rows {
        let id = gate["id"].as_str().filter(|id| !id.is_empty());
        if gate["kind"] != "gate-run"
            || !matches!(gate["status"].as_str(), Some("closed" | "cancelled"))
            || !id.is_some_and(|id| seen.insert(id))
        {
            return Err(HandlerError::Downstream(format!(
                "{source} contains a duplicate or nonterminal gate row"
            )));
        }
    }
    Ok(rows)
}

/// A gate packet leaves on terminal closure. The generic station flow
/// counts steps, including completions on gate packets still open.
/// Use the exact close stamp instead of the page's admission order or
/// the rounded close date.
fn departures(body: &Json, since: DateTime<Utc>) -> Result<u64, HandlerError> {
    let mut moved = 0;
    let mut unread = None;
    for gate in terminal_rows(body, "terminal gate runs")? {
        if gate["status"] == "cancelled" {
            continue;
        }
        let id = gate["id"].as_str();
        match is_car_gate(gate) {
            Ok(false) => {}
            Ok(true) => match instant(&gate["picked"]["closed_at"]) {
                Some(closed_at) => moved += u64::from(closed_at > since),
                None => unread = Some((id, "exact close time is unread".into())),
            },
            Err(why) => unread = Some((id, why)),
        }
    }
    // A departure after the load sample also clears the condition. An
    // incomplete zero cannot prove absence, even on a whole listing.
    if moved == 0
        && let Some((id, why)) = unread
    {
        return Err(HandlerError::Downstream(format!(
            "gate departure unread for {}: {why}",
            id.unwrap_or_default()
        )));
    }
    Ok(moved)
}

fn cancellation_departure(
    audit: &Json,
    id: &str,
    since: DateTime<Utc>,
) -> Result<bool, HandlerError> {
    let unread = || {
        HandlerError::Downstream(format!(
            "gate {id}: the exact cancellation transition is unread"
        ))
    };
    let entries = audit["data"].as_array().ok_or_else(unread)?;
    let cancelled = entries
        .iter()
        .rfind(|entry| {
            entry["kind"] == "jobs.job.status_changed"
                && entry["job_id"] == id
                && entry["payload"]["id"] == id
                && entry["payload"]["new_status"] == "cancelled"
        })
        .ok_or_else(unread)?;
    match cancelled["payload"]["old_status"].as_str() {
        Some("open") => Ok(instant(&cancelled["at"]).ok_or_else(unread)? > since),
        Some("draft") => Ok(false),
        _ => Err(unread()),
    }
}

#[async_trait]
impl Handler for StationFeedAlarm {
    fn name(&self) -> &'static str {
        HANDLER
    }

    async fn invoke(
        &self,
        args: &[(String, Value)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let hours = match arg(args, "hours") {
            Some(Value::Int(hours)) if (1..=24).contains(hours) => *hours,
            _ => {
                return Err(HandlerError::Permanent(
                    "gate feed watch needs hours in 1..=24".into(),
                ));
            }
        };
        let firing = ctx.firing_instant()?;
        let rule = &ctx.rule_name;
        let base = self.base.trim_end_matches('/');
        let load = get_json(&self.client, &format!("{base}/api/stations/load"), rule).await?;
        let Some(feed) = full_feed(&load, STATION)? else {
            return Ok(());
        };
        // The load reader withholds the count unless this actor can see
        // the whole jobs population. The jobs list uses the same scope
        // and identity. Keep an extra calendar day beyond the whole days
        // in the window in case midnight falls between the two reads.
        let since = feed.as_of - TimeDelta::hours(hours);
        let history_days = hours / 24 + 1;
        let pick = format!(
            "closed_at,main_gate,train_gate,{SUBMISSION},{IMMUTABLE_METADATA}.{SUBMISSION},{}",
            SOURCE_LOCATORS.join(",")
        );
        let terminal = get_json(
            &self.client,
            &format!(
                "{base}/api/jobs?kind=gate-run&terminal=true&closed_within={history_days}&limit=500&pick={pick}"
            ),
            rule,
        )
        .await?;
        if departures(&terminal, since)? > 0 {
            return Ok(());
        }
        // Cancellation has no guaranteed close stamp or retained date and
        // may be outside that list. The audit holds the exact transition
        // even for an old cancellation; age it by that recorded instant.
        let cancelled = get_json(
            &self.client,
            &format!("{base}/api/jobs?kind=gate-run&status=cancelled&limit={CANCELLED_AUDIT_LIMIT}&pick={pick}"),
            rule,
        )
        .await?;
        let cancelled_rows = terminal_rows(&cancelled, "bounded cancelled gate audit")?;
        if cancelled_rows.len() > CANCELLED_AUDIT_LIMIT {
            return Err(HandlerError::Downstream(format!(
                "cancelled gate audit exceeds {CANCELLED_AUDIT_LIMIT} packets"
            )));
        }
        for gate in cancelled_rows {
            let id = gate["id"]
                .as_str()
                .filter(|id| uuid::Uuid::parse_str(id).is_ok())
                .filter(|_| gate["status"] == "cancelled")
                .ok_or_else(|| {
                    HandlerError::Downstream("cancelled gate identity is unread".into())
                })?;
            if !is_car_gate(gate)
                .map_err(|why| HandlerError::Downstream(format!("gate {id}: {why}")))?
            {
                continue;
            }
            let audit =
                get_json(&self.client, &format!("{base}/api/jobs/{id}/events"), rule).await?;
            if cancellation_departure(&audit, id, since)? {
                return Ok(());
            }
        }

        let open = get_json(
            &self.client,
            &format!(
                "{base}/api/jobs?kind=backlog-item&status=open&metadata_has={SUBJECT_KEY}&limit=500"
            ),
            rule,
        )
        .await?;
        let actor = ActorId::automation(format!("rule:{rule}")).to_string();
        let own: Vec<_> = complete_rows(&open, "open gate feed alarms")?
            .iter()
            .filter(|job| job["metadata"][boss_jobs::opened_by::OPENED_BY_KEY] == actor)
            .cloned()
            .collect();
        let existing = alarm_item::open_item(&own, SUBJECT_KEY, STATION);
        if alarm_item::already_recorded(existing, None) {
            return Ok(());
        }
        let evidence = format!(
            "At {}, the gate feed held {} against its limit of {}. The complete terminal gate-run read found no car departure in the {hours} hours since {since}.",
            feed.read_at, feed.count, feed.limit
        );
        let body = json!({
            "kind": "backlog-item",
            "title": "Gate feed is at or above its limit and no car has left",
            "subject": {"subject_kind": "custom", "id": STATION},
            "owner_id": owner_for_filing(self.owner.as_ref(), rule).await,
            "priority": "standard",
            "status": "open",
            "tags": [],
            "metadata": {
                "input_channel": lane_label(boss_jobs::channels::InputChannel::Telemetry),
                "area": "dispatcher",
                SUBJECT_KEY: STATION,
                "description": evidence,
                "reporter": HANDLER,
                "station_feed": {
                    "read_at": feed.read_at, "as_of": feed.as_of, "count": feed.count,
                    "limit": feed.limit, "since": since, "departed_cars": 0,
                    "window_hours": hours, "terminal_rows": terminal["total"],
                    "cancelled_rows": cancelled_rows.len(),
                },
            }
        });
        alarm_item::raise(
            &self.client,
            base,
            existing,
            body,
            &Occurrence::new(firing.to_rfc3339(), evidence),
            Default::default(),
            rule,
        )
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const AT: &str = "2026-12-12T18:00:00Z";

    fn load(count: Option<usize>, limit: i32) -> Json {
        json!({"as_of": AT, "total": 1, "data": [{
            "station": "gates", "workflow_kind": "gate-run",
            "feed": {"count": count, "limit": limit, "read_at": AT, "unread": []}
        }]})
    }

    #[test]
    fn only_a_complete_feed_at_or_above_its_served_limit_can_be_stalled() {
        let at_limit = full_feed(&load(Some(6), 6), "gates").unwrap().unwrap();
        assert_eq!((at_limit.count, at_limit.limit), (6, 6));
        let over_limit = full_feed(&load(Some(7), 6), "gates").unwrap().unwrap();
        assert_eq!((over_limit.count, over_limit.limit), (7, 6));
        assert!(full_feed(&load(Some(7), 8), "gates").unwrap().is_none());
        assert!(full_feed(&load(None, 6), "gates").is_err());
        let mut partial = load(Some(7), 6);
        partial["total"] = json!(2);
        assert!(full_feed(&partial, "gates").is_err());
    }

    fn terminal(id: &str, closed_at: Option<&str>) -> Json {
        json!({
            "id": id, "kind": "gate-run", "status": "closed",
            "closed_on": "2026-12-12", "picked": {"closed_at": closed_at}
        })
    }

    fn page(rows: Vec<Json>) -> Json {
        json!({"data": rows, "total": rows.len(), "offset": 0})
    }

    #[test]
    fn only_whole_terminal_packet_history_can_establish_no_departure() {
        let since = "2026-12-12T16:00:00Z".parse().unwrap();
        let prior = terminal("prior", Some("2026-12-12T15:59:59Z"));
        let unread = terminal("unknown", None);
        let recent = terminal("recent", Some("2026-12-12T16:00:01Z"));
        assert_eq!(departures(&page(vec![prior.clone()]), since).unwrap(), 0);
        assert_eq!(
            departures(&page(vec![prior.clone(), recent.clone()]), since).unwrap(),
            1
        );
        assert_eq!(
            departures(&page(vec![unread.clone(), recent.clone()]), since).unwrap(),
            1
        );
        assert!(departures(&page(vec![prior.clone(), unread]), since).is_err());
        assert!(departures(&page(vec![prior.clone(), prior]), since).is_err());
        assert!(departures(&json!({"data": [], "total": 1, "offset": 0}), since).is_err());
        let future = terminal("future", Some("2026-12-12T18:00:01Z"));
        assert_eq!(departures(&page(vec![future]), since).unwrap(), 1);
        let boundary = terminal("boundary", Some("2026-12-12T16:00:00Z"));
        assert_eq!(departures(&page(vec![boundary]), since).unwrap(), 0);

        let mut train = recent.clone();
        train["picked"]["train_gate"] = json!(true);
        let mut main = recent.clone();
        main["picked"]["main_gate"] = json!(true);
        assert_eq!(departures(&page(vec![train]), since).unwrap(), 0);
        assert_eq!(departures(&page(vec![main]), since).unwrap(), 0);
        let mut unbound = recent;
        unbound["picked"]["gate_submission"] = json!({"source": {"main_gate": true}});
        assert!(departures(&page(vec![unbound]), since).is_err());
    }

    #[test]
    fn only_a_gate_cancellation_that_left_the_queue_in_the_window_counts() {
        let since = "2026-12-12T16:00:00Z".parse().unwrap();
        let mut audit = json!({"data": [{
            "kind": "jobs.job.status_changed", "job_id": "gate",
            "at": "2026-12-12T16:10:00Z",
            "payload": {"id": "gate", "old_status": "open", "new_status": "cancelled"}
        }]});
        assert!(cancellation_departure(&audit, "gate", since).unwrap());
        assert!(cancellation_departure(&audit, "other", since).is_err());
        audit["data"][0]["payload"]["old_status"] = json!("draft");
        assert!(!cancellation_departure(&audit, "gate", since).unwrap());
    }

    #[tokio::test]
    async fn repeated_stalled_observations_file_one_owned_alarm() {
        use axum::{
            Json as Body, Router,
            extract::{Query, State},
            routing::get,
        };
        use std::{collections::BTreeMap, sync::Mutex};

        const RULE: &str = "a-stalled-gate-feed-is-alarmed";
        const CANCELLED: &str = "b8c16532-ca8c-4e4e-aff2-72d528feabb1";

        #[derive(Default)]
        struct Record {
            alarm: Option<Json>,
            posts: usize,
            history_days: Vec<String>,
        }
        type Shared = Arc<Mutex<Record>>;

        async fn observe() -> Body<Json> {
            Body(load(Some(6), 6))
        }

        async fn jobs(
            State(state): State<Shared>,
            Query(query): Query<BTreeMap<String, String>>,
        ) -> Body<Json> {
            let rows = match query.get("kind").map(String::as_str) {
                Some("gate-run") if query.get("terminal").is_some_and(|v| v == "true") => {
                    state
                        .lock()
                        .unwrap()
                        .history_days
                        .push(query["closed_within"].clone());
                    vec![terminal("prior", Some("2026-12-12T15:59:59Z"))]
                }
                Some("gate-run") if query.get("status").is_some_and(|v| v == "cancelled") => {
                    let mut cancelled = terminal(CANCELLED, None);
                    cancelled["status"] = json!("cancelled");
                    vec![cancelled]
                }
                Some("backlog-item")
                    if query.get("metadata_has").is_some_and(|v| v == SUBJECT_KEY) =>
                {
                    state.lock().unwrap().alarm.iter().cloned().collect()
                }
                _ => panic!("unexpected jobs query: {query:?}"),
            };
            Body(page(rows))
        }

        async fn audit() -> Body<Json> {
            Body(json!({"data": [{
                "kind": "jobs.job.status_changed", "job_id": CANCELLED,
                "at": "2026-12-12T15:59:59Z",
                "payload": {"id": CANCELLED, "old_status": "open", "new_status": "cancelled"}
            }]}))
        }

        async fn file(State(state): State<Shared>, Body(mut alarm): Body<Json>) -> Body<Json> {
            let mut record = state.lock().unwrap();
            record.posts += 1;
            alarm["id"] = json!("225bdfa3-29be-46d0-b827-04b1f941cc41");
            alarm["metadata"]["opened_by"] = json!(format!("automation:rule:{RULE}"));
            record.alarm = Some(alarm.clone());
            Body(alarm)
        }

        let state: Shared = Arc::default();
        let app = Router::new()
            .route("/api/stations/load", get(observe))
            .route("/api/jobs", get(jobs).post(file))
            .route(&format!("/api/jobs/{CANCELLED}/events"), get(audit))
            .with_state(state.clone());
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let handler = StationFeedAlarm::new(
            format!("http://{}", socket.local_addr().unwrap()),
            Arc::new(boss_core::platform_owner::Fixed("emp-owner".into())),
        );
        let _server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
        let invocation = InvocationContext {
            rule_name: RULE.into(),
            triggering_event_id: "tick".into(),
            triggering_topic: "clock.tick".into(),
            event_timestamp: None,
            event_payload: json!({"_at": AT}),
        };
        for _ in 0..2 {
            handler
                .invoke(&[("hours".into(), Value::Int(2))], &invocation)
                .await
                .unwrap();
        }
        handler
            .invoke(&[("hours".into(), Value::Int(24))], &invocation)
            .await
            .unwrap();
        let record = state.lock().unwrap();
        assert_eq!(record.posts, 1);
        assert_eq!(record.history_days, ["1", "1", "2"]);
        let alarm = record.alarm.as_ref().unwrap();
        assert_eq!(alarm["owner_id"], "emp-owner");
        assert_eq!(alarm["subject"]["id"], STATION);
        assert_eq!(alarm["metadata"][SUBJECT_KEY], STATION);
        assert_eq!(alarm["metadata"]["station_feed"]["count"], 6);
        assert_eq!(alarm["metadata"]["station_feed"]["limit"], 6);
        assert_eq!(alarm["metadata"]["station_feed"]["departed_cars"], 0);
    }
}
