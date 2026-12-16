//! Watch an explicitly enrolled unstaffed station. Both the ready
//! workload and the absence of work must be observed before raising.

use super::alarm_item::{self, Occurrence};
use super::common::{
    Retraction, api_client, dispatcher_actor_header, get_json, get_row, jobs_where, lane_label,
    owner_for_filing, recovery_note, retraction, sim_origin_value, withdrawal_fields, write_json,
};
use super::jobs_complete_linked_step::step_by_slug;
use async_trait::async_trait;
use boss_core::{actor::ActorId, job::StepStatus};
use boss_dispatcher::rules::{
    expr::Value,
    handler::{Handler, HandlerError, InvocationContext, arg},
};
use boss_jobs::conditional_completion::{CompletionOutcome, CompletionRequest, ExpectedStep};
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value as Json, json};
use std::sync::Arc;

const HANDLER: &str = "jobs.station_dead_end_alarm";
const SUBJECT_KEY: &str = "dead_end_station";

pub struct StationDeadEndAlarm {
    client: boss_core::machine_token::Client,
    base: String,
    owner: Arc<dyn boss_core::platform_owner::PlatformOwner>,
}

impl StationDeadEndAlarm {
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

    /// Compare against the observed unassigned ready step in the same
    /// operation as recording evidence and completing it. A lost compare
    /// leaves the executor's assignment and the original step untouched.
    async fn withdraw_unassigned(
        &self,
        id: &str,
        step_id: &str,
        evidence: &str,
        at: &str,
        rule: &str,
        signer: &ActorId,
    ) -> Result<bool, HandlerError> {
        let operation_id = uuid::Uuid::new_v5(
            &uuid::Uuid::NAMESPACE_OID,
            format!("{HANDLER}/{rule}/{id}/{step_id}/{at}").as_bytes(),
        );
        let request = CompletionRequest {
            operation_id,
            expected: ExpectedStep {
                status: StepStatus::Ready,
                assignee_id: None,
                version: None,
            },
            evidence: withdrawal_fields(evidence, HANDLER, at),
        };
        let base = self.base.trim_end_matches('/');
        let url = format!("{base}/api/jobs/{id}/steps/{step_id}/complete-if");
        let response = self
            .client
            .post(&url)
            .header("x-boss-user", dispatcher_actor_header(rule))
            .header("x-sim-origin", sim_origin_value())
            .json(&request)
            .send()
            .await
            .map_err(|error| HandlerError::Downstream(format!("POST {url}: {error}")))?;
        let status = response.status();
        let body = response.text().await.map_err(|error| {
            HandlerError::Downstream(format!("POST {url} returned {status}: {error}"))
        })?;
        match (status, serde_json::from_str::<CompletionOutcome>(&body)) {
            (
                reqwest::StatusCode::OK,
                Ok(
                    CompletionOutcome::Completed { receipt }
                    | CompletionOutcome::Replayed { receipt },
                ),
            ) if receipt.operation_id == operation_id
                && receipt.job_id.to_string() == id
                && receipt.step_id.to_string() == step_id
                && &receipt.actor == signer =>
            {
                Ok(true)
            }
            (
                reqwest::StatusCode::CONFLICT,
                Ok(
                    CompletionOutcome::PreconditionFailed { step_id: moved }
                    | CompletionOutcome::TerminalConflict { step_id: moved },
                ),
            ) if moved.to_string() == step_id => Ok(false),
            _ => Err(HandlerError::Downstream(format!(
                "POST {url} returned {status}: {body}"
            ))),
        }
    }
}

/// Require a complete response and exactly one row for the configured station.
fn station_row<'a>(body: &'a Json, station: &str) -> Result<&'a Json, HandlerError> {
    let rows = body["data"]
        .as_array()
        .filter(|rows| body["total"].as_u64() == Some(rows.len() as u64))
        .ok_or_else(|| HandlerError::Downstream("station response is incomplete".into()))?;
    let mut matches = rows.iter().filter(|row| row["station"] == station);
    match (matches.next(), matches.next()) {
        (Some(row), None) => Ok(row),
        _ => Err(HandlerError::Downstream(format!(
            "station response does not identify exactly one row for {station}"
        ))),
    }
}

fn stamp(value: &Json, what: &str) -> Result<DateTime<Utc>, HandlerError> {
    value
        .as_str()
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| HandlerError::Downstream(format!("{what} timestamp is unread")))
}

