//! Report a claims-history retention pass that has not drained within its
//! bound (backlog 604eae6d).
//!
//! Car cfe4a85b (backlog b8622460) made each retention rule commit by
//! itself and recorded what a pass found on the head row GET /api/claims
//! serves as `projection.retention`: `drained_at`, when a pass last ran
//! every rule and left nothing expired, and `refused_since`, the first
//! refused pass since then. It left out the alarm. On 2026-12-14 the
//! finished-jobs rule was refused from 21:05:57Z, at least eleven times,
//! until a pass drained by 22:08:02Z, and nobody was told: `boss orient`
//! prints a line, but only to a seat that starts a turn inside the
//! episode.
//!
//! TWO CONDITIONS, ONE ALARM. A refusal older than the rule's bound files
//! it, naming the refusal text the head row keeps, which names the refused
//! rule. So does a `drained_at` older than the bound with no refusal
//! recorded, because a pass that stopped running reads exactly that way,
//! and so does one that spends its whole row budget on every pass and
//! never reaches the end. A pass that drained within the bound holds the
//! alarm open RECOVERED for the rule's window (`common::hold`) and then
//! withdraws it.
//!
//! UNREAD IS NOT CLEAR. A claims read that fails, carries no retention
//! reading (an older server's `#[serde(default)]`), or has neither instant
//! (a generation no pass has finished yet) fails the firing: it files
//! nothing and clears nothing.

use std::sync::Arc;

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
use serde_json::{Map, Value as Json, json};

use super::alarm_item::{self, EVIDENCE_BYTES, Occurrence, Recovery};
use super::common::{
    api_client, get_json, hold_window, jobs_where_slim, lane_label, owner_for_filing,
};

const HANDLER: &str = "jobs.claims_retention_watch";
const SUBJECT_KEY: &str = "claims_retention_subject";
const SUBJECT: &str = "claims-history";
/// The longest bound a rule may declare: the retention floor is a week.
const MAX_AGE_HOURS: i64 = 168;

/// `projection.retention` as GET /api/claims serves it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Retention {
    drained_at: Option<DateTime<Utc>>,
    refused_since: Option<DateTime<Utc>>,
    refusals: i64,
    refusal: Option<String>,
}

/// What one reading says against the bound.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Judgement {
    /// Refused for longer than the bound.
    Refused { since: DateTime<Utc> },
    /// No refusal, and the last drain is older than the bound.
    Stale { drained_at: DateTime<Utc> },
    /// Refused, but not yet for as long as the bound: neither files nor
    /// clears, because nothing has drained.
    Refusing,
    /// A pass drained within the bound and nothing is refused since.
    Drained { drained_at: DateTime<Utc> },
}

fn retention(response: &Json) -> Result<Retention, HandlerError> {
    let unread =
        |why: &str| HandlerError::Downstream(format!("{HANDLER}: claims retention reading {why}"));
    let reading = response
        .pointer("/projection/retention")
        .and_then(Json::as_object)
        .ok_or_else(|| unread("is absent"))?;
    let instant = |key: &str| match reading.get(key) {
        Some(Json::Null) => Ok(None),
        Some(Json::String(at)) => at
            .parse::<DateTime<Utc>>()
            .map(Some)
            .map_err(|_| unread(&format!("has an unreadable {key}"))),
        _ => Err(unread(&format!("has no {key}"))),
    };
    let refusals = reading
        .get("refusals")
        .and_then(Json::as_i64)
        .filter(|n| *n >= 0)
        .ok_or_else(|| unread("has no refusal count"))?;
    let refusal = match reading.get("refusal") {
        Some(Json::Null) => None,
        Some(Json::String(text)) => Some(text.clone()),
        _ => return Err(unread("has no refusal text field")),
    };
    let retention = Retention {
        drained_at: instant("drained_at")?,
        refused_since: instant("refused_since")?,
        refusals,
        refusal,
    };
    // The head row writes the three together: a refusal instant with no
    // count, or a count with no instant, is a reading nobody wrote.
    if retention.refused_since.is_some() != (retention.refusals > 0) {
        return Err(unread("names a refusal instant and count that disagree"));
    }
    Ok(retention)
}

