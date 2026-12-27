//! Factory-health alarm for an old review on a head-bound pre-board
//! hold (design 3f6b579f slice 5). The existing unheld watch stops at
//! assignment and the agent-held watch covers `landed-review`. Age here
//! is how long the review obligation has waited since its ready flip.
//!
//! ONE ALARM PER STATION, AND IT FOLLOWS THE OLDEST WAIT (backlog
//! bffa790a, measured 2026-11-27T13:20Z). The first version raised with
//! no episode and never wrote a recovery, so its open alarm 3487fcce
//! went on naming car 6adbdd78 a day after that car closed, while
//! d9487292 had waited 6.8 days and was named nowhere, and it would
//! have stood urgent with every review under the bound. Now the episode
//! is the oldest car at its held head: a newer oldest is appended to
//! the open alarm and renames it (`car`, `head`, `step`, `detail`), and
//! a reading with no wait past the bound holds the alarm open RECOVERED
//! for the rule's window (`common::hold`, backlog f4b0ad41), out of the
//! pull, withdrawn when the window passes with no relapse.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use boss_dispatcher::rules::expr::Value;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext, arg, arg_string};
use boss_jobs::{car, car_release, channels::InputChannel};
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Map, Value as Json, json};

use super::alarm_item::{self, Occurrence, Recovery};
use super::common::{
    api_client, get_json, hold_window, jobs_where_slim, open_jobs_of_kind, owner_for_filing,
    rows_or_refuse, with_lane,
};
use super::jobs_changes_return_the_build::{read_job, text};
use super::jobs_release_on_review::held_review;

const HANDLER: &str = "jobs.held_review_age_watch";
const STATION_KEY: &str = "held_review_backlog_station";
const QUEUE_AGE: &str = "/api/jobs/queue-age";

fn parse_time(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

#[derive(Debug)]
struct WaitingReview<'a> {
    packet: &'a Json,
    car: &'a str,
    step: &'a str,
    status: &'a str,
    head: &'a str,
    reviewer: Option<&'a str>,
    since: DateTime<Utc>,
}

fn eligible_review(packet: &Json) -> Option<(&Json, &str)> {
    if text(packet, "/partition") != "real" {
        return None;
    }
    let step = held_review(packet)?;
    let metadata = step.get("metadata")?;
    if car_release::review_reserved(metadata) {
        return None;
    }
    Some((step, car_release::hold_sha(packet)?))
}

fn waiting_reviews<'a>(
    packets: &'a [Json],
    candidates: Vec<(&'a Json, &'a Json, &'a str)>,
    lens: &Json,
    now: DateTime<Utc>,
    bound: TimeDelta,
) -> Result<Vec<WaitingReview<'a>>, HandlerError> {
    let rows: Vec<Json> = rows_or_refuse(lens, QUEUE_AGE).map_err(HandlerError::Downstream)?;
    if lens.get("total").and_then(Json::as_u64) != Some(rows.len() as u64) {
        return Err(HandlerError::Downstream(format!(
            "{QUEUE_AGE} total does not match the rows returned ({} rows, {} open cars)",
            rows.len(),
            packets.len(),
        )));
    }
    let by_step: BTreeMap<_, _> = rows
        .iter()
        .map(|row| (text(row, "/step_id"), row))
        .collect();
    if by_step.len() != rows.len() {
        return Err(HandlerError::Downstream(format!(
            "{QUEUE_AGE} repeated a step id"
        )));
    }
    let mut waiting = Vec::new();
    for (packet, step, head) in candidates {
        let car = text(packet, "/id");
        let step_id = text(step, "/id");
        let status = text(step, "/status");
        let age = by_step.get(step_id).filter(|row| {
            !step_id.is_empty()
                && !car.is_empty()
                && text(row, "/job_id") == car
                && text(row, "/job_kind") == "ship-a-change"
                && text(row, "/spec_slug") == car::REVIEW_SLUG
                && text(row, "/status") == status
                && text(row, "/partition") == "real"
                && row.get("exact") == Some(&Json::Bool(true))
        });
        let since = age
            .and_then(|row| parse_time(text(row, "/since")))
            .ok_or_else(|| {
                HandlerError::Downstream(format!(
                    "{QUEUE_AGE} did not date held car {car} review {step_id} at the same status"
                ))
            })?;
        if now - since > bound {
            waiting.push(WaitingReview {
                packet,
                car,
                step: step_id,
                status,
                head,
                reviewer: car_release::reviewer_of_record(packet),
                since,
            });
        }
    }
    waiting.sort_unstable_by_key(|row| (row.since, row.step));
    Ok(waiting)
}

