//! A LOST RACE ON `reported` IS JUDGED BY THE RECORD (backlog 3b7f4f1e).
//!
//! `--report` puts the report on the run packet, ends `building` when
//! the run's own evidence ends it, and then completes `reported`. The
//! moment `reported` opens, `agent-run-lands-a-report-sent-before-green`
//! completes it too, from the report already on the packet, and the two
//! race. Measured 2026-12-01 on reviewer runs 026d891c and cc8d876e: the
//! rule won, the verb's PUT was answered 409 `step_changed`, and the
//! verb exited 1 over a run that landed with its words a quarter second
//! later (`reported` 02:22:47.670Z, `landed` .954Z). A caller gating on
//! the exit code read a delivered report as a failure.
//!
//! The refusal says only that the row moved. WHAT it moved to is on the
//! run, so the run is read again and the record decides: `reported` and
//! `landed` completed, holding the report this verb wrote. Nothing is
//! sent again, whatever the record says.

use std::time::Duration;

use anyhow::Result;
use serde_json::Value;

use crate::dispatch::{REPORTED_SLUG, Report, report_patch, run_terminal};

/// The terminal a delivered report lands its run on.
const LANDED_SLUG: &str = "landed";

/// How many times the run is read, and how far apart. `landed` is
/// completed by a second rule, off `reported`'s own event, so the first
/// read usually finds it open: the two measured lags were 0.25 s and
/// 0.28 s. Thirty seconds covers a dispatcher behind on its queue; it is
/// spent whole only by a run that did not land. Shorter under test.
const READS: u32 = 60;
const READ_EVERY: Duration = if cfg!(test) {
    Duration::from_millis(1)
} else {
    Duration::from_millis(500)
};

/// What the run's record says of the report this verb wrote.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Stands {
    /// `reported` and `landed` are completed with it; by whom.
    Landed { by: String },
    /// Nothing contradicts it and it has not landed yet: what is open.
    Open(String),
    /// The record says something else; no later read can unsay it.
    Otherwise(String),
}

/// Is the value the record holds the one this report wrote? A number is
/// compared as dollars to the micro, so its spelling on the way through
/// the store is not a difference. A `null` wrote DELETES the key at the
/// metadata door, so it holds while the key is absent (backlog fc6febfb).
fn holds(held: Option<&Value>, wrote: &Value) -> bool {
    match (held.and_then(Value::as_f64), wrote.as_f64()) {
        (Some(held), Some(wrote)) => (held - wrote).abs() < 1e-6,
        _ => held.unwrap_or(&Value::Null) == wrote,
    }
}

/// PURE: judge the run as read. The report is on the packet (every key
/// [`report_patch`] wrote still reads so) and, once `reported` is
/// completed, on the step: another actor's report under the same
/// terminal is not this one landing.
pub(crate) fn stands(run: &Value, report: &Report) -> Stands {
    let steps = crate::envelope::steps(run);
    let find = |slug: &str| {
        steps
            .iter()
            .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some(slug))
    };
    let status_of = |slug: &str| {
        find(slug)
            .and_then(|s| s.get("status"))
            .and_then(Value::as_str)
            .unwrap_or("missing")
    };
    let Some(reported) = find(REPORTED_SLUG) else {
        return Stands::Otherwise(format!("the run reads back with no `{REPORTED_SLUG}` step"));
    };
    let wrote = report_patch(report);
    if let Some((key, _)) = wrote
        .as_object()
        .into_iter()
        .flatten()
        .find(|(key, value)| !holds(run.pointer(&format!("/metadata/{key}")), value))
    {
        return Stands::Otherwise(format!(
            "the packet's `{key}` is no longer what this report wrote, so another report stands \
             on it"
        ));
    }
    let status = status_of(REPORTED_SLUG);
    let by = reported
        .get("completed_by")
        .and_then(Value::as_str)
        .unwrap_or("an unnamed actor");
    if status == "completed"
        && reported
            .pointer("/metadata/summary")
            .and_then(Value::as_str)
            != Some(report.summary.as_str())
    {
        return Stands::Otherwise(format!(
            "`{REPORTED_SLUG}` was completed by {by} with another summary than this report's"
        ));
    }
    match run_terminal(run) {
        Some(LANDED_SLUG) if status == "completed" => Stands::Landed { by: by.to_string() },
        Some(LANDED_SLUG) => Stands::Otherwise(format!(
            "the run reads `{LANDED_SLUG}` while its `{REPORTED_SLUG}` is {status}"
        )),
        Some(other) => Stands::Otherwise(format!(
            "the run ended `{other}`, not `{LANDED_SLUG}`; its `{REPORTED_SLUG}` is {status}"
        )),
        None => match run.get("status").and_then(Value::as_str) {
            Some("open") => Stands::Open(format!(
                "`{REPORTED_SLUG}` is {status} and `{LANDED_SLUG}` is {}",
                status_of(LANDED_SLUG)
            )),
            job => Stands::Otherwise(format!(
                "the run is {} and reached no terminal; its `{REPORTED_SLUG}` is {status}",
                job.unwrap_or("of no status")
            )),
        },
    }
}