#[derive(Debug, PartialEq, Eq)]
enum Load {
    Clear(&'static str),
    Waiting {
        at: DateTime<Utc>,
        depth: u64,
        eligible_ready: u64,
        oldest_since: DateTime<Utc>,
    },
}

fn read_load(body: &Json, station: &str, bound: TimeDelta) -> Result<Load, HandlerError> {
    let row = station_row(body, station)?;
    let at = stamp(&body["as_of"], "load")?;
    let watch = &row["work_watch"];
    let depth = row["depth"].as_u64();
    let read = (
        depth,
        watch["eligible_ready"].as_u64(),
        watch["active"].as_u64(),
    );
    let (Some(depth), Some(eligible_ready), Some(active)) = read else {
        return Err(HandlerError::Downstream(format!(
            "{station}: whole-scope work state is unread"
        )));
    };
    match row["kind"].as_str() {
        Some("equipment") => {
            return Ok(Load::Clear(
                "the station declares its own equipment executor",
            ));
        }
        Some("group" | "constraint") => {}
        _ => {
            return Err(HandlerError::Downstream(format!(
                "{station}: station kind is unread"
            )));
        }
    }
    if active > 0 {
        return Ok(Load::Clear("the station has an active step"));
    }
    if eligible_ready == 0 {
        return Ok(Load::Clear("the station has no eligible ready work"));
    }
    let oldest_since = stamp(
        &watch["oldest_eligible_since"],
        "oldest eligible ready step",
    )?;
    if oldest_since > at {
        return Err(HandlerError::Downstream(format!(
            "{station}: the oldest ready time is later than the load read"
        )));
    }
    if at - oldest_since < bound {
        return Ok(Load::Clear(
            "the oldest eligible wait is below the configured bound",
        ));
    }
    Ok(Load::Waiting {
        at,
        depth,
        eligible_ready,
        oldest_since,
    })
}

fn observed_departures(
    body: &Json,
    station: &str,
    hours: i64,
    load_at: DateTime<Utc>,
) -> Result<u64, HandlerError> {
    let row = station_row(body, station)?;
    let as_of = stamp(&body["as_of"], "flow")?;
    let since = stamp(&body["since"], "flow window start")?;
    if body["scope"] != "All"
        || body["window_hours"].as_i64() != Some(hours)
        || row["basis"] != "step-window-v1"
        || !row["counted_from"].is_null()
        || as_of < load_at
        || as_of - since != TimeDelta::hours(hours)
    {
        return Err(HandlerError::Downstream(format!(
            "{station}: a whole, current step-flow window is unread"
        )));
    }
    let departed = row["departed"].as_u64();
    // A known departure is recovery even if an unrelated move had an
    // unread end. An incomplete zero cannot establish starvation.
    departed
        .filter(|count| *count > 0 || row["unrecorded"].as_u64() == Some(0))
        .ok_or_else(|| {
            HandlerError::Downstream(format!("{station}: departure count is incomplete"))
        })
}

#[async_trait]
impl Handler for StationDeadEndAlarm {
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
                return Err(HandlerError::Permanent(
                    "station watch needs a station name".into(),
                ));
            }
        };
        let hours = match arg(args, "hours") {
            Some(Value::Int(hours)) if (1..=24).contains(hours) => *hours,
            _ => {
                return Err(HandlerError::Permanent(
                    "station watch needs hours in 1..=24".into(),
                ));
            }
        };
        let at = ctx.firing_instant()?.to_rfc3339();
        let rule = &ctx.rule_name;
        let base = self.base.trim_end_matches('/');
        let load = get_json(&self.client, &format!("{base}/api/stations/load"), rule).await?;
        let work = read_load(&load, station, TimeDelta::hours(hours))?;
        // Read the window after load so it covers departures up to the
        // readiness observation. A claim observed in load is already
        // sufficient recovery and needs no second request.
        let (evidence, stalled) = match work {
            Load::Clear(reason) => (format!("At the current load read, {reason}."), None),
            Load::Waiting {
                at: load_at,
                depth,
                eligible_ready,
                oldest_since,
            } => {
                let flow = get_json(
                    &self.client,
                    &format!("{base}/api/stations/flow?window_hours={hours}"),
                    rule,
                )
                .await?;
                let served = observed_departures(&flow, station, hours, load_at)?;
                if served == 0 {
                    let age_hours = (load_at - oldest_since).num_hours();
                    let evidence = format!(
                        "At {load_at}, {station} held {depth} packets and {eligible_ready} eligible ready steps, oldest ready since {oldest_since} ({age_hours} hours). It held no active step and the last {hours} hours recorded no departure."
                    );
                    let reading = json!({
                        "read_at": load_at, "depth": depth, "eligible_ready": eligible_ready,
                        "oldest_ready_since": oldest_since, "oldest_ready_age_hours": age_hours,
                        "active": 0, "departures": served, "threshold_hours": hours
                    });
                    (evidence, Some(reading))
                } else {
                    (
                        format!(
                            "{station} recorded {served} departures in the last {hours} hours."
                        ),
                        None,
                    )
                }
            }
        };
        let mut open = jobs_where(
            &self.client,
            base,
            "kind=backlog-item&status=open&metadata_has=dead_end_station",
            rule,
        )
        .await?;
        let signer = ActorId::automation(format!("rule:{rule}"));
        let actor = signer.to_string();
        let own = |job: &Json| job["metadata"][boss_jobs::opened_by::OPENED_BY_KEY] == actor;
        open.retain(own);
        let alarm = alarm_item::open_item(&open, SUBJECT_KEY, station);
        if let Some(reading) = stalled {
            let owner = owner_for_filing(self.owner.as_ref(), rule).await;
            let body = json!({
                "kind": "backlog-item",
                "title": format!("Station has ready work with nobody working it: {station}"),
                "subject": {"subject_kind": "custom", "id": station},
                "owner_id": owner,
                "priority": "standard",
                "status": "open",
                "tags": [],
                "metadata": {
                    "input_channel": lane_label(boss_jobs::channels::InputChannel::Telemetry),
                    "area": "dispatcher",
                    SUBJECT_KEY: station,
                    "description": evidence,
                    "station_load": reading,
                    "reporter": HANDLER,
                },
            });
            alarm_item::raise(
                &self.client,
                base,
                alarm,
                body,
                &Occurrence::new(at, evidence),
                Default::default(),
                rule,
            )
            .await?;
            return Ok(());
        }
        let Some(alarm) = alarm else {
            return Ok(());
        };
        let id = alarm["id"].as_str().ok_or_else(|| {
            HandlerError::Downstream(format!("{station}: the open alarm's id is unread"))
        })?;
        let job_url = format!("{base}/api/jobs/{id}");
        let mut current = get_row(&self.client, &job_url, rule).await?;
        let still_ours = |job: &Json| {
            job["id"].as_str() == Some(id)
                && job["status"] == "open"
                && own(job)
                && job["metadata"][SUBJECT_KEY].as_str() == Some(station.as_str())
        };
        if !still_ours(&current) {
            return Ok(());
        }
        let why_open = match retraction(&current) {
            Some(Retraction::Complete { slug, step_id })
                if step_by_slug(&current, &slug)
                    .and_then(|step| step.get("assignee_id"))
                    .is_some_and(Json::is_null) =>
            {
                if self
                    .withdraw_unassigned(id, &step_id, &evidence, &at, rule, &signer)
                    .await?
                {
                    return Ok(());
                }
                current = get_row(&self.client, &job_url, rule).await?;
                "the recovery step changed after observation".into()
            }
            Some(Retraction::Complete { slug, .. }) => {
                format!("`{slug}` is assigned or its assignment is unread")
            }
            Some(Retraction::Annotate { why_open }) => why_open,
            None => {
                return Err(HandlerError::Downstream(format!(
                    "{station}: the open alarm has no retractable step"
                )));
            }
        };
        if still_ours(&current) && current["metadata"]["recovered_at"].is_null() {
            write_json(
                &self.client,
                reqwest::Method::PATCH,
                &format!("{job_url}/metadata"),
                &json!(recovery_note(&evidence, HANDLER, &at, &why_open)),
                rule,
            )
            .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DRAFTING: &str = "drafting";
    const READ_AT: &str = "2026-11-30T04:50:00Z";
    const OLDEST_READY: &str = "2026-09-28T04:50:00Z";

    fn load(ready: u64, active: u64, since: Json) -> Json {
        json!({"as_of": READ_AT, "total": 1, "data": [{
            "station": DRAFTING, "kind": "group", "depth": 90,
            "work_watch": {"eligible_ready": ready, "active": active, "oldest_eligible_since": since}
        }]})
    }

    fn flow(departed: u64, unrecorded: u64) -> Json {
        json!({"scope": "All", "window_hours": 4, "since": "2026-11-30T00:50:00Z",
            "as_of": READ_AT, "total": 1, "data": [{
                "station": DRAFTING, "basis": "step-window-v1", "departed": departed,
                "unrecorded": unrecorded, "counted_from": null
            }]
        })
    }

    #[test]
    fn drafting_waits_and_an_active_claim_or_a_fresh_queue_clears_it() {
        let bound = TimeDelta::hours(4);
        assert_eq!(
            read_load(&load(90, 0, json!(OLDEST_READY)), DRAFTING, bound).unwrap(),
            Load::Waiting {
                at: READ_AT.parse().unwrap(),
                depth: 90,
                eligible_ready: 90,
                oldest_since: OLDEST_READY.parse().unwrap(),
            },
        );
        for healthy in [
            load(90, 1, json!(OLDEST_READY)),
            load(90, 0, json!("2026-11-30T00:51:00Z")),
            load(0, 0, Json::Null),
        ] {
            assert!(matches!(
                read_load(&healthy, DRAFTING, bound),
                Ok(Load::Clear(_))
            ));
        }
        let mut staffed = load(90, 0, json!(OLDEST_READY));
        staffed["data"][0]["kind"] = json!("equipment");
        assert!(matches!(
            read_load(&staffed, DRAFTING, bound),
            Ok(Load::Clear(_))
        ));
    }

    #[test]
    fn unread_partial_or_stale_observations_are_not_clear_or_starved() {
        let bound = TimeDelta::hours(4);
        let mut partial = load(90, 0, json!(OLDEST_READY));
        partial["total"] = json!(2);
        let mut old_version = load(90, 0, json!(OLDEST_READY));
        old_version["data"][0]["work_watch"] = Json::Null;
        for unread in [partial, old_version, load(90, 0, Json::Null)] {
            assert!(read_load(&unread, DRAFTING, bound).is_err());
        }
        let now = READ_AT.parse().unwrap();
        assert_eq!(
            observed_departures(&flow(0, 0), DRAFTING, 4, now).unwrap(),
            0
        );
        assert_eq!(
            observed_departures(&flow(1, 1), DRAFTING, 4, now).unwrap(),
            1
        );
        assert!(observed_departures(&flow(0, 1), DRAFTING, 4, now).is_err());
        assert!(observed_departures(&flow(0, 0), DRAFTING, 5, now).is_err());
        assert!(
            observed_departures(&flow(0, 0), DRAFTING, 4, now + TimeDelta::seconds(1)).is_err()
        );
    }

    #[tokio::test]
    async fn the_enrolled_station_files_once_then_withdraws_after_a_departure() {
        use axum::{
            Json as Body, Router,
            extract::State,
            http::StatusCode,
            response::IntoResponse,
            routing::{get, patch, post},
        };
        use std::sync::Mutex;

        const JOB: &str = "225bdfa3-29be-46d0-b827-04b1f941cc41";
        const STEP: &str = "9a10cfcc-5aea-4cff-97da-a397c711e638";

        #[derive(Default)]
        struct Record {
            alarm: Option<Json>,
            filed: usize,
            departure_count: u64,
            unread: bool,
            nominate_before_cas: bool,
        }
        type Shared = Arc<Mutex<Record>>;
        async fn observe(State(state): State<Shared>) -> Result<Body<Json>, StatusCode> {
            let state = state.lock().unwrap();
            if state.unread {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            Ok(Body(load(90, 0, json!(OLDEST_READY))))
        }
        async fn window(State(state): State<Shared>) -> Body<Json> {
            Body(flow(state.lock().unwrap().departure_count, 0))
        }
        async fn open(State(state): State<Shared>) -> Body<Json> {
            let state = state.lock().unwrap();
            let mut rows = vec![json!({
                "id": "unrelated-1",
                "status": "open",
                "metadata": {SUBJECT_KEY: DRAFTING, "opened_by": "emp-owner"},
            })];
            rows.extend(
                state
                    .alarm
                    .iter()
                    .filter(|job| job["status"] == "open")
                    .cloned(),
            );
            Body(json!({"total": rows.len(), "data": rows}))
        }
        async fn file(State(state): State<Shared>, Body(mut body): Body<Json>) -> Body<Json> {
            let mut state = state.lock().unwrap();
            state.filed += 1;
            body["id"] = json!(JOB);
            body["metadata"]["opened_by"] =
                json!("automation:rule:a-station-with-ready-work-and-no-worker-is-alarmed");
            body["steps"] = json!([{"id": STEP, "spec_slug": "triage", "status": "ready", "assignee_id": null, "metadata": {}}]);
            state.alarm = Some(body.clone());
            Body(body)
        }
        async fn alarm(State(state): State<Shared>) -> Body<Json> {
            Body(state.lock().unwrap().alarm.clone().unwrap())
        }
        async fn note(State(state): State<Shared>, Body(note): Body<Json>) -> StatusCode {
            let mut state = state.lock().unwrap();
            let metadata = state.alarm.as_mut().unwrap()["metadata"]
                .as_object_mut()
                .unwrap();
            metadata.extend(note.as_object().unwrap().clone());
            StatusCode::NO_CONTENT
        }
        async fn finish(
            State(state): State<Shared>,
            Body(body): Body<CompletionRequest>,
        ) -> impl IntoResponse {
            use boss_core::job::StepStatus;
            assert_eq!(body.expected.status, StepStatus::Ready);
            assert_eq!(body.expected.assignee_id, None);
            assert_eq!(body.evidence["disposition"], "stale");
            let mut state = state.lock().unwrap();
            let nominate = std::mem::take(&mut state.nominate_before_cas);
            let job = state.alarm.as_mut().unwrap();
            if nominate {
                job["steps"][0]["assignee_id"] = json!("emp-owner");
                return (
                    StatusCode::CONFLICT,
                    Body(json!({"outcome": "precondition_failed", "step_id": STEP})),
                );
            }
            assert!(job["steps"][0]["assignee_id"].is_null());
            job["steps"][0]["metadata"] = json!(body.evidence);
            job["steps"][0]["status"] = json!("completed");
            job["status"] = json!("closed");
            (
                StatusCode::OK,
                Body(json!({
                    "outcome": "completed", "receipt": {
                        "operation_id": body.operation_id, "job_id": JOB, "step_id": STEP,
                        "event_id": uuid::Uuid::new_v4(),
                        "actor": "automation:rule:a-station-with-ready-work-and-no-worker-is-alarmed",
                        "recorded_at": READ_AT
                    }
                })),
            )
        }

        let state: Shared = Arc::default();
        let app = Router::new()
            .route("/api/stations/load", get(observe))
            .route("/api/stations/flow", get(window))
            .route("/api/jobs", get(open).post(file))
            .route(&format!("/api/jobs/{JOB}"), get(alarm))
            .route(&format!("/api/jobs/{JOB}/metadata"), patch(note))
            .route(
                &format!("/api/jobs/{JOB}/steps/{STEP}/complete-if"),
                post(finish),
            )
            .with_state(state.clone());
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let handler = StationDeadEndAlarm::new(
            format!("http://{}", socket.local_addr().unwrap()),
            Arc::new(boss_core::platform_owner::Fixed("emp-owner".into())),
        );
        let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
        let ctx = InvocationContext {
            rule_name: "a-station-with-ready-work-and-no-worker-is-alarmed".into(),
            triggering_event_id: "tick".into(),
            triggering_topic: "clock.tick".into(),
            event_timestamp: None,
            event_payload: json!({"_at": READ_AT}),
        };
        let args = [
            ("station".into(), Value::String(DRAFTING.into())),
            ("hours".into(), Value::Int(4)),
        ];
        handler.invoke(&args, &ctx).await.unwrap();
        handler.invoke(&args, &ctx).await.unwrap();
        {
            let mut record = state.lock().unwrap();
            assert_eq!(record.filed, 1);
            let alarm = record.alarm.as_ref().unwrap();
            assert_eq!(alarm["owner_id"], "emp-owner");
            assert_eq!(alarm["metadata"][SUBJECT_KEY], DRAFTING);
            assert_eq!(alarm["metadata"]["station_load"]["depth"], 90);
            assert_eq!(
                alarm["metadata"]["station_load"]["oldest_ready_age_hours"],
                1512
            );
            record.unread = true;
        }
        assert!(handler.invoke(&args, &ctx).await.is_err());
        {
            let mut record = state.lock().unwrap();
            assert_eq!(record.alarm.as_ref().unwrap()["status"], "open");
            assert_eq!(record.filed, 1);
            record.unread = false;
            record.departure_count = 1;
            record.nominate_before_cas = true;
        }
        handler.invoke(&args, &ctx).await.unwrap();
        {
            let mut record = state.lock().unwrap();
            let job = record.alarm.as_mut().unwrap();
            assert_eq!(job["status"], "open");
            assert_eq!(job["metadata"]["recovered_by"], HANDLER);
            assert_eq!(job["steps"][0]["assignee_id"], "emp-owner");
            assert!(job["steps"][0]["metadata"]["disposition"].is_null());
            job["steps"][0]["assignee_id"] = Json::Null;
        }
        handler.invoke(&args, &ctx).await.unwrap();
        assert_eq!(
            state.lock().unwrap().alarm.as_ref().unwrap()["status"],
            "closed"
        );
        server.abort();
    }
}