/// A decision on this car at this held head leaves the review queue.
/// Repairs and releasing an already-reviewed car have their own paths.
/// Whose decision still stands is the dispatch door's own predicate, so a
/// freed RELEASE counts here as it is admitted there (backlog 1f3f000d).
/// The reading is shared with the review nominator (backlog bf4fb1bd).
fn has_verdict(wait: &WaitingReview<'_>, run: &Json) -> bool {
    car_release::decided_at(wait.packet, run, wait.head)
}

/// The episode a wait names: one car at one held head. A newer oldest
/// car, or the same car held again at a new head, is a new occurrence.
fn episode(wait: &WaitingReview<'_>) -> String {
    format!("{}@{}", wait.car, wait.head)
}

pub struct JobsHeldReviewAgeWatch {
    client: boss_core::machine_token::Client,
    jobs_base: String,
    owner: Arc<dyn boss_core::platform_owner::PlatformOwner>,
}

impl JobsHeldReviewAgeWatch {
    pub fn new(
        jobs_base: impl Into<String>,
        owner: Arc<dyn boss_core::platform_owner::PlatformOwner>,
    ) -> Arc<Self> {
        Arc::new(Self {
            client: api_client(),
            jobs_base: jobs_base.into(),
            owner,
        })
    }

    /// The oldest wait past the bound whose reviewer has not answered
    /// this car at this head, if any.
    async fn oldest_unanswered<'a>(
        &self,
        base: &str,
        waiting: Vec<WaitingReview<'a>>,
    ) -> Result<Option<WaitingReview<'a>>, HandlerError> {
        for wait in waiting {
            if let Some(id) = wait.reviewer {
                let run = read_job(&self.client, base, id)
                    .await?
                    .filter(|run| text(run, "/id") == id && text(run, "/kind") == "agent-run")
                    .ok_or_else(|| {
                        HandlerError::Downstream(format!(
                            "reviewer run {id} for held car {} was unreadable",
                            wait.car,
                        ))
                    })?;
                if has_verdict(&wait, &run) {
                    continue;
                }
            }
            return Ok(Some(wait));
        }
        Ok(None)
    }
}

