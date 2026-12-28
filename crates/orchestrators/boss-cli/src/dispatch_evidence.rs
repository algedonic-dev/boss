//! AN EVIDENCE-ONLY RUN ENDS ON ITS OWN OUTCOME (backlog dd49f300,
//! design a0951d90 Q1).
//!
//! `boss dispatch <run> --report --evidence-only '<why no car>'`. A run
//! whose result is what it recorded used to end `delivered`, and so
//! `landed`, the outcome of a run that produced a car (run c09aa899); run
//! e30d795b held its robot slot for 17 hours because no verb ended it any
//! other way. The report goes onto the run first, as every report does,
//! and this then asks the jobs service to accept a receipt of exactly
//! those bytes (`POST /api/agent-runs/{id}/evidence-receipt`), which
//! completes `building` and `evidence-recorded` together and closes the
//! run.
//!
//! RUN IT AGAIN AFTER ANY CRASH. Before the acceptance nothing but the
//! report is written, and it is written again. After it, the run carries
//! its receipt, and this sends THAT request, whatever this call's words:
//! the service reads the receipt back and closes a run a crash left open.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::dispatch::{BUILDING_SLUG, EVIDENCE_TERMINAL, building_result, run_terminal};
use crate::dispatch_worker::Workers;
use boss_jobs::agent_runs::evidence_only::RECEIPT_FIELD;

/// What `--report` says about a run no gate ends: a tenant run's receipt
/// or an evidence-only run's reason.
///
/// A struct of its own, and not four more fields of the `Dispatch`
/// variant, because clap builds every flag declared on a variant in ONE
/// stack frame. Parsing a command in a debug build already filled most
/// of a test thread's 2 MiB, and the fourth flag overflowed it.
#[derive(Debug, clap::Args)]
pub(crate) struct Ending {
    /// With --report, for a TENANT run (design fd8b5143, backlog
    /// 6a34e9bc): the file the run wrote `boss tenant check`'s
    /// output to — the receipt, copied, never retyped. A tenant run
    /// that ended `delivered` is refused a report without one that
    /// PASSES, because a tenant car has no gate to go green.
    #[arg(long, requires_all = ["report", "tenant_branch", "tenant_sha"])]
    pub(crate) tenant_check_file: Option<std::path::PathBuf>,
    /// With --tenant-check-file: the tenant branch it checked.
    #[arg(long, requires = "tenant_check_file")]
    pub(crate) tenant_branch: Option<String>,
    /// With --tenant-check-file: the full sha of that branch, read
    /// from git.
    #[arg(long, requires = "tenant_check_file")]
    pub(crate) tenant_sha: Option<String>,
    /// With --report, for a BUILDER run whose result is what it
    /// recorded, with no car or gate (backlog dd49f300): why none
    /// exists, in at most 1024 bytes. The run ends
    /// `evidence-recorded` instead of `landed`, on a receipt of this
    /// report. Run the same command again after any failure: it
    /// finishes what was left and records nothing twice.
    #[arg(
        long,
        value_name = "WHY",
        requires = "report",
        conflicts_with = "tenant_check_file"
    )]
    pub(crate) evidence_only: Option<String>,
}

fn step<'a>(run: &'a Value, slug: &str) -> Option<&'a Value> {
    crate::envelope::steps(run)
        .into_iter()
        .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some(slug))
}

/// The receipt the run's completed `evidence-recorded` carries.
fn recorded(run: &Value) -> Option<&Value> {
    (run_terminal(run) == Some(EVIDENCE_TERMINAL))
        .then(|| step(run, EVIDENCE_TERMINAL)?.pointer(&format!("/metadata/{RECEIPT_FIELD}")))
        .flatten()
}

/// Does the run's accepted receipt already stand on its stored report? A
/// later report must not replace those bytes: the receipt is a digest of
/// them, and would then match nothing.
pub(crate) fn report_is_sealed(run: &Value) -> bool {
    recorded(run).is_some()
}

/// The claim `building` held when this verb first read the run, before it
/// wrote anything: the id the exit must name.
pub(crate) fn claim_held(run: &Value) -> Option<String> {
    let building = step(run, BUILDING_SLUG)?;
    boss_jobs::flow_resources::held_claim_id(building.get("metadata")?).map(str::to_string)
}

