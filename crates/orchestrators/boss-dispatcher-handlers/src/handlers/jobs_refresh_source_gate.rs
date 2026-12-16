//! `jobs.refresh_source_gate` — the exact-source full main gate a
//! sign-off shows is read again while the sign-off is still undecided
//! (backlog 44db84f6, design 9370a31d decision 7).
//!
//! THE GAP. The publish measurement copies one `source_gate` observation
//! onto `approve` and nothing wrote it again. The measurement runs
//! minutes after main moves, when main's own full gate has normally only
//! just started: packet b27e9627 measured 1905c350 at 2026-12-15T00:11Z
//! and recorded `pending`; gate-run c0212e4f closed green at 00:48Z, and
//! eleven hours later the step still said `pending`. It would have said
//! the same over a red, to the person asked for a passkey.
//!
//! WHEN IT READS. Two rules name this handler: the close of a main
//! gate-run refreshes every open packet measured on that gate's own sha,
//! and the completion of `review`, which is what opens `approve`,
//! refreshes that one packet. The read is the measurement's own
//! (`boss_jobs::publish_source_gate::read_source_gate`), with its
//! same-door control, so there is no second judgement of a gate here.
//!
//! WHAT IT WRITES: the observation, whole, in the step's declared
//! `source_gate`, and nothing else. It refuses nobody: what a red does to
//! the packet is the row's (`source-gate-failed`), and the publish verb
//! reads the gate again for itself.
//!
//! - A decided step is never written: completed or skipped, a recorded
//!   `decision`, or any sign-off stamp. What the person saw stands.
//! - An unreadable read is written as `unreadable`, over a green too: an
//!   old green is not evidence that the gate could be read now. A read
//!   the far side refused is then retried.
//! - A recorded red gives way only to a later verdict. A read that judged
//!   nothing leaves it standing and says so in `read_error`.
//! - Same reading, no write: a redelivery finds its own observation
//!   there. `observed_at` alone is not a difference.
//! - The write lands only while the step still reads as judged
//!   (`write_json_expecting`), so two refreshes cannot cross.

use super::common::{Failures, Judged, api_client, get_row, open_jobs_of_kind};
use super::common::{dispatcher_actor_header, write_json_expecting};
use super::jobs_complete_linked_step::step_by_slug;
use async_trait::async_trait;
use boss_dispatcher::rules::expr::Value;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext, arg_string};
use boss_jobs::full_gate_on_main::{gate_sha, is_main_gate};
use boss_jobs::publish_source_gate::{SourceMainGate, read_source_gate};
use chrono::{DateTime, Utc};
use serde_json::{Value as Json, json};
use std::sync::Arc;

/// The handler's registered name.
pub const HANDLER: &str = "jobs.refresh_source_gate";

/// The step keys the publish row declares and the sign-off draws.
const OBSERVATION: &str = "source_gate";
const SOURCE: &str = "source_sha";
const DECISION: &str = "decision";

/// What the rule declares: the packet kind, its sign-off step, and the
/// known gate that makes an empty cohort an absence.
struct Declaration<'a> {
    kind: &'a str,
    step: &'a str,
    control: (SourceMainGate, uuid::Uuid),
}

fn declaration(args: &[(String, Value)]) -> Result<Declaration<'_>, HandlerError> {
    let sha = arg_string(args, "control_sha")?;
    let gate = arg_string(args, "control_gate")?;
    let control = main_source(sha).zip(gate.parse().ok()).ok_or_else(|| {
        HandlerError::Permanent(format!(
            "control_sha and control_gate name no known main gate: {sha:?}, {gate:?}"
        ))
    })?;
    Ok(Declaration {
        kind: arg_string(args, "kind")?,
        step: arg_string(args, "step")?,
        control,
    })
}

fn main_source(sha: &str) -> Option<SourceMainGate> {
    SourceMainGate::new("origin/main", sha)
}

/// An undecided sign-off and the source its signature would name.
struct Asked<'a> {
    packet: &'a str,
    step: &'a str,
    sha: &'a str,
    source: SourceMainGate,
    metadata: &'a Json,
}