#[async_trait]
impl Handler for JobsHeldReviewAgeWatch {
    fn name(&self) -> &'static str {
        HANDLER
    }

    async fn invoke(
        &self,
        args: &[(String, Value)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let station = arg_string(args, "station")?;
        if station.trim().is_empty() {
            return Err(HandlerError::Permanent(
                "station must name the alarm's seat".into(),
            ));
        }
        let bound = match arg(args, "age_hours") {
            Some(Value::Int(hours)) if *hours > 0 => TimeDelta::try_hours(*hours),
            _ => None,
        }
        .ok_or_else(|| {
            HandlerError::Permanent("age_hours must be a positive whole number of hours".into())
        })?;
        let window = hold_window(args).map_err(HandlerError::Permanent)?;
        let now = parse_time(text(&ctx.event_payload, "/_at")).ok_or_else(|| {
            HandlerError::Permanent(format!("{HANDLER} needs the sub-day firing's _at"))
        })?;
        let rule = &ctx.rule_name;
        let base = self.jobs_base.trim_end_matches('/');
        let packets = open_jobs_of_kind(&self.client, base, "ship-a-change", rule).await?;
        let candidates: Vec<_> = packets
            .iter()
            .filter_map(|packet| eligible_review(packet).map(|(step, head)| (packet, step, head)))
            .collect();
        let held = candidates.len();
        let oldest = if candidates.is_empty() {
            None
        } else {
            let lens = get_json(&self.client, &format!("{base}{QUEUE_AGE}"), rule).await?;
            let waiting = waiting_reviews(&packets, candidates, &lens, now, bound)?;
            self.oldest_unanswered(base, waiting).await?
        };
        let alarms = jobs_where_slim(
            &self.client,
            base,
            &format!("kind=backlog-item&status=open&metadata_has={STATION_KEY}"),
            rule,
        )
        .await?;
        let open = alarm_item::open_item(&alarms, STATION_KEY, station);
        let Some(wait) = oldest else {
            // A board with no open car at all is no reading of clear: a
            // denied or narrowed read answers zero rows too, and the
            // factory has never stood empty (rule 21 class 2).
            if packets.is_empty() {
                tracing::info!(
                    rule,
                    "{HANDLER}: the open car board read empty; no recovery judged"
                );
                return Ok(());
            }
            let Some(alarm) = open else {
                return Ok(());
            };
            let evidence = format!(
                "At {now}, no pre-board review on a head-bound held car had waited past the \
                 {bound} second bound unanswered: {held} held review(s) read on {cars} open \
                 car(s).",
                now = now.to_rfc3339(),
                bound = bound.num_seconds(),
                cars = packets.len(),
            );
            return Recovery {
                client: &self.client,
                base,
                handler: HANDLER,
                key: STATION_KEY,
                rule,
            }
            .note(alarm, &evidence, now, window)
            .await;
        };
        let age = (now - wait.since).num_seconds();
        let detail = format!(
            "At {}, the oldest outstanding pre-board review is on car {} at held head {}: it \
             had waited {} seconds from its recorded ready flip. Its review step is {}. Bound \
             is {} seconds.",
            now.to_rfc3339(),
            wait.car,
            wait.head,
            age,
            wait.status,
            bound.num_seconds(),
        );
        let occurrence = Occurrence::new(now.to_rfc3339(), &detail).in_episode(episode(&wait));
        let named = json!({
            "car": wait.car,
            "step": wait.step,
            "head": wait.head,
            "review_status": wait.status,
            "ready_since": wait.since.to_rfc3339(),
        });
        // What the open alarm names is kept current; the reading of an
        // age is written only with a new episode, so an hourly tick
        // over one long wait writes nothing.
        let mut refresh: Map<String, Json> = named.as_object().cloned().unwrap_or_default();
        if open.is_some_and(|item| alarm_item::is_new_occurrence(item, &occurrence)) {
            refresh.insert("age_seconds".into(), json!(age));
            refresh.insert("bound_seconds".into(), json!(bound.num_seconds()));
            refresh.insert("detail".into(), json!(detail));
        }
        let mut metadata = json!({
            "area": "dispatcher",
            "scope": "held-review-backlog-age",
            STATION_KEY: station,
            "age_seconds": age,
            "bound_seconds": bound.num_seconds(),
            "detail": detail,
        });
        if let (Some(m), Json::Object(named)) = (metadata.as_object_mut(), named) {
            m.extend(named);
        }
        // The title names no car: the car moves with the episode, and
        // the metadata door that renames it cannot rewrite a title.
        let body = json!({
            "kind": "backlog-item",
            "title": "HELD REVIEW BACKLOG: the oldest pre-board review is past its age bound",
            "subject": {"subject_kind": "custom", "id": station},
            "owner_id": owner_for_filing(self.owner.as_ref(), rule).await,
            "priority": "critical",
            "status": "open",
            "tags": [],
            "metadata": with_lane(metadata, InputChannel::Telemetry),
        });
        alarm_item::raise(&self.client, base, open, body, &occurrence, refresh, rule).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::common::RECOVERED_AT;
    use super::super::listing_stub;
    use super::*;

    const NOW: &str = "2026-11-25T09:00:00Z";
    const OPEN: &str = "/api/jobs?kind=ship-a-change&status=open";
    const ALARMS: &str =
        "/api/jobs?kind=backlog-item&status=open&metadata_has=held_review_backlog_station";

    fn packet(id: &str, status: &str, metadata: Json) -> Json {
        json!({"id":id, "kind":"ship-a-change", "status":"open", "partition":"real",
            "steps":[{"id":format!("{id}-review"), "spec_slug":"review", "status":status,
                "metadata":metadata}]})
    }

    fn age(id: &str, status: &str, since: &str) -> Json {
        json!({"step_id":format!("{id}-review"), "job_id":id, "job_kind":"ship-a-change",
            "spec_slug":"review", "status":status, "partition":"real", "since":since,
            "exact":true})
    }

    fn listing(rows: Vec<Json>) -> Json {
        json!({"data":rows, "total":rows.len()})
    }

    fn ctx() -> InvocationContext {
        InvocationContext {
            event_timestamp: None,
            rule_name: "an-old-held-review-backlog-is-alarmed".into(),
            triggering_event_id: format!("clock-tick:{NOW}"),
            triggering_topic: "clock.tick".into(),
            event_payload: json!({"_at": NOW}),
        }
    }

    fn args() -> Vec<(String, Value)> {
        vec![
            ("station".into(), Value::String("algedonic".into())),
            ("age_hours".into(), Value::Int(24)),
        ]
    }

    fn handler(stub: &listing_stub::Stub) -> Arc<JobsHeldReviewAgeWatch> {
        JobsHeldReviewAgeWatch::new(
            stub.base.clone(),
            Arc::new(boss_core::platform_owner::Fixed("emp-owner".into())),
        )
    }

    #[tokio::test]
    async fn files_only_the_oldest_waiting_review_and_skips_a_current_verdict_and_manual_stop() {
        let stub = listing_stub::serve(vec![
            (OPEN, listing(vec![
                packet("newer", "ready", json!({"hold":true,"hold_sha":"newer-h"})),
                packet("stop", "ready", json!({"hold":true,"hold_sha":"stop-h","operator_stop":true})),
                packet("old", "active", json!({"hold":true,"hold_sha":"old-h","agent_run":"old-run"})),
                packet("changes", "ready", json!({"hold":true,"hold_sha":"changes-h","released":{"from_run":"changes-run"}})),
            ])),
            (QUEUE_AGE, listing(vec![
                age("newer", "ready", "2026-11-24T06:00:00Z"),
                age("old", "active", "2026-11-23T06:00:00Z"),
                age("changes", "ready", "2026-11-22T00:00:00Z"),
            ])),
            ("/api/jobs/old-run", json!({"id":"old-run","kind":"agent-run","metadata":{
                "review":{"car":"old","reviewed_sha":"older-head","verdict":"changes"}
            }})),
            ("/api/jobs/changes-run", json!({"id":"changes-run","kind":"agent-run","metadata":{
                "review":{"car":"changes","reviewed_sha":"changes-h","verdict":"changes"}
            }})),
            (ALARMS, listing(vec![])),
        ]).await;
        handler(&stub).invoke(&args(), &ctx()).await.unwrap();
        let sent = stub.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, "POST /api/jobs");
        let metadata = &sent[0].1["metadata"];
        assert_eq!(metadata["car"], "old");
        assert_eq!(metadata["review_status"], "active");
        assert_eq!(metadata["head"], "old-h");
        assert_eq!(metadata["age_seconds"], 51 * 3600);
        assert_eq!(metadata[STATION_KEY], "algedonic");
        assert_eq!(metadata["input_channel"], "telemetry/monitoring");
    }

    /// A FREED RELEASE WAITS FOR A REVIEWER (backlog 1f3f000d): `boss
    /// dispatch` admits its fresh review, so this watch counts it. A
    /// RELEASE whose run the step still names, and a freed CHANGES, have
    /// left the review queue: what is owed there is a release or a repair.
    #[tokio::test]
    async fn a_freed_release_is_counted_as_a_review_still_waiting() {
        let reviewed = |run: &str, car: &str, verdict: &str| {
            json!({"id":run, "kind":"agent-run", "metadata":{
                "review":{"car":car, "reviewed_sha":"h", "verdict":verdict}}})
        };
        let stub = listing_stub::serve(vec![
            (OPEN, listing(vec![
                packet("named", "active", json!({"hold":true,"hold_sha":"h","agent_run":"named-run"})),
                packet("changes", "ready", json!({"hold":true,"hold_sha":"h","released":{"from_run":"changes-run"}})),
                packet("freed", "ready", json!({"hold":true,"hold_sha":"h","agent_run":null,"released":{"from_run":"freed-run"}})),
            ])),
            (QUEUE_AGE, listing(vec![
                age("named", "active", "2026-11-21T06:00:00Z"),
                age("changes", "ready", "2026-11-22T06:00:00Z"),
                age("freed", "ready", "2026-11-23T06:00:00Z"),
            ])),
            ("/api/jobs/named-run", reviewed("named-run", "named", "release")),
            ("/api/jobs/changes-run", reviewed("changes-run", "changes", "changes")),
            ("/api/jobs/freed-run", reviewed("freed-run", "freed", "release")),
            (ALARMS, listing(vec![])),
        ]).await;
        handler(&stub).invoke(&args(), &ctx()).await.unwrap();
        let sent = stub.sent();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].1["metadata"]["car"], "freed");
    }

    /// A car held again after its release waits for a fresh review, so its
    /// wait has an age (backlog 8493ca22). `named` in the test above is the
    /// same car before any release was given, and is not counted.
    #[tokio::test]
    async fn a_car_held_again_after_its_release_is_counted_as_waiting() {
        let stub = listing_stub::serve(vec![
            (
                OPEN,
                listing(vec![packet(
                    "reheld",
                    "ready",
                    json!({
                "hold": true, "hold_sha": "h", "agent_run": "gave-it",
                "release": {"sha": "h", "review": "gave-it"}}),
                )]),
            ),
            (
                QUEUE_AGE,
                listing(vec![age("reheld", "ready", "2026-11-23T06:00:00Z")]),
            ),
            (
                "/api/jobs/gave-it",
                json!({"id": "gave-it", "kind": "agent-run", "metadata": {
                "review": {"car": "reheld", "reviewed_sha": "h", "verdict": "release"}}}),
            ),
            (ALARMS, listing(vec![])),
        ])
        .await;
        handler(&stub).invoke(&args(), &ctx()).await.unwrap();
        let sent = stub.sent();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].1["metadata"]["car"], "reheld");
    }

    #[tokio::test]
    async fn missing_exact_age_refuses_and_a_complete_read_with_an_open_alarm_does_not_write() {
        let board = || {
            listing(vec![packet(
                "old",
                "active",
                json!({"hold":true,"hold_sha":"head"}),
            )])
        };
        let inexact = listing(vec![{
            let mut row = age("old", "active", "2026-11-22T00:00:00Z");
            row["exact"] = json!(false);
            row
        }]);
        let stub = listing_stub::serve(vec![(OPEN, board()), (QUEUE_AGE, inexact)]).await;
        assert!(matches!(
            handler(&stub).invoke(&args(), &ctx()).await,
            Err(HandlerError::Downstream(_))
        ));
        assert!(stub.sent().is_empty());
        // The open alarm already names this car at this head: the same
        // episode, still holding, writes nothing on the next tick.
        let stub = listing_stub::serve(vec![
            (OPEN, board()),
            (
                QUEUE_AGE,
                listing(vec![age("old", "active", "2026-11-22T00:00:00Z")]),
            ),
            (
                ALARMS,
                listing(vec![open_alarm(json!({"car":"old", "step":"old-review",
                    "head":"head", "review_status":"active",
                    "ready_since":"2026-11-22T00:00:00+00:00",
                    "last_episode":"old@head", "occurrences":1}))]),
            ),
        ])
        .await;
        handler(&stub).invoke(&args(), &ctx()).await.unwrap();
        assert!(stub.sent().is_empty());
    }

    /// The open alarm for the station, as the slim listing and the
    /// whole read both answer it: urgent, its triage ready.
    fn open_alarm(extra: Json) -> Json {
        let mut metadata = json!({STATION_KEY: "algedonic", "scope": "held-review-backlog-age"});
        if let (Some(m), Json::Object(extra)) = (metadata.as_object_mut(), extra) {
            m.extend(extra);
        }
        json!({"id":"already-open", "status":"open", "priority":"urgent",
            "metadata":metadata,
            "steps":[{"id":"alarm-triage", "spec_slug":"triage", "status":"ready"}]})
    }

    /// Measured 2026-11-27 (backlog bffa790a): alarm 3487fcce still
    /// named car 6adbdd78 a day after that car closed, while d9487292
    /// had waited 6.8 days and was named nowhere. A newer oldest wait is
    /// a new episode: appended to the open alarm, which then names it.
    #[tokio::test]
    async fn a_newer_oldest_car_is_appended_to_the_open_alarm_and_renames_it() {
        let stub = listing_stub::serve(vec![
            (
                OPEN,
                listing(vec![packet(
                    "next",
                    "active",
                    json!({"hold":true,"hold_sha":"next-h"}),
                )]),
            ),
            (
                QUEUE_AGE,
                listing(vec![age("next", "active", "2026-11-20T18:14:00Z")]),
            ),
            (
                ALARMS,
                listing(vec![open_alarm(json!({"car":"gone", "step":"gone-review",
                    "head":"gone-h", "review_status":"active",
                    "ready_since":"2026-11-22T00:00:00+00:00", "occurrences":1}))]),
            ),
        ])
        .await;
        handler(&stub).invoke(&args(), &ctx()).await.unwrap();
        let sent = stub.sent();
        assert_eq!(sent.len(), 1, "one merge onto the open alarm: {sent:?}");
        assert_eq!(sent[0].0, "PATCH /api/jobs/already-open/metadata");
        let merge = &sent[0].1;
        assert_eq!(merge["car"], "next");
        assert_eq!(merge["head"], "next-h");
        assert_eq!(merge["step"], "next-review");
        assert_eq!(merge["ready_since"], "2026-11-20T18:14:00+00:00");
        assert_eq!(merge["last_episode"], "next@next-h");
        assert_eq!(merge["occurrences"], 2);
        assert!(
            merge["detail"].as_str().is_some_and(|d| d.contains("next")),
            "the detail names the new car: {merge}"
        );
    }

    /// The other half of bffa790a: with every held review under the
    /// bound, the urgent alarm stood anyway. A clear reading now holds
    /// it open RECOVERED for the window (f4b0ad41) and lowers it out of
    /// the pull, as every alarm on the shared hold does.
    #[tokio::test]
    async fn no_wait_past_the_bound_holds_the_open_alarm_recovered() {
        let stub = listing_stub::serve(vec![
            (
                OPEN,
                listing(vec![packet(
                    "fresh",
                    "ready",
                    json!({"hold":true,"hold_sha":"fresh-h"}),
                )]),
            ),
            (
                QUEUE_AGE,
                listing(vec![age("fresh", "ready", "2026-11-25T06:00:00Z")]),
            ),
            (ALARMS, listing(vec![open_alarm(json!({"car":"gone"}))])),
            ("/api/jobs/already-open", open_alarm(json!({"car":"gone"}))),
        ])
        .await;
        handler(&stub).invoke(&args(), &ctx()).await.unwrap();
        let sent = stub.sent();
        assert_eq!(sent.len(), 2, "the note, then the priority: {sent:?}");
        assert_eq!(sent[0].0, "PATCH /api/jobs/already-open/metadata");
        assert_eq!(sent[0].1[RECOVERED_AT], "2026-11-25T09:00:00+00:00");
        assert_eq!(sent[0].1["recovered_by"], HANDLER);
        assert_eq!(sent[0].1["held_days"], 7);
        assert_eq!(sent[1].0, "PUT /api/jobs/already-open/priority");
        assert_eq!(sent[1].1["priority"], 100);
    }

    /// An alarm already told it recovered, inside its window, is not
    /// told again; and an empty board is no reading of clear at all
    /// (a denied read answers zero rows), so it recovers nothing.
    #[tokio::test]
    async fn a_told_alarm_and_an_empty_board_write_nothing() {
        let told = || {
            let mut alarm = open_alarm(json!({"car":"gone", "held_days":7,
                RECOVERED_AT:"2026-11-25T01:00:00+00:00", "recovered_by":HANDLER,
                "recovery":"RECOVERED — held"}));
            alarm["priority"] = json!("scheduled");
            alarm
        };
        let stub = listing_stub::serve(vec![
            (OPEN, listing(vec![])),
            (ALARMS, listing(vec![open_alarm(json!({"car":"gone"}))])),
            ("/api/jobs/already-open", open_alarm(json!({"car":"gone"}))),
        ])
        .await;
        handler(&stub).invoke(&args(), &ctx()).await.unwrap();
        assert!(stub.sent().is_empty(), "empty board: {:?}", stub.sent());
        let stub = listing_stub::serve(vec![
            (
                OPEN,
                listing(vec![packet(
                    "fresh",
                    "ready",
                    json!({"hold":true,"hold_sha":"fresh-h"}),
                )]),
            ),
            (
                QUEUE_AGE,
                listing(vec![age("fresh", "ready", "2026-11-25T06:00:00Z")]),
            ),
            (ALARMS, listing(vec![told()])),
            ("/api/jobs/already-open", told()),
        ])
        .await;
        handler(&stub).invoke(&args(), &ctx()).await.unwrap();
        assert!(stub.sent().is_empty(), "told alarm: {:?}", stub.sent());
    }
}