/// Why `--evidence-only` cannot end this run, judged before the report is
/// written. The service judges it again, under its locks; this saves a
/// report written onto a run that has already ended another way.
pub(crate) fn refusal(run: &Value) -> Option<String> {
    let short = run.get("id").and_then(Value::as_str).unwrap_or("?");
    let short = &short[..8.min(short.len())];
    if let Some(ended) = run_terminal(run).filter(|t| *t != EVIDENCE_TERMINAL) {
        return Some(format!(
            "run {short} already ended `{ended}`, and --evidence-only ends a run that has not: \
             nothing was written. Report it without that flag"
        ));
    }
    if report_is_sealed(run) {
        return None;
    }
    if let Some(result) = building_result(run) {
        return Some(format!(
            "run {short}'s `{BUILDING_SLUG}` already reads `{result}`, so it is not evidence-only: \
             nothing was written. Report it without that flag"
        ));
    }
    let profile = run
        .pointer("/metadata/profile")
        .and_then(Value::as_str)
        .unwrap_or("none");
    if profile != "builder" {
        return Some(format!(
            "run {short} has profile `{profile}`, and only a builder run ends `evidence-recorded`: \
             an analyst's ends when its step completes and a reviewer's at its verdict. Nothing \
             was written. Report it without --evidence-only"
        ));
    }
    step(run, EVIDENCE_TERMINAL).is_none().then(|| {
        format!(
            "run {short} is pinned to an agent-run version with no `{EVIDENCE_TERMINAL}` ending: \
             nothing was written. Report it without --evidence-only, then end it with `boss step \
             complete {short} --step {BUILDING_SLUG} --field result=delivered`"
        )
    })
}

/// What to ask the service: the recorded receipt's own request when the
/// run carries one, else the request for this report.
fn request(run: &Value, summary: &str, reason: &str, claim: Option<&str>) -> Result<Value> {
    if let Some(receipt) = recorded(run) {
        return Ok(json!({
            "parent_job": receipt["parent_job"],
            "parent_step": receipt["parent_step"],
            "reason": receipt["reason"],
            "report_sha256": receipt["report_sha256"],
        }));
    }
    let claimed = |key: &str| {
        run.pointer(&format!("/metadata/claim_receipt/{key}"))
            .and_then(Value::as_str)
            .with_context(|| {
                format!("the run's claim_receipt names no `{key}`, so its parent step is unknown")
            })
    };
    let mut request = json!({
        "parent_job": claimed("job_id")?,
        "parent_step": claimed("id")?,
        "reason": reason,
        "report_sha256": boss_jobs::execution_inputs::sha256_hex(summary.as_bytes()),
    });
    if let Some(claim) = claim {
        request[boss_jobs::flow_resources::EXIT_CLAIM_KEY] = json!(claim);
    }
    Ok(request)
}

/// End the run on its evidence and hand it back as it then stands. A run
/// this does not apply to comes back untouched: one reported without the
/// flag, unless an acceptance already stands on it and only its close is
/// missing. A refusal is handed BACK rather than raised, as a reviewer's
/// is ([`crate::dispatch_reviewed::end_at`]): the report is on the packet,
/// and the rest of it is still owed.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn end_at(
    workers: &dyn Workers,
    http: &crate::machine_http::MachineClient,
    base: &str,
    run_id: &str,
    run: Value,
    summary: &str,
    reason: Option<&str>,
    claim: Option<&str>,
    actor: &str,
) -> (Value, Option<anyhow::Error>) {
    let open = run.get("status").and_then(Value::as_str) == Some("open");
    if reason.is_none() && !(open && report_is_sealed(&run)) {
        return (run, None);
    }
    let reason = reason.unwrap_or_default();
    match ended(
        workers, http, base, run_id, &run, summary, reason, claim, actor,
    )
    .await
    {
        Ok(after) => (after, None),
        Err(e) => (
            run,
            Some(e.context(format!(
                "run {run_id} was not read back ended on its evidence; its report is on the \
                 packet. Once the cause below is gone, run the same --report --evidence-only \
                 again: it finishes whatever this one left"
            ))),
        ),
    }
}