/// PURE: the sign-off on `job` a refresh may write, or `None`: another
/// kind, a closed packet, a step that is decided, that its pinned version
/// gave no `source_gate`, or that names no measured source yet.
fn asked<'a>(job: &'a Json, d: &Declaration<'_>) -> Option<Asked<'a>> {
    if job["kind"] != d.kind || job["status"] != "open" {
        return None;
    }
    let step = step_by_slug(job, d.step)?;
    let metadata = &step["metadata"];
    let undecided = matches!(
        step["status"].as_str(),
        Some("pending" | "ready" | "active")
    ) && step["sign_offs"].as_array().is_none_or(Vec::is_empty)
        && matches!(
            metadata
                .get(DECISION)
                .filter(|decision| !decision.is_null())
                .map(Json::as_str),
            None | Some(Some("" | "pending"))
        );
    let declared = step["fields"]
        .as_array()
        .is_some_and(|fields| fields.iter().any(|field| field["name"] == OBSERVATION));
    if !undecided || !declared {
        return None;
    }
    let sha = metadata[SOURCE].as_str()?;
    Some(Asked {
        packet: job["id"].as_str()?,
        step: step["id"].as_str()?,
        sha,
        source: main_source(sha)?,
        metadata,
    })
}

/// PURE: what the step should hold after `read`, or `None` when it
/// already says so.
fn refreshed(held: Option<&Json>, read: Json) -> Option<Json> {
    let judged = |o: &Json| matches!(o["state"].as_str(), Some("green" | "failed"));
    let next = match held {
        Some(red) if red["state"] == "failed" && red[SOURCE] == read[SOURCE] && !judged(&read) => {
            let mut red = red.clone();
            let said = |key: &str| read[key].as_str().unwrap_or("none").to_owned();
            red["read_error"] = json!(format!(
                "a later read judged nothing, so this red stands: {}, {}, error {}",
                said("state"),
                said("reason"),
                said("read_error"),
            ));
            red
        }
        _ => read,
    };
    let undated = |o: &Json| {
        let mut o = o.clone();
        if let Some(fields) = o.as_object_mut() {
            fields.remove("observed_at");
        }
        o
    };
    (held.map(undated) != Some(undated(&next))).then_some(next)
}

pub struct JobsRefreshSourceGate {
    client: boss_core::machine_token::Client,
    jobs_base: String,
}

impl JobsRefreshSourceGate {
    pub fn new(jobs_base: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            client: api_client(),
            jobs_base: jobs_base.into(),
        })
    }

    fn base(&self) -> &str {
        self.jobs_base.trim_end_matches('/')
    }

    async fn packet(&self, id: &str, rule: &str) -> Result<Json, HandlerError> {
        get_row(
            &self.client,
            &format!("{}/api/jobs/{id}", self.base()),
            rule,
        )
        .await
    }

    async fn refresh(
        &self,
        asked: &Asked<'_>,
        d: &Declaration<'_>,
        at: DateTime<Utc>,
        rule: &str,
    ) -> Result<(), HandlerError> {
        let held = asked.metadata.get(OBSERVATION);
        // A late delivery reads the same record a later one did, so the
        // observation's time never moves back.
        let held_at = held
            .and_then(|o| o["observed_at"].as_str())
            .and_then(|at| at.parse::<DateTime<Utc>>().ok());
        let viewer = serde_json::from_str(&dispatcher_actor_header(rule))
            .map_err(|e| HandlerError::Permanent(format!("the rule is no viewer: {e}")))?;
        let observation = read_source_gate(
            &self.client,
            self.base(),
            &viewer,
            &asked.source,
            Some((&d.control.0, d.control.1)),
            held_at.map_or(at, |held_at| held_at.max(at)),
        )
        .await;
        let read = serde_json::to_value(&observation)
            .map_err(|e| HandlerError::Permanent(format!("the observation is not JSON: {e}")))?;
        let unread = read["read_error"].as_str().map(str::to_owned);

        if let Some(next) = refreshed(held, read) {
            let url = format!(
                "{}/api/jobs/{}/steps/{}/metadata",
                self.base(),
                asked.packet,
                asked.step
            );
            let expect = [SOURCE, OBSERVATION, DECISION]
                .into_iter()
                .map(|key| {
                    let read = asked.metadata.get(key).cloned().unwrap_or(Json::Null);
                    (key.to_owned(), read)
                })
                .collect();
            let written = write_json_expecting(
                &self.client,
                reqwest::Method::PATCH,
                &url,
                &json!({ OBSERVATION: next }),
                &expect,
                rule,
            )
            .await?;
            if written == Judged::Moved {
                return Err(HandlerError::Downstream(format!(
                    "`{}` moved while its source gate was read; nothing was written",
                    d.step
                )));
            }
            tracing::info!(rule, packet = asked.packet, state = %next["state"], "source gate refreshed");
        }
        match unread {
            Some(error) => Err(HandlerError::Downstream(format!(
                "the full main gate of {} could not be read, and `{}` says so: {error}",
                asked.sha, d.step
            ))),
            None => Ok(()),
        }
    }
}