/// The run as it stands once the record shows this report landed, after
/// `lost` — the refusal of this verb's own completion of `reported`.
/// Reads only. Any other refusal than the named race comes back as it
/// was, with no read; a record that says anything else, or cannot be
/// read, is an error naming what stands, with `lost` under it.
pub(crate) async fn settled<F, Fut>(
    api_at: &F,
    run_id: &str,
    report: &Report,
    lost: anyhow::Error,
) -> Result<Value>
where
    F: Fn(reqwest::Method, String, Option<Value>) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>>>,
{
    let short = &run_id[..8.min(run_id.len())];
    let refused = format!("completing `{REPORTED_SLUG}` on run {short}");
    if !crate::dispatch::lost_the_step_race(&lost) {
        return Err(lost.context(refused));
    }
    let mut open = String::new();
    for read in 0..READS {
        if read > 0 {
            tokio::time::sleep(READ_EVERY).await;
        }
        let run = match api_at(reqwest::Method::GET, format!("/api/jobs/{run_id}"), None).await {
            Ok(Some(run)) => run,
            Ok(None) => {
                return Err(lost.context(format!(
                    "{refused}: the write lost to another and the run read back with no body, so \
                     whether the report landed is unknown; nothing was sent again"
                )));
            }
            Err(e) => {
                return Err(lost.context(format!(
                    "{refused}: the write lost to another and the run could not be read back \
                     ({e:#}), so whether the report landed is unknown; nothing was sent again"
                )));
            }
        };
        match stands(&run, report) {
            Stands::Landed { by } => {
                eprintln!(
                    "boss dispatch: run {short} reported — `{REPORTED_SLUG}` was completed by {by} \
                     from this report while this write was in flight, and the run reads \
                     `{LANDED_SLUG}`"
                );
                return Ok(run);
            }
            Stands::Open(what) => open = what,
            Stands::Otherwise(what) => {
                return Err(lost.context(format!(
                    "{refused}: the write lost to another, and {what}; nothing was sent again"
                )));
            }
        }
    }
    Err(lost.context(format!(
        "{refused}: the write lost to another and the run has not landed after {READS} reads: \
         {open}; the report is on the packet and nothing was sent again"
    )))
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use axum::extract::{Path, State};
    use axum::http::StatusCode;
    use axum::response::{IntoResponse, Response};
    use axum::routing::{get, patch, post, put};
    use axum::{Json, Router};
    use serde_json::{Value, json};

    use crate::dispatch::{Report, Tokens, report_at};

    /// The run the record shows: `--report` PUT refused, the rule's
    /// `reported` at 02:22:47.670Z and `landed` at .954Z, 2026-12-01.
    const RUN: &str = "026d891c-6848-4c1b-9d49-635c9ca0a5c3";
    const CAR: &str = "511b3be0-0530-45be-bfbc-8524a3f8ab40";
    const LOGIN: &str = "claude@algedonic.dev";
    const RULE: &str = "automation:rule:agent-run-lands-a-report-sent-before-green";
    const WORDS: &str = "Re-review of 511b3be0 at 72a3aaea: CHANGES recorded";

    fn handback() -> Report {
        Report {
            summary: WORDS.into(),
            spend_usd: Some(4.2),
            meter: crate::dispatch::ReportMeter::Unavailable(None),
            tokens: Some(Tokens::Total(51_234)),
        }
    }

    /// The report meets a run whose `building` it ends itself (a
    /// reviewer with its verdict recorded) or one its gate's green
    /// already ended (a builder): one completion, one race.
    fn run(profile: &str) -> Value {
        let building = match profile {
            "reviewer" => json!({ "status": "active", "metadata": {} }),
            _ => json!({ "status": "completed", "metadata": { "result": "gated" } }),
        };
        let step = |slug: &str, kind: &str, status: &str| {
            json!({ "id": format!("run-{slug}"), "spec_slug": slug, "kind": kind,
                    "status": status, "metadata": {} })
        };
        let mut steps = vec![
            step("claimed", "trigger", "completed"),
            step("briefed", "task", "completed"),
            step("building", "task", "active"),
            step(
                "reported",
                "task",
                if profile == "reviewer" {
                    "pending"
                } else {
                    "ready"
                },
            ),
            step("landed", "outcome", "pending"),
            step("unreported", "outcome", "pending"),
            step("refused", "outcome", "pending"),
        ];
        merge(&mut steps[2], &building);
        json!({
            "id": RUN, "kind": "agent-run", "status": "open",
            "metadata": {
                "packet": CAR, "step": "review", "agent": LOGIN, "profile": profile,
                "model": "opus-5[1m]", "budget_usd": 5, "effort": "high",
                "opened_at": "2026-12-01T02:17:44Z",
                "review": { "car": CAR, "verdict": "changes", "reviewed_sha": "a".repeat(40),
                            "at": "2026-12-01T02:22:00Z" },
            },
            "steps": steps,
        })
    }

    /// As the metadata doors merge: a key sent as `null` is deleted.
    fn merge(into: &mut Value, body: &Value) {
        let into = into.as_object_mut().expect("an object");
        for (k, v) in body.as_object().expect("an object") {
            match v {
                Value::Null => into.remove(k),
                v => into.insert(k.clone(), v.clone()),
            };
        }
    }

    fn step<'a>(run: &'a mut Value, slug: &str) -> &'a mut Value {
        run["steps"]
            .as_array_mut()
            .expect("steps")
            .iter_mut()
            .find(|s| s["spec_slug"] == slug || s["id"] == slug)
            .unwrap_or_else(|| panic!("the run has a `{slug}` step"))
    }

    /// What another writer did to the run before a read of it.
    type Act = fn(&mut Value);
    fn nothing(_: &mut Value) {}
    fn the_rules_fields(run: &mut Value) {
        let words = run["metadata"]["report"].clone();
        let fields = json!({ "summary": words, "handback": "recorded" });
        merge(&mut step(run, "reported")["metadata"], &fields);
    }
    fn the_rules_reported(run: &mut Value) {
        the_rules_fields(run);
        merge(
            step(run, "reported"),
            &json!({ "status": "completed", "completed_by": RULE }),
        );
    }
    fn landed(run: &mut Value) {
        the_rules_reported(run);
        step(run, "landed")["status"] = json!("completed");
        run["status"] = json!("closed");
    }
    fn landed_in_anothers_words(run: &mut Value) {
        landed(run);
        merge(
            step(run, "reported"),
            &json!({ "completed_by": "agent-codex", "metadata": { "summary": "not this one" } }),
        );
    }
    fn reported_in_anothers_words(run: &mut Value) {
        landed_in_anothers_words(run);
        step(run, "landed")["status"] = json!("ready");
        run["status"] = json!("open");
    }
    fn anothers_packet_report(run: &mut Value) {
        landed(run);
        run["metadata"]["report"] = json!("not this one");
    }
    fn anothers_count(run: &mut Value) {
        landed(run);
        run["metadata"]["tokens"] = json!(7);
    }
    fn its_count_cleared(run: &mut Value) {
        landed(run);
        merge(&mut run["metadata"], &json!({ "tokens": null }));
    }
    fn anothers_reason(run: &mut Value) {
        landed(run);
        run["metadata"]["unmetered_reason"] = json!("another report could not count");
    }
    fn anothers_spend(run: &mut Value) {
        landed(run);
        run["metadata"]["spend_usd"] = json!(4.21);
    }
    fn landed_over_an_open_reported(run: &mut Value) {
        landed(run);
        step(run, "reported")["status"] = json!("active");
    }
    fn unreported(run: &mut Value) {
        the_rules_reported(run);
        step(run, "unreported")["status"] = json!("completed");
        run["status"] = json!("closed");
    }
    fn refused(run: &mut Value) {
        step(run, "refused")["status"] = json!("completed");
        run["status"] = json!("closed");
    }
    fn cancelled(run: &mut Value) {
        run["status"] = json!("cancelled");
    }
    fn no_steps(run: &mut Value) {
        run["steps"] = json!([]);
    }
    /// The read itself is refused.
    fn unreadable(run: &mut Value) {
        run["unreadable"] = json!(true);
    }

    struct Held {
        run: Value,
        /// Applied one per read once the PUT is refused; the last stays.
        acts: VecDeque<Act>,
        answer: (u16, Value),
        raced: bool,
        reads_after: usize,
        calls: Vec<String>,
    }
    type Doors = Arc<Mutex<Held>>;

    async fn doors(run: Value, answer: (u16, Value), acts: &[Act]) -> (String, Doors) {
        let held: Doors = Arc::new(Mutex::new(Held {
            run,
            acts: acts.iter().copied().collect(),
            answer,
            raced: false,
            reads_after: 0,
            calls: Vec::new(),
        }));
        async fn read(State(h): State<Doors>) -> Response {
            let mut h = h.lock().unwrap();
            if h.raced {
                h.reads_after += 1;
                if let Some(act) = h.acts.pop_front() {
                    act(&mut h.run);
                }
            }
            if h.run.get("unreadable").is_some() {
                return (StatusCode::FORBIDDEN, "no read for you").into_response();
            }
            Json(h.run.clone()).into_response()
        }
        async fn packet(State(h): State<Doors>, Json(b): Json<Value>) -> StatusCode {
            let mut h = h.lock().unwrap();
            merge(&mut h.run["metadata"], &b);
            h.calls.push("PATCH packet".into());
            StatusCode::NO_CONTENT
        }
        async fn fields(
            State(h): State<Doors>,
            Path(sid): Path<String>,
            Json(b): Json<Value>,
        ) -> StatusCode {
            let mut h = h.lock().unwrap();
            merge(&mut step(&mut h.run, &sid)["metadata"], &b);
            h.calls.push(format!("PATCH {sid}"));
            StatusCode::NO_CONTENT
        }
        async fn status(
            State(h): State<Doors>,
            Path(sid): Path<String>,
            Json(b): Json<Value>,
        ) -> Response {
            let mut h = h.lock().unwrap();
            h.calls.push(format!("PUT {sid}"));
            if sid == "run-reported" {
                h.raced = true;
                let (code, body) = h.answer.clone();
                return (StatusCode::from_u16(code).unwrap(), Json(body)).into_response();
            }
            step(&mut h.run, &sid)["status"] = b["status"].clone();
            step(&mut h.run, "reported")["status"] = json!("ready");
            StatusCode::NO_CONTENT.into_response()
        }
        async fn agents() -> Json<Value> {
            Json(json!({ "data": [{ "id": "agent-claude", "aliases": [LOGIN],
                                    "default_model": "opus-5[1m]" }], "total": 1 }))
        }
        async fn row(State(h): State<Doors>, Json(b): Json<Value>) -> Json<Value> {
            h.lock()
                .unwrap()
                .calls
                .push(format!("POST {}", b["outcome"]));
            Json(json!({ "recorded": true, "run": { "run_id": RUN } }))
        }
        let app = Router::new()
            .route(&format!("/api/jobs/{RUN}"), get(read))
            .route(&format!("/api/jobs/{RUN}/metadata"), patch(packet))
            .route(
                &format!("/api/jobs/{RUN}/steps/{{sid}}/metadata"),
                patch(fields),
            )
            .route(&format!("/api/jobs/{RUN}/steps/{{sid}}"), put(status))
            .route("/api/agents", get(agents))
            .route("/api/agent-runs", post(row))
            .with_state(held.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}"), held)
    }

    async fn reported(base: &str) -> anyhow::Result<()> {
        reported_as(base, &handback()).await
    }

    async fn reported_as(base: &str, report: &Report) -> anyhow::Result<()> {
        report_at(
            &crate::sor_client::machine_client().unwrap(),
            base,
            RUN,
            report,
            None,
            LOGIN,
            "2026-12-01T02:22:48Z".parse().unwrap(),
        )
        .await
    }

    fn race() -> (u16, Value) {
        (
            409,
            json!({ "error": "the stub lost a step race",
                    "code": boss_jobs::step_metadata_write::STEP_CHANGED_CODE }),
        )
    }

    /// The writes to `reported`, in order: never a second completion.
    fn to_reported(calls: &[String]) -> Vec<&str> {
        calls
            .iter()
            .map(String::as_str)
            .filter(|c| c.ends_with("run-reported"))
            .collect()
    }

    /// A LOST RACE ON A RUN THAT LANDED IS A REPORT DELIVERED (backlog
    /// 3b7f4f1e). The delivery rule completes `reported` from the report
    /// this verb put on the packet, the marker rule completes `landed` a
    /// quarter second later, and the verb's own PUT is refused between.
    #[tokio::test]
    async fn a_lost_race_on_a_run_that_landed_this_report_is_success() {
        let cases: [(&str, &[Act]); 3] = [
            ("landed by the first read", &[landed]),
            (
                "landed while it is read",
                &[nothing, the_rules_fields, the_rules_reported, landed],
            ),
            (
                "reported, and landed after it",
                &[the_rules_reported, the_rules_reported, landed],
            ),
        ];
        for profile in ["reviewer", "builder"] {
            for (case, acts) in cases {
                let (base, held) = doors(run(profile), race(), acts).await;
                reported(&base)
                    .await
                    .unwrap_or_else(|e| panic!("{profile}: {case}: {e:#}"));
                let h = held.lock().unwrap();
                assert_eq!(
                    to_reported(&h.calls),
                    ["PATCH run-reported", "PUT run-reported"],
                    "{profile}: {case}: the completion is sent once"
                );
                assert_eq!(
                    h.calls.last().map(String::as_str),
                    Some("POST \"success\""),
                    "{profile}: {case}: the rest of the report still follows: {:?}",
                    h.calls
                );
            }
        }
    }

    /// A REPORT WHOSE COUNT WAS REFUSED LANDS TOO (backlogs fc6febfb and
    /// 5670a5c9). It writes `tokens: null`, the door deletes the key, and
    /// the read-back called the missing key another's report: five
    /// delivered reviews exited 1 on 2026-12-25 and 12-26. A count another
    /// report left there is still not this one landing.
    #[tokio::test]
    async fn a_lost_race_of_a_report_that_cleared_a_key_is_success_only_while_it_is_absent() {
        let refused = Report {
            meter: crate::dispatch::ReportMeter::Refused("the usage could not be read".into()),
            ..handback()
        };
        for profile in ["reviewer", "builder"] {
            let (base, held) = doors(run(profile), race(), &[landed]).await;
            reported_as(&base, &refused)
                .await
                .unwrap_or_else(|e| panic!("{profile}: {e:#}"));
            assert_eq!(
                to_reported(&held.lock().unwrap().calls),
                ["PATCH run-reported", "PUT run-reported"],
                "{profile}"
            );
            let (base, _) = doors(run(profile), race(), &[anothers_count]).await;
            let why = format!("{:#}", reported_as(&base, &refused).await.unwrap_err());
            assert!(why.contains("`tokens`"), "{profile}: {why}");
        }
    }

    /// A METERED REPORT CLEARS A KEY TOO (review b32ef125 A2): the reason a
    /// report without a count left. It lands while that key is absent, and a
    /// reason another report put back is not this one landing.
    #[tokio::test]
    async fn a_lost_race_of_a_metered_report_lands_while_no_reason_stands() {
        use crate::transcript_usage::{Metered, Usage};
        let metered = Report {
            tokens: None,
            meter: crate::dispatch::ReportMeter::Measured(Box::new(Metered {
                path: "agent.jsonl".into(),
                usage: Usage {
                    input: 1,
                    cache_write: 2,
                    cache_read: 3,
                    output: 4,
                    ..Default::default()
                },
                models: Default::default(),
                profile: Default::default(),
                slice: Default::default(),
            })),
            ..handback()
        };
        assert!(crate::dispatch::report_patch(&metered)["unmetered_reason"].is_null());
        for profile in ["reviewer", "builder"] {
            let (base, _) = doors(run(profile), race(), &[landed]).await;
            reported_as(&base, &metered)
                .await
                .unwrap_or_else(|e| panic!("{profile}: {e:#}"));
            let (base, _) = doors(run(profile), race(), &[anothers_reason]).await;
            let why = format!("{:#}", reported_as(&base, &metered).await.unwrap_err());
            assert!(why.contains("`unmetered_reason`"), "{profile}: {why}");
        }
    }

    /// Every record that does not say this report landed stays an error,
    /// says what stands, and sends nothing more.
    #[tokio::test]
    async fn a_lost_race_the_record_does_not_answer_stays_an_error() {
        let cases: [(&str, &[Act], &str); 14] = [
            ("nothing moves", &[nothing], "`reported` is ready"),
            (
                "the rule's fields and no completion",
                &[the_rules_fields],
                "`reported` is ready",
            ),
            (
                "reported, never landed",
                &[the_rules_reported],
                "`landed` is pending",
            ),
            (
                "another's words landed",
                &[landed_in_anothers_words],
                "agent-codex",
            ),
            (
                "another's words completed it",
                &[reported_in_anothers_words, landed],
                "agent-codex",
            ),
            (
                "another's report on the packet",
                &[anothers_packet_report],
                "`report`",
            ),
            ("another's count", &[anothers_count], "`tokens`"),
            ("its own count cleared", &[its_count_cleared], "`tokens`"),
            ("another's spend", &[anothers_spend], "`spend_usd`"),
            (
                "landed over an open reported",
                &[landed_over_an_open_reported],
                "`reported` is active",
            ),
            ("unreported", &[unreported], "`unreported`"),
            ("refused", &[refused], "`refused`"),
            ("cancelled", &[cancelled], "cancelled"),
            ("no steps in the read", &[no_steps], "no `reported` step"),
        ];
        for profile in ["reviewer", "builder"] {
            for (case, acts, says) in cases {
                let (base, held) = doors(run(profile), race(), acts).await;
                let e = reported(&base).await.expect_err(case);
                let why = format!("{e:#}");
                assert!(why.contains(says), "{profile}: {case}: {why}");
                assert!(why.contains("step_changed"), "{profile}: {case}: {why}");
                let h = held.lock().unwrap();
                assert_eq!(
                    to_reported(&h.calls),
                    ["PATCH run-reported", "PUT run-reported"],
                    "{profile}: {case}: nothing is sent again"
                );
                assert!(
                    !h.calls.iter().any(|c| c.starts_with("POST")),
                    "{profile}: {case}: {:?}",
                    h.calls
                );
            }
        }
    }

    /// The read-back refused is not a run that landed.
    #[tokio::test]
    async fn a_lost_race_on_a_run_that_cannot_be_read_stays_an_error() {
        for acts in [&[unreadable as Act][..], &[nothing, unreadable]] {
            let (base, _) = doors(run("reviewer"), race(), acts).await;
            let why = format!("{:#}", reported(&base).await.expect_err("unreadable"));
            assert!(why.contains("no read for you"), "{why}");
            assert!(why.contains("step_changed"), "{why}");
        }
    }

    /// Only the named race is judged by the record: any other answer is
    /// the error it was, with no read behind it, over a run that landed.
    #[tokio::test]
    async fn any_other_answer_to_the_completion_stays_an_error() {
        for (code, body) in [
            (409, json!({ "error": "the row moved, said in words only" })),
            (409, json!({ "code": "resource-lease-expired" })),
            (403, json!({ "error": "denied" })),
            (422, json!({ "error": "summary is required" })),
        ] {
            let (base, held) = doors(run("reviewer"), (code, body.clone()), &[landed]).await;
            let e = reported(&base).await.expect_err("refused");
            assert!(format!("{e:#}").contains("completing `reported`"), "{e:#}");
            let h = held.lock().unwrap();
            assert_eq!(h.reads_after, 0, "{body}");
            assert_eq!(
                to_reported(&h.calls),
                ["PATCH run-reported", "PUT run-reported"],
                "{body}"
            );
        }
    }
}