fn judge(
    reading: &Retention,
    now: DateTime<Utc>,
    bound: TimeDelta,
) -> Result<Judgement, HandlerError> {
    match (reading.refused_since, reading.drained_at) {
        (Some(since), _) if now - since > bound => Ok(Judgement::Refused { since }),
        (Some(_), _) => Ok(Judgement::Refusing),
        (None, Some(drained_at)) if now - drained_at > bound => Ok(Judgement::Stale { drained_at }),
        (None, Some(drained_at)) => Ok(Judgement::Drained { drained_at }),
        (None, None) => Err(HandlerError::Downstream(format!(
            "{HANDLER}: no retention pass has drained or been refused in this generation, so \
             there is no instant to age"
        ))),
    }
}

fn when(at: Option<DateTime<Utc>>) -> String {
    at.map(|at| at.to_rfc3339())
        .unwrap_or_else(|| "never in this generation".into())
}

pub struct ClaimsRetentionWatch {
    client: boss_core::machine_token::Client,
    base: String,
    owner: Arc<dyn PlatformOwner>,
}

impl ClaimsRetentionWatch {
    pub fn new(base: impl Into<String>, owner: Arc<dyn PlatformOwner>) -> Arc<Self> {
        Arc::new(Self {
            client: api_client(),
            base: base.into(),
            owner,
        })
    }
}

