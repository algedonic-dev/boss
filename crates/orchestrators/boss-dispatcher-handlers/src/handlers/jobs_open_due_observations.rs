//! `jobs.open_due_observations` — a backlog item whose change is live and
//! which owes a reading over time stands ready when that window has ended,
//! and not before (design 236e5c94, backlog c1203e84).
//!
//! TWO RULES, ONE JUDGEMENT ([`boss_jobs::required_observation::writes`]).
//! The completion of a `build` that ends `observe` writes the window on the
//! item, so its page and every listing say what it waits for and until
//! when. A clock rule then reads the items carrying a window and, once the
//! tick has passed the end, writes the one key `observe` reads; the jobs
//! API re-evaluates the packet in the same write, and the step stands ready
//! at the item's own priority.
//!
//! THE BUILD STEP IS THE EVIDENCE. Every pass derives the window again from
//! the completed `build`, which nobody can edit, so a restart, a repeated
//! tick or a changed copy on the item keeps the same start and the same
//! end. A window that does not read opens nothing: the item stays pending,
//! the firing names it, and the others are still judged.

use std::sync::Arc;

use async_trait::async_trait;
use boss_core::partition::Partition;
use boss_dispatcher::rules::expr::Value as ExprValue;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext};
use boss_jobs::required_observation::{BUILD_SLUG, DISPOSITION, KEY, OBSERVE_SLUG, OPEN, writes};
use chrono::{DateTime, Utc};
use serde_json::Value;

use super::common::{Judged, api_client, get_row, jobs_where, merge_while_unchanged};
use super::jobs_complete_linked_step::step_by_slug;

/// The handler's registered name.
pub const HANDLER: &str = "jobs.open_due_observations";
/// The instant a sub-day tick fired.
const TICK_AT: &str = "_at";

pub struct JobsOpenDueObservations {
    client: boss_core::machine_token::Client,
    jobs_base: String,
}

impl JobsOpenDueObservations {
    pub fn new(jobs_base: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            client: api_client(),
            jobs_base: jobs_base.into(),
        })
    }

    fn base(&self) -> &str {
        self.jobs_base.trim_end_matches('/')
    }

    /// Judge one item; `true` when this call wrote to it.
    async fn judge(
        &self,
        item: &Value,
        now: DateTime<Utc>,
        rule: &str,
    ) -> Result<bool, HandlerError> {
        let waiting = step_by_slug(item, OBSERVE_SLUG).is_some_and(|s| s["status"] == "pending");
        let Some(build) = step_by_slug(item, BUILD_SLUG)
            .filter(|s| s["status"] == "completed" && s["metadata"]["disposition"] == DISPOSITION)
            .filter(|_| waiting && item["status"] == "open")
        else {
            return Ok(false);
        };
        let Some(Value::Object(patch)) =
            writes(&item["metadata"], &build["metadata"], now).map_err(HandlerError::Downstream)?
        else {
            return Ok(false);
        };
        // Written only on the keys as read: another writer's change is
        // judged again on the next tick.
        let wrote =
            merge_while_unchanged(&self.client, self.base(), item, &[KEY, OPEN], patch, rule)
                .await?;
        Ok(matches!(wrote, Judged::Written))
    }
}