#[allow(clippy::too_many_arguments)]
async fn ended(
    workers: &dyn Workers,
    http: &crate::machine_http::MachineClient,
    base: &str,
    run_id: &str,
    run: &Value,
    summary: &str,
    reason: &str,
    claim: Option<&str>,
    actor: &str,
) -> Result<Value> {
    use reqwest::Method;
    let api = |method: Method, path: String, body: Option<Value>| {
        let signature = crate::identity::Signature::As(actor.to_string());
        async move { crate::sor_client::api_at_signed(http, base, method, &path, body, signature).await }
    };
    let read = || async {
        api(Method::GET, format!("/api/jobs/{run_id}"), None)
            .await?
            .context("the run read-back returned no body")
    };
    let asked = request(run, summary, reason, claim)?;
    // THE WORKER FIRST, as for a reviewer: the acceptance returns the
    // claim, and a claim returned under a live worker is a worker nothing
    // counts. A run whose receipt stands has returned its claim already.
    if !report_is_sealed(run) {
        crate::dispatch_worker::retire_at(workers, http, base, run_id, actor)
            .await
            .context("retiring its worker")?;
        if !crate::dispatch_reviewed::worker_given_up(&read().await?) {
            bail!(
                "its worker_session is not answered by a retirement naming the same Job UID, so \
                 its worker may still be running and its claim stays"
            );
        }
    }
    let answer = api(
        Method::POST,
        format!("/api/agent-runs/{run_id}/evidence-receipt"),
        Some(asked),
    )
    .await?
    .context("the receipt door answered no body")?;
    let after = read().await?;
    let status = after.get("status").and_then(Value::as_str).unwrap_or("?");
    if recorded(&after).is_none() || status != "closed" {
        bail!("the receipt was answered, but the run reads back {status} and is not yet ended");
    }
    eprintln!(
        "boss dispatch: run {} ended `{EVIDENCE_TERMINAL}`: its receipt was {} and its claim freed",
        &run_id[..8.min(run_id.len())],
        answer["outcome"].as_str().unwrap_or("recorded"),
    );
    Ok(after)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatch::wire_tests::serve;
    use crate::dispatch::{Report, report_with_receipt_at};
    use boss_jobs::execution_inputs::sha256_hex;
    use std::sync::{Arc, Mutex};

    const RUN: &str = "e30d795b-0000-4000-8000-000000000001";
    const ITEM: &str = "3869107c-0000-4000-8000-000000000002";
    const STEP: &str = "124c935f-4caf-4d2e-b499-07e342bb5815";
    const UID: &str = "e7e933a5-63e5-4abd-947b-b3dd43b9e1ce";
    const WHY: &str = "reconciliation only: nothing to build";
    const SAID: &str = "Measured on main; nothing remains.";

    /// Run e30d795b's shape: a builder at work, its claim held, no car.
    fn building() -> Value {
        json!({ "id": RUN, "kind": "agent-run", "status": "open",
            "metadata": {
                "profile": "builder", "packet": ITEM, "step": "build",
                "agent": "claude@algedonic.dev", "model": "opus-5[1m]", "effort": "high",
                "opened_at": "2026-12-07T01:00:00Z",
                "claim_receipt": { "job_id": ITEM, "id": STEP },
                "worker_session": { "run": RUN, "native": { "job_uid": UID } },
            },
            "steps": [
                { "id": "r-briefed", "kind": "task", "spec_slug": "briefed", "status": "completed",
                  "completed_at": "2026-12-07T01:05:00Z", "metadata": {} },
                { "id": "r-building", "kind": "task", "spec_slug": "building", "status": "active",
                  "metadata": { "resource_claim": { "id": "claim-1" } } },
                { "id": "r-reported", "kind": "task", "spec_slug": "reported",
                  "status": "pending", "metadata": {} },
                { "id": "r-evidence", "kind": "outcome", "spec_slug": "evidence-recorded",
                  "status": "pending", "metadata": {} },
            ] })
    }

    fn receipt(report: &str) -> Value {
        json!({ "schema": 1, "run": RUN, "parent_job": ITEM, "parent_step": STEP,
                "reason": WHY, "report_sha256": sha256_hex(report.as_bytes()) })
    }

    /// The run with its receipt accepted, `closed` or left open by a crash.
    fn accepted(closed: bool) -> Value {
        let mut run = building();
        run["metadata"]["report"] = json!(SAID);
        accept_into(&mut run, closed);
        run
    }

    fn accept_into(run: &mut Value, closed: bool) {
        run["steps"][1]["status"] = json!("completed");
        run["steps"][1]["metadata"] = json!({ "result": "evidence-only" });
        run["steps"][3]["status"] = json!("completed");
        run["steps"][3]["metadata"][RECEIPT_FIELD] = receipt(SAID);
        if closed {
            run["status"] = json!("closed");
            run["steps"][2]["status"] = json!("skipped");
        }
    }

    struct Controller;

    #[async_trait::async_trait]
    impl Workers for Controller {
        async fn ensure(&self, _: &str, _: &std::path::Path) -> Result<Option<Value>> {
            bail!("a report never asks for a worker")
        }
        async fn stop(&self, _: &str) -> Result<Option<Value>> {
            Ok(Some(
                json!({ "run": RUN, "retirement": { "state": "local execution retired",
                        "session": { "job_uid": UID } } }),
            ))
        }
    }

    /// The flag belongs to a report, and a run ends one way.
    #[test]
    fn the_flag_goes_with_a_report_and_without_a_tenant_receipt() {
        use clap::Parser;
        let parse = |flags: &str| {
            let words = format!("boss dispatch e30d795b {flags}");
            crate::Cli::try_parse_from(words.split_whitespace()).map(|cli| match cli.command {
                crate::Commands::Dispatch { ending, .. } => ending.evidence_only,
                _ => panic!("expected dispatch"),
            })
        };
        let told = parse("--report --summary said --evidence-only why").expect("parses");
        assert_eq!(told.as_deref(), Some("why"));
        parse("--evidence-only why").expect_err("nothing is reported");
        parse(
            "--report --summary said --evidence-only why \
             --tenant-check-file f --tenant-branch b --tenant-sha s",
        )
        .expect_err("two endings");
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Door {
        Answers,
        Refuses,
        /// The acceptance commits and its close, or its answer, is lost.
        DiesAfterAccepting,
    }

    type Writes = Vec<(String, Value)>;

    /// `--report` against a jobs API that holds `run`: what it answered,
    /// its writes in order, and the run as left.
    async fn report(
        run: Value,
        door: Door,
        summary: &str,
        evidence: Option<&str>,
    ) -> (Result<()>, Writes, Value) {
        let held = Arc::new(Mutex::new(run));
        let h = held.clone();
        let (base, log) = serve(move |method, path, target, body| {
            let mut run = h.lock().unwrap();
            let is = |suffix: &str| path == format!("/api/jobs/{RUN}{suffix}");
            match method {
                "GET" if is("") => ("200 OK", run.to_string()),
                "GET" if path == "/api/agents" => (
                    "200 OK",
                    json!({ "data": [{ "id": "agent-claude", "aliases": ["claude@algedonic.dev"],
                                       "default_model": "opus-5[1m]" }], "total": 1 })
                    .to_string(),
                ),
                "PATCH" if is("/metadata") => {
                    for (key, value) in body.as_object().expect("an object") {
                        run["metadata"][key] = value.clone();
                    }
                    ("204 No Content", String::new())
                }
                "POST" if path == format!("/api/agent-runs/{RUN}/evidence-receipt") => match door {
                    Door::Refuses => (
                        "422 Unprocessable Entity",
                        json!({ "code": "delivery-recorded", "next": "its gate ends it" })
                            .to_string(),
                    ),
                    Door::DiesAfterAccepting => {
                        accept_into(&mut run, false);
                        ("500 Internal Server Error", "lost".into())
                    }
                    Door::Answers => {
                        accept_into(&mut run, true);
                        (
                            "200 OK",
                            json!({ "outcome": "accepted", "receipt": receipt(SAID) }).to_string(),
                        )
                    }
                },
                "POST" if path == "/api/agent-runs" => (
                    "200 OK",
                    json!({ "recorded": true, "run": { "run_id": RUN, "usd_micros": 0 } })
                        .to_string(),
                ),
                _ => ("404 Not Found", format!("unstubbed {method} {target}")),
            }
        })
        .await;
        let outcome = report_with_receipt_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            RUN,
            &Report {
                summary: summary.into(),
                spend_usd: None,
                tokens: None,
                meter: crate::dispatch::ReportMeter::Unavailable(None),
            },
            None,
            evidence,
            None,
            &Controller,
            "claude@algedonic.dev",
            "2026-12-07T18:13:00Z".parse().unwrap(),
        )
        .await;
        let calls = log.calls.lock().unwrap().clone();
        let writes = calls
            .into_iter()
            .filter(|(method, _, _)| method != "GET")
            .map(|(method, path, body)| {
                let what = match (method.as_str(), path.rsplit('/').next()) {
                    ("PATCH", _) if body.get("worker_retirement").is_some() => "retired",
                    ("PATCH", _) => "report",
                    ("POST", Some("evidence-receipt")) => "receipt",
                    ("POST", Some("agent-runs")) => "cost",
                    _ => "other",
                };
                (what.to_string(), body)
            })
            .collect();
        let left = held.lock().unwrap().clone();
        (outcome, writes, left)
    }

    fn names(writes: &Writes) -> Vec<&str> {
        writes.iter().map(|(what, _)| what.as_str()).collect()
    }

    /// The report, then the worker, then the receipt of those exact bytes
    /// naming the claim, then the cost row of a success.
    #[tokio::test]
    async fn an_evidence_only_report_ends_its_run_on_its_own_outcome() {
        let (outcome, writes, left) = report(building(), Door::Answers, SAID, Some(WHY)).await;
        outcome.expect("ends");
        assert_eq!(names(&writes), ["report", "retired", "receipt", "cost"]);
        assert_eq!(writes[0].1["report"], SAID);
        assert_eq!(
            writes[2].1,
            json!({ "parent_job": ITEM, "parent_step": STEP, "reason": WHY,
                    "report_sha256": sha256_hex(SAID.as_bytes()),
                    "resource_claim_id": "claim-1" })
        );
        assert_eq!(writes[3].1["outcome"], "success");
        assert_eq!(left["status"], "closed");
    }

    /// Whatever the lost answer left, the next --report finishes: the run
    /// with the flag and other words, or without it. It asks with the
    /// RECORDED receipt, and never writes over the report that receipt is
    /// a digest of.
    #[tokio::test]
    async fn a_report_cut_off_after_the_acceptance_is_finished_by_the_next_one() {
        let (outcome, writes, left) =
            report(building(), Door::DiesAfterAccepting, SAID, Some(WHY)).await;
        let why = format!("{:#}", outcome.expect_err("said, not hidden"));
        assert!(why.contains("again"), "{why}");
        assert_eq!(names(&writes), ["report", "retired", "receipt"]);
        assert_eq!(left["status"], "open");

        for evidence in [Some("other words"), None] {
            let (outcome, writes, done) =
                report(left.clone(), Door::Answers, "Other words.", evidence).await;
            outcome.expect("finishes");
            assert_eq!(
                names(&writes),
                ["report", "receipt", "cost"],
                "{evidence:?}"
            );
            assert!(writes[0].1.get("report").is_none(), "{:?}", writes[0]);
            let mut recorded = receipt(SAID);
            let fields = recorded.as_object_mut().expect("an object");
            fields.retain(|key, _| !["schema", "run"].contains(&key.as_str()));
            assert_eq!(writes[1].1, recorded, "{evidence:?}");
            assert_eq!(done["metadata"]["report"], SAID);
            assert_eq!(done["status"], "closed");
        }

        // A retry that fails again says so, though the run has an outcome.
        let (outcome, _, _) = report(left, Door::Refuses, SAID, Some(WHY)).await;
        outcome.expect_err("still open is not done");

        // Closed, only the cost row may be owed; without the flag nothing
        // asks the door again.
        let (outcome, writes, _) = report(accepted(true), Door::Answers, "Later.", None).await;
        outcome.expect("a closed run's report refreshes its record");
        assert_eq!(names(&writes), ["report", "cost"]);
        assert!(writes[0].1.get("report").is_none());
    }

    /// A refusal reaches the caller whole, the run still at work and no
    /// cost row claiming it ended.
    #[tokio::test]
    async fn a_refused_receipt_is_the_reports_answer() {
        let (outcome, writes, left) = report(building(), Door::Refuses, SAID, Some(WHY)).await;
        let why = format!("{:#}", outcome.expect_err("refused"));
        assert!(
            why.contains("delivery-recorded") && why.contains("its gate ends it"),
            "{why}"
        );
        assert_eq!(names(&writes), ["report", "retired", "receipt"]);
        assert_eq!(left["status"], "open");
    }

    /// A run that cannot end this way is refused before anything is
    /// written, and a report without the flag never asks the door.
    #[tokio::test]
    async fn the_flag_is_refused_before_any_write_and_its_absence_changes_nothing() {
        let with = |edit: &dyn Fn(&mut Value)| {
            let mut run = building();
            edit(&mut run);
            run
        };
        for (run, says) in [
            (
                with(&|run| run["metadata"]["profile"] = json!("analyst")),
                "profile `analyst`",
            ),
            (
                with(&|run| {
                    run["steps"][1]["status"] = json!("completed");
                    run["steps"][1]["metadata"]["result"] = json!("gated");
                }),
                "already reads `gated`",
            ),
            (
                with(&|run| {
                    run["steps"][3]["spec_slug"] = json!("landed");
                    run["steps"][3]["status"] = json!("completed");
                }),
                "already ended `landed`",
            ),
            (
                with(&|run| run["steps"][3]["spec_slug"] = json!("died")),
                "no `evidence-recorded` ending",
            ),
        ] {
            let (outcome, writes, _) = report(run, Door::Answers, SAID, Some(WHY)).await;
            let why = format!("{:#}", outcome.expect_err(says));
            assert!(why.contains(says), "{why}");
            assert!(writes.is_empty(), "{says}: {writes:?}");
        }
        let (outcome, writes, _) = report(building(), Door::Answers, SAID, None).await;
        outcome.expect("an ordinary early report");
        assert_eq!(names(&writes), ["report"]);
    }
}