#[async_trait]
impl Handler for JobsRefreshSourceGate {
    fn name(&self) -> &'static str {
        HANDLER
    }

    async fn invoke(
        &self,
        args: &[(String, Value)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let d = declaration(args)?;
        let at = ctx.firing_instant()?;
        let rule = ctx.rule_name.as_str();
        let event = &ctx.event_payload;

        // A step's event names its packet, and that packet alone is read.
        if event.get("step_id").is_some() {
            let id = event["job_id"]
                .as_str()
                .ok_or_else(|| HandlerError::Permanent("the step event names no packet".into()))?;
            let job = self.packet(id, rule).await?;
            return match asked(&job, &d) {
                Some(asked) => self.refresh(&asked, &d, at, rule).await,
                None => Ok(()),
            };
        }

        // A gate's close names the gate. Almost none of them has a
        // sign-off waiting on it, so the packets are asked first.
        let open = open_jobs_of_kind(&self.client, self.base(), d.kind, rule).await?;
        let waiting: Vec<_> = open.iter().filter_map(|job| asked(job, &d)).collect();
        if waiting.is_empty() {
            return Ok(());
        }
        let id = event["id"]
            .as_str()
            .ok_or_else(|| HandlerError::Permanent("the close names no packet".into()))?;
        let gate = self.packet(id, rule).await?;
        if gate["kind"] != "gate-run" || !is_main_gate(&gate["metadata"]) {
            return Ok(());
        }
        let mut failures = Failures::default();
        for asked in &waiting {
            if asked.sha != gate_sha(&gate) {
                continue;
            }
            let outcome = self.refresh(asked, &d, at, rule).await;
            failures.note(asked.packet, outcome);
        }
        failures.into_result()
    }
}

#[cfg(test)]
mod tests {
    use super::super::listing_stub::{Stub, serve};
    use super::*;

    /// b27e9627 and the gate it was measured beside, as the record held
    /// them on 2026-12-15.
    const PACKET: &str = "b27e9627-5f6e-4231-b988-7dd463b9f599";
    const SOURCE_SHA: &str = "1905c350f6a9a8441605c6bd8b59b30774322c1d";
    const GATE: &str = "c0212e4f-ae55-4fea-b6e0-93b0cd97667e";
    const VERDICT: &str = "17ae47f8-05bb-4304-9ce0-f9078ee46008";
    const OTHER_SHA: &str = "dddddddddddddddddddddddddddddddddddddddd";
    const FAILING: &str = "test: routing_tests::a_named_route";
    const OPEN: &str = "/api/jobs?kind=publish-to-github&status=open";
    const COHORT: &str = "/api/jobs?kind=gate-run&partition=real";
    const WRITE: &str =
        "PATCH /api/jobs/b27e9627-5f6e-4231-b988-7dd463b9f599/steps/approve-id/metadata";

