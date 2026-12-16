//! A REPORTED REVIEW RETURNS ITS CLAIM (backlog 2f659225).
//!
//! A pre-boarding reviewer's run is ended by no rule: the car's `review`
//! step completes when the car BOARDS, hours later or (on `changes`)
//! never, so `agent-run-delivers-when-its-step-is-done` has nothing to
//! fire on, and reviewer rule 6 has the reviewer complete `building` by
//! hand. Measured 2026-11-29: that hand was refused by the session's own
//! permission door on run 4d7bf9fc, its `--report` then retired the
//! worker and left `building` active, and it and run d39d895c each held
//! 2.5 vCPU of `host:w-1` and one `robots:opus` with no worker alive —
//! so the reviewer seat's next reviews were refused capacity by its own
//! finished work.
//!
//! `--report` is the one act every run performs, so, like the analyst's
//! backstop beside it, it ends what nothing else will — from the
//! evidence the delivery rule itself asks for (its `target_when`, held
//! equal below), never from the report's own say-so. The worker goes
//! FIRST and its retirement is read off the run: a claim returned under
//! a live worker is a worker nothing counts.

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::dispatch::BUILDING_SLUG;
use crate::dispatch_worker::{KEY as WORKER_KEY, RETIREMENT_KEY, Workers};

/// The verdict a pre-boarding reviewer's run records of the car it was
/// dispatched to. `None` for every other run: a builder is ended by its
/// gate, and a landed review by its own step completing.
fn recorded_verdict(run: &Value) -> Option<&Value> {
    let text = |p: &str| run.pointer(p).and_then(Value::as_str);
    let review = run.pointer(&format!("/metadata/{}", boss_jobs::car_release::REVIEW_KEY))?;
    let said = |key: &str| {
        review
            .get(key)
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
    };
    (text("/metadata/profile") == Some("reviewer")
        && text("/metadata/step") == Some(boss_jobs::car::REVIEW_SLUG)
        && said("verdict").is_some_and(|v| boss_jobs::car_release::VERDICTS.contains(&v))
        && said("car").is_some_and(|car| Some(car) == text("/metadata/packet"))
        && said("reviewed_sha").is_some()
        && said("at").is_some())
    .then_some(review)
}

/// The `building` this run's report would end: still open, and carrying
/// no result or the one written here — a hand's `refused` whose status
/// PUT failed is that hand's answer, never overwritten.
fn open_building(run: &Value) -> Option<&Value> {
    crate::envelope::steps(run)
        .into_iter()
        .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some(BUILDING_SLUG))
        .filter(|s| {
            matches!(
                s.get("status").and_then(Value::as_str),
                Some("ready" | "active")
            )
        })
        .filter(|s| {
            matches!(
                s.pointer("/metadata/result").and_then(Value::as_str),
                None | Some("delivered")
            )
        })
}

/// Has the run given up the worker it was bound to? A run that bound
/// none has. One that did must carry a retirement naming that same Job
/// by UID: a receipt of another worker says nothing of this one.
pub(crate) fn worker_given_up(run: &Value) -> bool {
    let text = |p: String| run.pointer(&p).and_then(Value::as_str);
    let Some(session) = run
        .pointer(&format!("/metadata/{WORKER_KEY}"))
        .filter(|s| !s.is_null())
    else {
        return true;
    };
    let bound = session.pointer("/native/job_uid").and_then(Value::as_str);
    let retired = format!("/metadata/{RETIREMENT_KEY}/retirement");
    bound.is_some()
        && bound == text(format!("{retired}/session/job_uid"))
        && text(format!("{retired}/state")) == Some("local execution retired")
}

/// The writes that end a reported reviewer's `building` as `delivered`:
/// its id, the merge-door body and the status PUT naming the claim it
/// holds. `None` unless the verdict is recorded, `building` is open and
/// the worker is given up.
fn delivery(run: &Value) -> Option<(String, Value, Value)> {
    let review = recorded_verdict(run)?;
    let building = open_building(run)?;
    if !worker_given_up(run) {
        return None;
    }
    let patch = json!({
        "result": "delivered",
        "delivered": {
            "packet": review.get("car"),
            "reviewed_sha": review.get("reviewed_sha"),
            "verdict": review.get("verdict"),
            "by": "boss dispatch --report",
        },
    });
    let put = boss_jobs::flow_resources::exiting(building, crate::dispatch::completed());
    Some((building.get("id")?.as_str()?.to_string(), patch, put))
}