#[async_trait]
impl Handler for JobsOpenDueObservations {
    fn name(&self) -> &'static str {
        HANDLER
    }

    async fn invoke(
        &self,
        _args: &[(String, ExprValue)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let payload = &ctx.event_payload;
        // A reading is of the real system; a simulated hour is not its clock.
        if !Partition::from_event_payload(payload).is_real() {
            return Ok(());
        }
        let rule = ctx.rule_name.as_str();
        if ctx.triggering_topic.starts_with("step.done.") {
            let Some(id) = payload["job_id"].as_str().filter(|id| !id.is_empty()) else {
                return Ok(());
            };
            let url = format!("{}/api/jobs/{id}", self.base());
            let item = get_row(&self.client, &url, rule).await?;
            // The event only shows the window; the clock rule opens it.
            let shown_at = DateTime::<Utc>::MIN_UTC;
            return self.judge(&item, shown_at, rule).await.map(|_| ());
        }
        let now = payload[TICK_AT]
            .as_str()
            .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
            .map(|t| t.with_timezone(&Utc))
            .ok_or_else(|| {
                HandlerError::Permanent(format!(
                    "the firing carries no `{TICK_AT}` — {HANDLER} needs a sub-day cadence"
                ))
            })?;
        let filter = format!("status=open&partition=real&metadata_has={KEY}");
        let items = jobs_where(&self.client, self.base(), &filter, rule).await?;
        let (mut wrote, mut errors) = (0usize, Vec::new());
        for item in &items {
            match self.judge(item, now, rule).await {
                Ok(done) => wrote += usize::from(done),
                Err(e) => errors.push(format!("item {}: {e}", item["id"])),
            }
        }
        tracing::info!(
            rule,
            read = items.len(),
            wrote,
            failed = errors.len(),
            "{HANDLER} pass done"
        );
        if errors.is_empty() {
            return Ok(());
        }
        Err(HandlerError::Downstream(format!(
            "{HANDLER}: {} item(s) not judged this pass: {}",
            errors.len(),
            errors.join(" | ")
        )))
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

    const LIST: &str = "/api/jobs?status=open&partition=real&metadata_has=observation&full=true&limit=500&offset=0";
    const DUE: &str = "2026-12-30T06:35:00+00:00";

    fn id(n: u128) -> String {
        uuid::Uuid::from_u128(n).to_string()
    }

    /// Item `n`: its change is live, and a day's reading started 12-29 06:35.
    fn item(n: u128) -> Value {
        json!({
            "id": id(n), "kind": "backlog-item", "status": "open",
            "metadata": { "observation": {
                "receipt": id(900), "started_at": "2026-12-29T06:35:00+00:00",
                "due_at": DUE, "step": "observe" } },
            "steps": [
                { "id": id(n + 100), "spec_slug": "build", "status": "completed", "metadata": {
                    "disposition": "observe", "observation_receipt": id(900),
                    "observation_started_at": "2026-12-29T06:35:00Z",
                    "observation_seconds": 86_400 } },
                { "id": id(n + 200), "spec_slug": "observe", "status": "pending", "metadata": {} },
            ],
        })
    }

    type Writes = Vec<(String, Value)>;

    async fn firing(
        items: Vec<Value>,
        topic: &str,
        payload: Value,
        door: StatusCode,
    ) -> (Result<(), HandlerError>, Writes) {
        let writes: Arc<Mutex<Writes>> = Arc::default();
        let log = writes.clone();
        let app = Router::new().fallback(move |method: Method, uri: Uri, body: Bytes| {
            let answer = if method != Method::GET {
                let sent = serde_json::from_slice(&body).unwrap_or(Value::Null);
                log.lock().unwrap().push((format!("{method} {uri}"), sent));
                (door, axum::Json(json!({}))).into_response()
            } else if uri == LIST {
                axum::Json(json!({ "total": items.len(), "data": items })).into_response()
            } else {
                match items
                    .iter()
                    .find(|i| uri.path().ends_with(i["id"].as_str().unwrap()))
                {
                    Some(item) => axum::Json(item.clone()).into_response(),
                    None => StatusCode::NOT_FOUND.into_response(),
                }
            };
            async move { answer }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let ctx = InvocationContext {
            rule_name: "r".into(),
            triggering_event_id: "e".into(),
            triggering_topic: topic.into(),
            event_payload: payload,
            event_timestamp: None,
        };
        let answer = JobsOpenDueObservations::new(base).invoke(&[], &ctx).await;
        let wrote = writes.lock().unwrap().clone();
        (answer, wrote)
    }

    async fn tick(items: Vec<Value>, at: &str) -> (Result<(), HandlerError>, Writes) {
        firing(items, "clock.tick", json!({ "_at": at }), StatusCode::OK).await
    }

    #[tokio::test]
    async fn the_step_is_opened_at_the_end_of_its_window_and_not_before() {
        let (answer, wrote) = tick(vec![item(1)], "2026-12-30T06:30:00Z").await;
        answer.expect("judged");
        assert_eq!(wrote, vec![], "five minutes early");

        let (answer, wrote) = tick(vec![item(1)], "2026-12-30T06:35:00Z").await;
        answer.expect("judged");
        assert_eq!(wrote.len(), 1, "{wrote:?}");
        assert_eq!(
            wrote[0].0,
            format!("POST /api/jobs/{}/metadata/conditional", id(1))
        );
        assert_eq!(wrote[0].1["patch"], json!({ "observation_open": true }));
        assert_eq!(wrote[0].1["expected"]["observation_open"]["present"], false);
        assert_eq!(
            wrote[0].1["expected"]["observation"]["value"]["due_at"],
            DUE
        );
    }

    /// The copy on the item is not the evidence. One moved to an earlier
    /// end is put right, and opens nothing.
    #[tokio::test]
    async fn a_changed_copy_of_the_window_is_put_right_from_the_build() {
        let mut moved = item(1);
        moved["metadata"]["observation"]["due_at"] = json!("2026-12-29T07:00:00+00:00");
        let (answer, wrote) = tick(vec![moved], "2026-12-29T12:00:00Z").await;
        answer.expect("judged");
        assert_eq!(wrote.len(), 1);
        assert_eq!(wrote[0].1["patch"]["observation"]["due_at"], DUE);
        assert!(wrote[0].1["patch"].get("observation_open").is_none());
    }

    #[tokio::test]
    async fn only_an_item_still_waiting_for_its_reading_is_written() {
        let late = "2027-01-05T00:00:00Z";
        for status in ["ready", "active", "completed", "skipped"] {
            let mut i = item(1);
            i["steps"][1]["status"] = json!(status);
            let (answer, wrote) = tick(vec![i], late).await;
            answer.expect(status);
            assert_eq!(wrote, vec![], "{status}");
        }
        let mut other = item(1);
        other["steps"][0]["metadata"]["disposition"] = json!("delivered");
        assert_eq!(tick(vec![other], late).await.1, vec![]);
    }

    #[tokio::test]
    async fn a_window_that_does_not_read_is_named_and_the_others_are_judged() {
        let mut bad = item(1);
        bad["steps"][0]["metadata"]["observation_seconds"] = json!("a day");
        let (answer, wrote) = tick(vec![bad, item(2)], "2026-12-30T07:00:00Z").await;
        let why = answer.expect_err("one was not judged").to_string();
        assert!(
            why.contains(&id(1)) && why.contains("observation_seconds"),
            "{why}"
        );
        assert_eq!(wrote.len(), 1, "{wrote:?}");
        assert!(wrote[0].0.contains(&id(2)));
    }

    /// The build's completion shows the window at once and never opens it,
    /// even one that has already ended: opening is the clock rule's.
    #[tokio::test]
    async fn the_builds_completion_shows_the_window() {
        let mut fresh = item(1);
        fresh["metadata"] = json!({});
        let done = json!({ "job_id": id(1) });
        let (answer, wrote) = firing(vec![fresh], "step.done.task", done, StatusCode::OK).await;
        answer.expect("judged");
        assert_eq!(wrote.len(), 1);
        assert_eq!(wrote[0].1["patch"]["observation"]["due_at"], DUE);
        assert!(wrote[0].1["patch"].get("observation_open").is_none());
    }

    #[tokio::test]
    async fn a_moved_item_waits_a_tick_and_a_failed_write_is_reported() {
        let at = json!({ "_at": "2026-12-30T07:00:00Z" });
        let (answer, _) = firing(
            vec![item(1)],
            "clock.tick",
            at.clone(),
            StatusCode::CONFLICT,
        )
        .await;
        answer.expect("the next tick reads it again");
        let (answer, _) = firing(
            vec![item(1)],
            "clock.tick",
            at,
            StatusCode::INTERNAL_SERVER_ERROR,
        )
        .await;
        assert!(answer.unwrap_err().to_string().contains("500"));
        let (answer, wrote) = tick(vec![item(1)], "not a time").await;
        assert!(answer.is_err() && wrote.is_empty());
    }

    /// The two shipped rules run this handler: one on the build's end, one
    /// on the clock.
    #[test]
    fn the_shipped_rules_run_it() {
        let rules = parse_raw_path(dispatcher_rules_dir())
            .expect("the shipped rules parse")
            .rules;
        let rule = |name: &str| {
            let r = rules.iter().find(|r| r.name == name).expect(name);
            assert_eq!(r.do_steps[0].handler, HANDLER, "{name}");
            r
        };
        assert!(
            rule("a-required-observation-shows-its-window")
                .schedule
                .is_none()
        );
        assert!(
            rule("a-required-observation-opens-when-its-window-ends")
                .schedule
                .is_some()
        );
    }
}