    fn args() -> Vec<(String, Value)> {
        [
            ("kind", "publish-to-github"),
            ("step", "approve"),
            ("control_sha", "1d371be53b8cccb1a001d07b8b376dadfcb6a1c9"),
            ("control_gate", "3a625365-ac4b-44d1-ae97-0185b2e2e55b"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), Value::String(v.to_string())))
        .collect()
    }

    /// One main gate-run on `sha`: open, or closed on `verdict`.
    fn gate(sha: &str, verdict: Option<&str>) -> Json {
        let mut run = json!({
            "id": GATE, "kind": "gate-run", "status": "open", "partition": "real",
            "opened_at": "2026-12-14T23:51:33Z",
            "metadata": {"branch": "main", "sha": sha, "main_gate": true},
            "steps": [{"id": VERDICT, "spec_slug": "record-verdict", "status": "active",
                       "metadata": {}}],
        });
        if let Some(verdict) = verdict {
            let red = verdict == "failed";
            run["status"] = json!("closed");
            run["metadata"]["outcome"] = json!(if red { "failed" } else { "completed" });
            run["steps"][0]["status"] = json!("completed");
            run["steps"][0]["metadata"] = json!({
                "verdict": verdict,
                "receipt": json!({
                    "head": sha, "mode": "full", "scope": "", "data_only": false,
                    "dirty": false, "verdict": verdict,
                    "checks": [{"name": "test", "result": if red { "fail" } else { "pass" }}],
                    "fails": if red { json!([format!("{FAILING} - panicked")]) } else { json!([]) },
                }).to_string(),
            });
        }
        run
    }

    /// The exact-source page the reader asks for.
    fn cohort(rows: Vec<Json>) -> Json {
        json!({"full": true, "offset": 0, "limit": boss_jobs::publish_source_gate::COHORT_LIMIT,
               "total": rows.len(), "data": rows})
    }

    /// The publish packet after its review: approve is ready and holds
    /// what the measurement observed.
    fn packet(held: Json) -> Json {
        json!({
            "id": PACKET, "kind": "publish-to-github", "status": "open",
            "steps": [{
                "id": "approve-id", "spec_slug": "approve", "status": "ready", "sign_offs": [],
                "fields": [{"name": "decision"}, {"name": "source_sha"}, {"name": "source_gate"}],
                "metadata": {"source_sha": SOURCE_SHA, "source_gate": held},
            }],
        })
    }

    fn observation(state: &str) -> Json {
        json!({"source_ref": "origin/main", "source_sha": SOURCE_SHA, "state": state,
               "observed_at": "2026-12-15T00:11:05Z", "gate_run": GATE, "read_error": null})
    }

    fn fired(topic: &str, payload: Json) -> InvocationContext {
        InvocationContext {
            event_timestamp: Some("2026-12-15T00:48:25Z".parse().unwrap()),
            rule_name: "a-publish-approval-rereads-its-source-gate-when-that-gate-closes".into(),
            triggering_event_id: "event".into(),
            triggering_topic: topic.into(),
            event_payload: payload,
        }
    }

    fn closed() -> InvocationContext {
        fired(
            "jobs.job.closed",
            json!({"id": GATE, "kind": "gate-run", "title": "Gate: main"}),
        )
    }

    fn reviewed() -> InvocationContext {
        fired(
            "step.done.checklist",
            json!({"job_id": PACKET, "step_id": "review-id"}),
        )
    }

    async fn stub(packet: &Json, gate: &Json, rows: Vec<Json>) -> Stub {
        serve(vec![
            (OPEN, json!({"data": [packet], "total": 1})),
            (COHORT, cohort(rows)),
            (
                "/api/jobs/b27e9627-5f6e-4231-b988-7dd463b9f599",
                packet.clone(),
            ),
            (
                "/api/jobs/c0212e4f-ae55-4fea-b6e0-93b0cd97667e",
                gate.clone(),
            ),
        ])
        .await
    }

    async fn fire(stub: &Stub, ctx: &InvocationContext) -> Result<(), HandlerError> {
        JobsRefreshSourceGate::new(stub.base.clone())
            .invoke(&args(), ctx)
            .await
    }

    /// The one observation a firing wrote, and that it wrote nothing else.
    fn written(stub: &Stub) -> Json {
        let sent = stub.sent();
        assert_eq!(sent.len(), 1, "one write: {sent:?}");
        assert_eq!(sent[0].0, WRITE);
        let keys: Vec<_> = sent[0].1.as_object().unwrap().keys().collect();
        assert_eq!(keys, [OBSERVATION], "only the observation is written");
        sent[0].1[OBSERVATION].clone()
    }

    #[tokio::test]
    async fn a_gate_that_closes_after_the_measurement_reaches_the_approve_step() {
        for (verdict, state) in [("failed", "failed"), ("green", "green")] {
            for ctx in [closed(), reviewed()] {
                let run = gate(SOURCE_SHA, Some(verdict));
                let job = packet(observation("pending"));
                let stub = stub(&job, &run, vec![run.clone()]).await;
                fire(&stub, &ctx).await.unwrap();
                let now = written(&stub);
                assert_eq!(now["state"], state, "{}: {now}", ctx.triggering_topic);
                assert_eq!(now["gate_run"], GATE);
                assert_eq!(now["verified_head"], SOURCE_SHA);
                assert_eq!(now["observed_at"], "2026-12-15T00:48:25Z");
                if state == "failed" {
                    assert_eq!(now["named_failures"][0], FAILING);
                }
            }
        }
    }

    #[tokio::test]
    async fn a_redelivery_writes_nothing_more() {
        let run = gate(SOURCE_SHA, Some("failed"));
        let first = stub(&packet(observation("pending")), &run, vec![run.clone()]).await;
        fire(&first, &closed()).await.unwrap();
        let mut late = reviewed();
        late.event_timestamp = Some("2026-12-15T11:30:00Z".parse().unwrap());
        for ctx in [closed(), late] {
            let again = stub(&packet(written(&first)), &run, vec![run.clone()]).await;
            fire(&again, &ctx).await.unwrap();
            assert_eq!(again.writes(), Vec::<String>::new());
        }
    }

    /// What a person decided on is theirs: each way a step says it is
    /// decided, and a packet with nothing to refresh, is left alone
    /// without the gate even being read.
    #[tokio::test]
    async fn a_decided_or_unasked_step_is_never_written() {
        type Change = fn(&mut Json);
        let cases: [(&str, Change); 9] = [
            ("completed", |j| {
                j["steps"][0]["status"] = json!("completed")
            }),
            ("skipped", |j| j["steps"][0]["status"] = json!("skipped")),
            ("stamped", |j| {
                j["steps"][0]["sign_offs"] = json!([{"role": "platform-admin"}])
            }),
            ("decided", |j| {
                j["steps"][0]["metadata"]["decision"] = json!("approved")
            }),
            ("a decision that is no word", |j| {
                j["steps"][0]["metadata"]["decision"] = json!({"decision": "approved"})
            }),
            ("a closed packet", |j| j["status"] = json!("closed")),
            ("another kind", |j| j["kind"] = json!("ops-request")),
            ("an older version", |j| {
                j["steps"][0]["fields"] = json!([{"name": "decision"}, {"name": "source_sha"}])
            }),
            ("not measured", |j| j["steps"][0]["metadata"] = json!({})),
        ];
        for (what, change) in cases {
            let run = gate(SOURCE_SHA, Some("failed"));
            let mut job = packet(observation("green"));
            change(&mut job);
            for ctx in [closed(), reviewed()] {
                let stub = stub(&job, &run, vec![run.clone()]).await;
                fire(&stub, &ctx).await.unwrap();
                assert_eq!(stub.writes(), Vec::<String>::new(), "{what}");
            }
        }
    }

    #[tokio::test]
    async fn another_sources_gate_or_no_main_gate_refreshes_nothing() {
        let mut car = gate(SOURCE_SHA, Some("failed"));
        car["metadata"]["main_gate"] = json!(false);
        for run in [gate(OTHER_SHA, Some("failed")), car] {
            let stub = stub(&packet(observation("pending")), &run, vec![run.clone()]).await;
            fire(&stub, &closed()).await.unwrap();
            assert_eq!(stub.writes(), Vec::<String>::new());
        }
    }

    /// A refresh that could not read says so on the step, over the green
    /// it found there, and is owed a retry; the retry writes the same
    /// words once.
    #[tokio::test]
    async fn a_failed_read_replaces_an_old_green_and_is_retried() {
        let job = packet(observation("green"));
        let run = gate(SOURCE_SHA, Some("failed"));
        // No cohort route: the list door answers 404.
        let dark = |job: Json| async move {
            serve(vec![(
                "/api/jobs/b27e9627-5f6e-4231-b988-7dd463b9f599",
                job,
            )])
            .await
        };
        let first = dark(job).await;
        let error = fire(&first, &reviewed()).await.unwrap_err();
        assert!(!error.is_permanent(), "a dark read is retried: {error}");
        let now = written(&first);
        assert_eq!(now["state"], "unreadable");
        assert!(now["read_error"].as_str().unwrap().contains("404"), "{now}");

        let again = dark(packet(now.clone())).await;
        fire(&again, &reviewed()).await.unwrap_err();
        assert_eq!(again.writes(), Vec::<String>::new());

        let back = stub(&packet(now), &run, vec![run.clone()]).await;
        fire(&back, &reviewed()).await.unwrap();
        assert_eq!(written(&back)["state"], "failed");
    }

    /// An empty cohort with no answering control is a denied read, not an
    /// absence, and a verdict nobody can judge is not a pass.
    #[tokio::test]
    async fn an_uncontrolled_empty_read_is_unreadable() {
        let run = gate(SOURCE_SHA, Some("green"));
        let stub = stub(&packet(observation("green")), &run, vec![]).await;
        fire(&stub, &reviewed()).await.unwrap();
        assert_eq!(written(&stub)["state"], "unreadable");
    }

    #[test]
    fn a_recorded_red_gives_way_only_to_a_later_verdict() {
        let red = observation("failed");
        for state in ["unreadable", "pending", "missing", "infrastructure_refused"] {
            let kept = refreshed(Some(&red), observation(state)).expect("the read is noted");
            assert_eq!(kept["state"], "failed", "{state}");
            assert!(kept["read_error"].as_str().unwrap().contains(state));
            assert_eq!(refreshed(Some(&kept), observation(state)), None, "{state}");
        }
        assert_eq!(
            refreshed(Some(&red), observation("green")).unwrap()["state"],
            "green"
        );
        // Another source's red says nothing about this one.
        let mut foreign = observation("failed");
        foreign["source_sha"] = json!(OTHER_SHA);
        assert_eq!(
            refreshed(Some(&foreign), observation("pending")).unwrap()["state"],
            "pending"
        );
    }

    /// A refusal at the write leaves the firing to be retried.
    #[tokio::test]
    async fn a_refused_write_is_retried() {
        let run = gate(SOURCE_SHA, Some("failed"));
        let stub = stub(&packet(observation("pending")), &run, vec![run.clone()]).await;
        stub.refuse(WRITE);
        let error = fire(&stub, &closed()).await.unwrap_err();
        assert!(!error.is_permanent(), "{error}");
    }

    /// Both shipped rules name this handler over the publish row's own
    /// step, with the control the publish verb reads beside.
    #[test]
    fn the_shipped_rules_reread_on_the_gates_close_and_on_the_reviews_end() {
        let raw =
            boss_dispatcher::rules::registry::parse_raw_path(boss_testing::dispatcher_rules_dir())
                .expect("parse the shipped rule registry");
        let mut topics = Vec::new();
        let verb = std::fs::read_to_string(
            boss_testing::repo_root().join("infra/forge/publish-github-pr.sh"),
        )
        .unwrap();
        for rule in &raw.rules {
            for step in rule.do_steps.iter().filter(|d| d.handler == HANDLER) {
                topics.push(rule.on_event.clone().expect("an event rule"));
                let given: Vec<_> = step
                    .args
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.trim_matches('"').to_string())))
                    .collect();
                declaration(&given).unwrap_or_else(|e| panic!("{}: {e}", rule.name));
                let mut given = given;
                given.sort_by(|a, b| a.0.cmp(&b.0));
                let mut want = args();
                want.sort_by(|a, b| a.0.cmp(&b.0));
                assert_eq!(given, want, "{}", rule.name);
            }
        }
        topics.sort();
        assert_eq!(topics, ["jobs.job.closed", "step.done.checklist"]);
        for (name, key) in [
            ("control_sha", "SOURCE_GATE_CONTROL_SHA"),
            ("control_gate", "SOURCE_GATE_CONTROL_GATE"),
        ] {
            let args = args();
            let value = arg_string(&args, name).unwrap();
            assert!(verb.contains(&format!("\n{key}={value}\n")), "{key}");
        }
    }

    #[test]
    fn the_handler_is_registered_under_its_name() {
        assert_eq!(JobsRefreshSourceGate::new("http://unused").name(), HANDLER);
        assert!(crate::cascade::handler_emits().contains_key(HANDLER));
    }
}