/// End a reported reviewer's `building`, its worker first, and hand back
/// the run as it then stands. A run this does not apply to comes back
/// untouched, with no call made. A refusal is handed BACK rather than
/// raised: the report is already on the packet, and the rest of it (the
/// targets, the work profile) is still owed.
pub(crate) async fn end_at(
    workers: &dyn Workers,
    http: &crate::machine_http::MachineClient,
    base: &str,
    run_id: &str,
    run: Value,
    actor: &str,
) -> (Value, Option<anyhow::Error>) {
    if recorded_verdict(&run).is_none() || open_building(&run).is_none() {
        return (run, None);
    }
    match ended(workers, http, base, run_id, actor).await {
        Ok(after) => (after, None),
        Err(e) => (
            run,
            Some(e.context(format!(
                "run {run_id}'s review and report are recorded and its `{BUILDING_SLUG}` was NOT \
                 ended, so it still draws its claim; run --report again once the cause below is \
                 gone"
            ))),
        ),
    }
}

async fn ended(
    workers: &dyn Workers,
    http: &crate::machine_http::MachineClient,
    base: &str,
    run_id: &str,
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
    crate::dispatch_worker::retire_at(workers, http, base, run_id, actor)
        .await
        .context("retiring its worker")?;
    let held = read().await?;
    let Some((sid, patch, put)) = delivery(&held) else {
        // The rule or a hand ended it between the two reads.
        if crate::dispatch::building_result(&held).is_some() {
            return Ok(held);
        }
        bail!(
            "its `{WORKER_KEY}` is not answered by a `{RETIREMENT_KEY}` naming the same Job UID, \
             so its worker may still be running and its claim stays"
        );
    };
    let path = format!("/api/jobs/{run_id}/steps/{sid}");
    let wrote = match api(Method::PATCH, format!("{path}/metadata"), Some(patch)).await {
        Ok(_) => api(Method::PUT, path, Some(put)).await.map(|_| ()),
        Err(e) => Err(e),
    };
    let after = read().await?;
    match (wrote, crate::dispatch::building_result(&after)) {
        (_, Some(_)) => {
            eprintln!(
                "boss dispatch: run {} delivered — its verdict is recorded and its worker given \
                 up, so `{BUILDING_SLUG}` is ended and its claim freed",
                &run_id[..8.min(run_id.len())]
            );
            Ok(after)
        }
        (Err(e), None) => Err(e.context(format!("ending `{BUILDING_SLUG}` as delivered"))),
        (Ok(()), None) => Err(anyhow!(
            "`{BUILDING_SLUG}` reads back with no result after its writes were accepted"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use boss_jobs::flow_resources::{EXIT_CLAIM_KEY, TOKEN_KEY};
    use std::sync::{Arc, Mutex};

    const RUN: &str = "4d7bf9fc-e88b-42ba-9399-6933d413dc11";
    const CAR: &str = "777774ad-6300-4af7-897c-11fd602b6f6d";
    const UID: &str = "e7e933a5-63e5-4abd-947b-b3dd43b9e1ce";

    fn retirement(uid: &str) -> Value {
        json!({ "run": RUN, "session": "dev-build-6a86bf31513941b7",
            "retirement": { "state": "local execution retired", "session": { "job_uid": uid } } })
    }

    /// Run 4d7bf9fc as the record held it once reported.
    fn reported() -> Value {
        json!({ "id": RUN, "kind": "agent-run",
            "metadata": {
                "profile": "reviewer", "packet": CAR, "step": "review",
                "report": "HANDBACK: reviewer run 4d7bf9fc",
                "review": { "car": CAR, "branch": "feat/x", "reviewed_sha": "2".repeat(40),
                            "verdict": "release", "findings": "read",
                            "at": "2026-11-29T08:15:18Z" },
                "worker_session": { "run": RUN, "native": { "job_uid": UID } },
                "worker_retirement": retirement(UID),
            },
            "steps": [
                { "id": "r-building", "spec_slug": BUILDING_SLUG, "status": "active",
                  "metadata": { TOKEN_KEY: { "id": "claim-1" } } },
            ] })
    }

    /// Each fact is load-bearing: with any one missing or another's, the
    /// claim stays where it is.
    #[test]
    fn a_reported_review_returns_its_claim_only_on_its_verdict_and_its_retired_worker() {
        let (sid, patch, put) = delivery(&reported()).expect("ends");
        assert_eq!(sid, "r-building");
        assert_eq!(patch["result"], "delivered");
        assert_eq!(patch["delivered"]["packet"], CAR);
        assert_eq!(patch["delivered"]["verdict"], "release");
        assert_eq!(
            put,
            json!({ "status": "completed", EXIT_CLAIM_KEY: "claim-1" })
        );

        for (at, value) in [
            ("/metadata/profile", json!("builder")),
            ("/metadata/profile", json!("analyst")),
            ("/metadata/step", json!("landed-review")),
            ("/metadata/review", Value::Null),
            ("/metadata/review/verdict", json!("clean")),
            ("/metadata/review/car", json!("another-car")),
            ("/metadata/review/reviewed_sha", json!("")),
            ("/metadata/review/at", json!("")),
            ("/metadata/worker_retirement", Value::Null),
            ("/metadata/worker_retirement", retirement("another-job")),
            (
                "/metadata/worker_retirement/retirement/state",
                json!("retirement requested; execution disabled"),
            ),
            ("/metadata/worker_session/native", json!({})),
            ("/steps/0/status", json!("completed")),
            ("/steps/0/status", json!("skipped")),
            ("/steps/0/metadata/result", json!("refused")),
        ] {
            let mut run = reported();
            if at == "/steps/0/metadata/result" {
                run["steps"][0]["metadata"]["result"] = value.clone();
            } else {
                *run.pointer_mut(at).expect(at) = value.clone();
            }
            assert!(delivery(&run).is_none(), "{at} = {value}");
        }

        // A review that bound no worker has none to give up, and a
        // half-written ending is finished rather than refused.
        let mut run = reported();
        run["metadata"]["worker_session"] = Value::Null;
        run["metadata"]["worker_retirement"] = Value::Null;
        assert!(delivery(&run).is_some(), "bound no worker");
        let mut run = reported();
        run["steps"][0]["metadata"]["result"] = json!("delivered");
        assert!(delivery(&run).is_some(), "the PUT was refused once");
    }

    /// ONE FACT, TWO FILES (CLAUDE.md 9a): what this asks of a reviewer
    /// is what the delivery rule's `target_when` asks, judged by the
    /// rule's own expression language.
    #[test]
    fn the_verdict_asked_for_is_the_delivery_rules() {
        use boss_dispatcher::rules::expr;
        let path = boss_testing::repo_root()
            .join("infra/dispatcher/rules/agent-run-delivers-when-its-step-is-done.toml");
        let text = std::fs::read_to_string(&path).expect("the rule is authored");
        let rule: toml::Value = toml::from_str(&text).expect("the rule parses");
        let source: String = serde_json::from_str(
            rule["rule"][0]["do"][0]["args"]["target_when"]
                .as_str()
                .expect("target_when"),
        )
        .expect("a string literal");
        let predicate = expr::parse(&source).expect("it parses");
        for (at, value) in [
            ("/metadata/review/verdict", json!("release")),
            ("/metadata/review/verdict", json!("changes")),
            ("/metadata/review/verdict", json!("clean")),
            ("/metadata/review/verdict", json!("")),
            ("/metadata/review/car", json!("another-car")),
            ("/metadata/review/reviewed_sha", json!("")),
            ("/metadata/review/at", json!("")),
        ] {
            let mut run = reported();
            *run.pointer_mut(at).expect(at) = value.clone();
            let rules = expr::eval(
                &predicate,
                &expr::Context {
                    payload: &run,
                    helpers: &expr::NoHelpers,
                },
            )
            .expect("it evaluates");
            assert_eq!(
                rules,
                expr::Value::Bool(recorded_verdict(&run).is_some()),
                "{at} = {value}"
            );
        }
    }

    /// A controller that answers what it is given, or refuses.
    struct Controller(std::result::Result<Option<Value>, &'static str>);

    #[async_trait::async_trait]
    impl Workers for Controller {
        async fn ensure(&self, _: &str, _: &std::path::Path) -> Result<Option<Value>> {
            bail!("a report never asks for a worker")
        }
        async fn stop(&self, _: &str) -> Result<Option<Value>> {
            self.0.clone().map_err(|e| anyhow!(e))
        }
    }

    /// The run's doors, stateful: the two merge doors and the step PUT,
    /// each write logged in order.
    async fn doors(run: Value, put_refused: bool) -> (String, Arc<Mutex<(Value, Vec<String>)>>) {
        use axum::extract::State;
        use axum::routing::{get, patch, put};
        use axum::{Json, Router, http::StatusCode};
        type Held = Arc<Mutex<(Value, Vec<String>)>>;
        fn merge(into: &mut Value, body: &Value) {
            for (k, v) in body.as_object().expect("an object") {
                into[k] = v.clone();
            }
        }
        let held: Held = Arc::new(Mutex::new((run, Vec::new())));
        let app = Router::new()
            .route(
                &format!("/api/jobs/{RUN}"),
                get(|State(h): State<Held>| async move { Json(h.lock().unwrap().0.clone()) }),
            )
            .route(
                &format!("/api/jobs/{RUN}/metadata"),
                patch(|State(h): State<Held>, Json(b): Json<Value>| async move {
                    let mut h = h.lock().unwrap();
                    merge(&mut h.0["metadata"], &b);
                    h.1.push("retired".into());
                    StatusCode::NO_CONTENT
                }),
            )
            .route(
                &format!("/api/jobs/{RUN}/steps/r-building/metadata"),
                patch(|State(h): State<Held>, Json(b): Json<Value>| async move {
                    let mut h = h.lock().unwrap();
                    merge(&mut h.0["steps"][0]["metadata"], &b);
                    h.1.push("evidence".into());
                    StatusCode::NO_CONTENT
                }),
            )
            .route(
                &format!("/api/jobs/{RUN}/steps/r-building"),
                put(
                    move |State(h): State<Held>, Json(b): Json<Value>| async move {
                        let mut h = h.lock().unwrap();
                        h.1.push(format!("put {}", b[EXIT_CLAIM_KEY]));
                        if put_refused {
                            return (StatusCode::CONFLICT, "resource-lease-expired")
                                .into_response();
                        }
                        h.0["steps"][0]["status"] = b["status"].clone();
                        Json(h.0["steps"][0].clone()).into_response()
                    },
                ),
            )
            .with_state(held.clone());
        use axum::response::IntoResponse;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}"), held)
    }

    /// The order and each refusal. The claim goes back after the worker,
    /// and whatever stops that is handed back naming the claim it left.
    #[tokio::test]
    async fn the_claim_goes_back_after_the_worker_and_every_refusal_keeps_it() {
        let alive = || {
            let mut run = reported();
            run["metadata"]
                .as_object_mut()
                .expect("metadata")
                .remove("worker_retirement");
            run
        };
        let ok = || Controller(Ok(Some(retirement(UID))));
        let http = crate::sor_client::machine_client().unwrap();
        for (case, workers, refused, writes, says) in [
            (
                "retired",
                ok(),
                false,
                vec!["retired", "evidence", "put \"claim-1\""],
                None,
            ),
            (
                "controller refuses",
                Controller(Err("dev worker REFUSED: lock held")),
                false,
                vec![],
                Some("lock held"),
            ),
            (
                "another worker's receipt",
                Controller(Ok(Some(retirement("another-job")))),
                false,
                vec!["retired"],
                Some("same Job UID"),
            ),
            (
                "the route keeps no worker and the run names one",
                Controller(Ok(None)),
                false,
                vec![],
                Some("same Job UID"),
            ),
            (
                "the exit is refused",
                ok(),
                true,
                vec!["retired", "evidence", "put \"claim-1\""],
                Some("resource-lease-expired"),
            ),
        ] {
            let (base, held) = doors(alive(), refused).await;
            let (after, unended) =
                end_at(&workers, &http, &base, RUN, alive(), "claude@algedonic.dev").await;
            assert_eq!(held.lock().unwrap().1, writes, "{case}");
            match says {
                None => {
                    assert!(unended.is_none(), "{case}: {unended:?}");
                    assert_eq!(after["steps"][0]["status"], "completed", "{case}");
                }
                Some(says) => {
                    let why = format!("{:#}", unended.expect(case));
                    assert!(why.contains(says), "{case}: {why}");
                    assert!(why.contains("still draws its claim"), "{case}: {why}");
                }
            }
        }

        // A run it does not apply to: no call at all, the worker's
        // included — a builder's report must not end its run early.
        let mut builder = alive();
        builder["metadata"]["profile"] = json!("builder");
        let (base, held) = doors(builder.clone(), false).await;
        let (after, unended) = end_at(
            &ok(),
            &http,
            &base,
            RUN,
            builder.clone(),
            "claude@algedonic.dev",
        )
        .await;
        assert_eq!((after, unended.is_none()), (builder, true));
        assert!(held.lock().unwrap().1.is_empty());
    }
}