#[async_trait]
impl Handler for ClaimsRetentionWatch {
    fn name(&self) -> &'static str {
        HANDLER
    }

    async fn invoke(
        &self,
        args: &[(String, Value)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let hours = match arg(args, "age_hours") {
            Some(Value::Int(hours)) if (1..=MAX_AGE_HOURS).contains(hours) => *hours,
            _ => {
                return Err(HandlerError::Permanent(format!(
                    "{HANDLER} needs age_hours in 1..={MAX_AGE_HOURS}"
                )));
            }
        };
        let bound = TimeDelta::hours(hours);
        let window = hold_window(args).map_err(HandlerError::Permanent)?;
        let now = ctx.firing_instant()?;
        let rule = &ctx.rule_name;
        let base = self.base.trim_end_matches('/');
        // The retention reading rides on every claims read; one open-claim
        // row keeps the unrelated part of the answer small.
        let response = get_json(&self.client, &format!("{base}/api/claims?limit=1"), rule).await?;
        let reading = retention(&response)?;
        let judgement = judge(&reading, now, bound)?;
        if judgement == Judgement::Refusing {
            return Ok(());
        }
        let open = jobs_where_slim(
            &self.client,
            base,
            &format!("kind=backlog-item&status=open&metadata_has={SUBJECT_KEY}"),
            rule,
        )
        .await?;
        // The subject key is mutable; only the signed filer lets this rule
        // adopt and later withdraw an item.
        let filer = ActorId::automation(format!("rule:{rule}")).to_string();
        let alarm = open.iter().find(|item| {
            alarm_item::is_open(item)
                && item["metadata"][OPENED_BY_KEY] == filer
                && item["metadata"][SUBJECT_KEY] == SUBJECT
        });
        let (state, episode, evidence) = match judgement {
            Judgement::Drained { drained_at } => {
                let Some(alarm) = alarm else {
                    return Ok(());
                };
                let evidence = format!(
                    "At {now}, the claims-history retention pass had drained at {drained_at}, \
                     within the {hours}-hour bound, with no refusal recorded since.",
                    now = now.to_rfc3339(),
                    drained_at = drained_at.to_rfc3339(),
                );
                return Recovery {
                    client: &self.client,
                    base,
                    handler: HANDLER,
                    key: SUBJECT_KEY,
                    rule,
                }
                .note(alarm, &evidence, now, window)
                .await;
            }
            Judgement::Refused { since } => (
                "refused",
                format!("refused since {}", since.to_rfc3339()),
                format!(
                    "At {now}, the claims-history retention pass had been refused {refusals} \
                     time(s) since {since}, longer than the {hours}-hour bound. The last pass \
                     to drain was {drained}. The newest refusal, which names the refused rule: \
                     {text}",
                    now = now.to_rfc3339(),
                    refusals = reading.refusals,
                    since = since.to_rfc3339(),
                    drained = when(reading.drained_at),
                    text = reading.refusal.as_deref().unwrap_or("no text recorded"),
                ),
            ),
            Judgement::Stale { drained_at } => (
                "stale",
                format!("not drained since {}", drained_at.to_rfc3339()),
                format!(
                    "At {now}, the claims-history retention pass last drained at {drained}, \
                     longer ago than the {hours}-hour bound, and no refusal is recorded: the \
                     pass has stopped running, or every pass spends its whole row budget \
                     without reaching the end.",
                    now = now.to_rfc3339(),
                    drained = drained_at.to_rfc3339(),
                ),
            ),
            Judgement::Refusing => return Ok(()),
        };
        let evidence = alarm_item::clip(&evidence, EVIDENCE_BYTES);
        let finding = json!({
            "state": state,
            "drained_at": reading.drained_at,
            "refused_since": reading.refused_since,
            "refusals": reading.refusals,
            "refusal": reading.refusal,
            "age_hours": hours,
            "read_at": now,
        });
        let occurrence = Occurrence::new(now.to_rfc3339(), &evidence).in_episode(episode);
        // The reading on an open alarm is rewritten only with a new
        // episode, so a quarter-hourly tick over one long refusal, whose
        // count climbs every pass, writes nothing. The episode's own
        // evidence rides the occurrence log.
        let mut refresh = Map::new();
        if alarm.is_some_and(|item| alarm_item::is_new_occurrence(item, &occurrence)) {
            refresh.insert("claims_retention".into(), finding.clone());
        }
        let body = json!({
            "kind": "backlog-item",
            "title": "CLAIMS HISTORY RETENTION has not drained within its bound",
            "subject": {"subject_kind": "custom", "id": SUBJECT},
            "owner_id": owner_for_filing(self.owner.as_ref(), rule).await,
            "priority": "standard",
            "status": "open",
            "tags": [],
            "metadata": {
                "input_channel": lane_label(InputChannel::Telemetry),
                "area": "jobs",
                SUBJECT_KEY: SUBJECT,
                "description": evidence,
                "reporter": HANDLER,
                "claims_retention": finding,
            }
        });
        alarm_item::raise(&self.client, base, alarm, body, &occurrence, refresh, rule).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first refused pass of 2026-12-14's episode, as read live.
    const REFUSED: &str = "2026-12-14T21:05:57Z";
    const DRAINED: &str = "2026-12-14T22:08:02Z";
    const RULE_NAME: &str = "a-claims-history-retention-that-does-not-drain-is-alarmed";
    const REFUSAL: &str = "finished jobs: claims history unavailable: canceling statement due to statement timeout; the other rules deleted 0 expired rows, which stay deleted";

    fn at(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }

    fn claims(drained: Option<&str>, refused: Option<&str>, refusals: i64) -> Json {
        json!({"as_of": 400, "projection": {"through": 400, "retention": {
            "drained_at": drained, "refused_since": refused, "refusals": refusals,
            "refusal": refused.map(|_| REFUSAL),
        }}})
    }

    #[test]
    fn an_absent_or_inconsistent_retention_reading_is_unread_not_clear() {
        let whole = claims(Some("2026-12-14T20:00:00Z"), Some(REFUSED), 11);
        assert_eq!(
            retention(&whole).unwrap(),
            Retention {
                drained_at: Some(at("2026-12-14T20:00:00Z")),
                refused_since: Some(at(REFUSED)),
                refusals: 11,
                refusal: Some(REFUSAL.into()),
            }
        );
        assert!(retention(&json!({"projection": {"through": 400}})).is_err());
        for (path, value) in [
            ("/projection/retention/refusals", json!("11")),
            ("/projection/retention/refusals", json!(-1)),
            ("/projection/retention/refusals", json!(0)),
            ("/projection/retention/refused_since", json!("yesterday")),
            ("/projection/retention/drained_at", json!(7)),
            ("/projection/retention/refusal", json!(3)),
        ] {
            let mut bad = whole.clone();
            *bad.pointer_mut(path).unwrap() = value;
            assert!(retention(&bad).is_err(), "{path}");
        }
        let mut missing = whole.clone();
        missing["projection"]["retention"]
            .as_object_mut()
            .unwrap()
            .remove("drained_at");
        assert!(retention(&missing).is_err());
        // A count with no instant is as unwritten as the reverse.
        assert!(retention(&claims(Some(DRAINED), None, 3)).is_err());
    }

    #[test]
    fn the_december_hour_does_not_file_under_a_three_hour_bound_and_a_longer_one_does() {
        let bound = TimeDelta::hours(3);
        let refusing = retention(&claims(None, Some(REFUSED), 11)).unwrap();
        // The episode drained at 22:08 after about an hour: still refusing.
        assert_eq!(
            judge(&refusing, at("2026-12-14T22:05:00Z"), bound).unwrap(),
            Judgement::Refusing
        );
        assert_eq!(
            judge(&refusing, at("2026-12-15T00:06:00Z"), bound).unwrap(),
            Judgement::Refused { since: at(REFUSED) }
        );
        let drained = retention(&claims(Some(DRAINED), None, 0)).unwrap();
        assert_eq!(
            judge(&drained, at("2026-12-14T22:14:00Z"), bound).unwrap(),
            Judgement::Drained {
                drained_at: at(DRAINED)
            }
        );
        // A pass that stopped: an old drain and no refusal at all.
        assert_eq!(
            judge(&drained, at("2026-12-15T01:09:00Z"), bound).unwrap(),
            Judgement::Stale {
                drained_at: at(DRAINED)
            }
        );
        // A generation no pass has finished leaves nothing to age.
        let unjudged = retention(&claims(None, None, 0)).unwrap();
        assert!(judge(&unjudged, at(DRAINED), bound).is_err());
    }

    #[tokio::test]
    async fn a_standing_refusal_files_once_names_its_rule_and_recovers_on_a_drain() {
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
            patches: usize,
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
            // Someone else's item on the same key is never adopted.
            open.insert(
                0,
                json!({"id":"foreign-1","status":"open",
                "metadata":{(SUBJECT_KEY):SUBJECT, (OPENED_BY_KEY):"emp-editor"}}),
            );
            Body(json!({"total":open.len(),"data":open}))
        }
        async fn file(State(state): State<Shared>, Body(mut alarm): Body<Json>) -> Body<Json> {
            let mut r = state.lock().unwrap();
            r.filed += 1;
            alarm["id"] = json!("alarm-1");
            alarm["metadata"][OPENED_BY_KEY] =
                json!(ActorId::automation(format!("rule:{RULE_NAME}")).to_string());
            alarm["steps"] = json!([{"id":"triage-1","spec_slug":"triage","status":"ready"}]);
            r.alarm = Some(alarm.clone());
            Body(alarm)
        }
        async fn alarm(State(state): State<Shared>) -> Body<Json> {
            Body(state.lock().unwrap().alarm.clone().unwrap())
        }
        async fn merge(State(state): State<Shared>, Body(merge): Body<Json>) -> StatusCode {
            let mut r = state.lock().unwrap();
            r.patches += 1;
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
        let state = Arc::new(Mutex::new(Record {
            claims: claims(Some("2026-12-14T20:58:00Z"), Some(REFUSED), 4),
            alarm: None,
            filed: 0,
            patches: 0,
        }));
        let app = Router::new()
            .route("/api/claims", get(claims_read))
            .route("/api/jobs", get(jobs).post(file))
            .route("/api/jobs/alarm-1", get(alarm))
            .route("/api/jobs/alarm-1/metadata", patch(merge))
            .route("/api/jobs/alarm-1/priority", put(priority))
            .with_state(state.clone());
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let handler = ClaimsRetentionWatch::new(
            format!("http://{}", socket.local_addr().unwrap()),
            Arc::new(boss_core::platform_owner::Fixed("owner".into())),
        );
        let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
        let ctx = |at: &str| InvocationContext {
            rule_name: RULE_NAME.into(),
            triggering_event_id: "tick".into(),
            triggering_topic: "clock.tick".into(),
            event_payload: json!({"_at": at}),
            event_timestamp: None,
        };
        let args = [
            ("age_hours".into(), Value::Int(3)),
            ("hold_days".into(), Value::Int(1)),
        ];
        // Inside the bound, a refusal files nothing.
        handler
            .invoke(&args, &ctx("2026-12-14T22:00:00Z"))
            .await
            .unwrap();
        assert_eq!(state.lock().unwrap().filed, 0);
        // Past it, one alarm, however many ticks read it, and a climbing
        // count is not a new occurrence.
        handler
            .invoke(&args, &ctx("2026-12-15T00:10:00Z"))
            .await
            .unwrap();
        state.lock().unwrap().claims = claims(Some("2026-12-14T20:58:00Z"), Some(REFUSED), 40);
        handler
            .invoke(&args, &ctx("2026-12-15T00:25:00Z"))
            .await
            .unwrap();
        {
            let r = state.lock().unwrap();
            assert_eq!((r.filed, r.patches), (1, 0));
            let alarm = r.alarm.as_ref().unwrap();
            assert_eq!(alarm["owner_id"], "owner");
            assert_eq!(alarm["subject"]["id"], SUBJECT);
            assert_eq!(alarm["metadata"]["input_channel"], "telemetry/monitoring");
            let finding = &alarm["metadata"]["claims_retention"];
            assert_eq!(finding["state"], "refused");
            assert_eq!(finding["refusal"], REFUSAL);
            assert_eq!(finding["age_hours"], 3);
            let said = alarm["metadata"]["description"].as_str().unwrap();
            assert!(said.contains("finished jobs:"), "{said}");
            assert!(said.contains(REFUSED.trim_end_matches('Z')), "{said}");
        }
        // An unread reading neither files nor clears.
        state.lock().unwrap().claims = json!({"projection": {"through": 400}});
        assert!(
            handler
                .invoke(&args, &ctx("2026-12-15T00:40:00Z"))
                .await
                .is_err()
        );
        assert!(
            state.lock().unwrap().alarm.as_ref().unwrap()["metadata"]["recovered_at"].is_null()
        );
        // A drain within the bound holds the alarm open RECOVERED.
        state.lock().unwrap().claims = claims(Some("2026-12-15T00:50:00Z"), None, 0);
        handler
            .invoke(&args, &ctx("2026-12-15T00:55:00Z"))
            .await
            .unwrap();
        {
            let r = state.lock().unwrap();
            let alarm = r.alarm.as_ref().unwrap();
            assert_eq!(alarm["status"], "open");
            assert!(alarm["metadata"]["recovered_at"].is_string(), "{alarm}");
        }
        // A pass that then stops relapses the same alarm, as a new episode.
        handler
            .invoke(&args, &ctx("2026-12-15T04:00:00Z"))
            .await
            .unwrap();
        {
            let r = state.lock().unwrap();
            assert_eq!(r.filed, 1);
            let alarm = r.alarm.as_ref().unwrap();
            assert!(alarm["metadata"]["recovered_at"].is_null(), "{alarm}");
            assert_eq!(alarm["metadata"]["claims_retention"]["state"], "stale");
            assert_eq!(alarm["metadata"][alarm_item::OCCURRENCES], 2);
        }
        server.abort();
    }
}
