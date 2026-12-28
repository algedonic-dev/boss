//! What a car standing AT its gate says of that gate, in the text every
//! section prints for a packet the car carries (backlog 801aa00a).
//!
//! WHY. `carried_items` printed the title of the car's first open step,
//! and the gate step is titled for its END: on 2026-12-01 MY WORK read
//! `IN FLIGHT (car fix/skip-guest-surface-open-writes at Green, and
//! observed working)` for a car whose only gate-run, d9802187, had closed
//! failed two weeks before, and three more cars read the same. A step not
//! yet reached is never named by its title here; the gate's verdict is.
//!
//! THE GATE-RUN IS READ, not only the car. A red hands the car's gate
//! step back with `last_verdict`, but a machine relaunch of a lost gate
//! restamps nothing on the car until it is green (`car::green_binding`),
//! so a car can say `lost` while its relaunch runs or has failed. The
//! newest gate-run on the branch is the verdict; what the step records is
//! said beside it when it names another run, and instead of it, as a
//! record, when the read failed.

use boss_jobs::car;
use serde_json::{Value, json};
use std::collections::BTreeMap;

use super::md_str;
use crate::gate::measurement;

/// The newest gate-run of each branch read, or why it could not be read.
/// `Ok(None)` is a read that answered no gate-run.
pub(crate) type GateReads = BTreeMap<String, Result<Option<Value>, String>>;

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn id8(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

/// The car's gate step while the car stands at it: handed over and
/// neither finished nor skipped. `None` for a car still at build, whose
/// gate is pending, and for one past its gate.
pub(super) fn at_gate(c: &Value) -> Option<&Value> {
    car::find_step(c, car::GATE_SLUG, car::GATE)
        .filter(|s| matches!(text(s, "status"), "ready" | "active"))
}

/// The newest gate-runs on `branch`, with their steps' metadata: a verdict
/// is on one of them. More than one, so a measurement does not hide the
/// car's own gate behind it.
fn newest_query(branch: &str) -> String {
    let doc = json!({ "branch": branch }).to_string();
    format!(
        "/api/jobs?kind=gate-run&full=true&metadata={}&order=newest&limit={}",
        percent_encoding::utf8_percent_encode(&doc, crate::job::QUERY_VALUE),
        measurement::NEWEST
    )
}

/// The newest gate-run of every open car that carries an item and stands
/// at its gate: one read per branch, four of them measured 2026-12-01. A
/// failed read is that branch's answer and stops nothing.
pub(crate) async fn read<F, Fut>(cars: &[Value], get: F) -> GateReads
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Option<Value>>>,
{
    let mut out = GateReads::new();
    for c in cars {
        let branch = md_str(c, "branch");
        let carries = [car::BACKLOG_ITEM, car::PARTIAL_ITEM]
            .iter()
            .any(|k| !md_str(c, k).is_empty());
        if text(c, "status") != "open"
            || !carries
            || branch.is_empty()
            || at_gate(c).is_none()
            || out.contains_key(branch)
        {
            continue;
        }
        let answer = get(newest_query(branch))
            .await
            .and_then(crate::train::rows)
            .map_err(|e| format!("{e:#}"))
            .and_then(|rows| newest(rows, branch));
        out.insert(branch.to_string(), answer);
    }
    out
}

/// The newest row of [`newest_query`]'s answer that is no measurement.
/// Re-read off the row: a server that ignored `metadata=` answers another
/// branch's gate-run. A page of measurements alone is unread, not none.
fn newest(rows: Vec<Value>, branch: &str) -> Result<Option<Value>, String> {
    match measurement::newest_word(&rows) {
        None if rows.len() < measurement::NEWEST => Ok(None),
        None => Err(format!(
            "its newest {} gate-runs are all measurements",
            rows.len()
        )),
        Some(run)
            if text(run, "kind") == "gate-run"
                && md_str(run, "branch") == branch
                && !text(run, "id").is_empty() =>
        {
            boss_jobs::stranded::delivery(&run["metadata"])
                .map(|()| Some(run.clone()))
                .map_err(|why| format!("gate-run {}: {why}", id8(text(run, "id"))))
        }
        Some(_) => Err("the read answered a row that is not this branch's gate-run".to_string()),
    }
}

/// The car's gate, as its newest gate-run says it: `GATE FAILED` (or
/// green, lost, refused, withdrawn) with the gate-run, pending, not
/// gated, or UNREAD with why.
///
/// NOT GATED TAKES BOTH RECORDS. An empty answer is also what a denied
/// read gives, so the car's own step must agree that no gate-run holds
/// it; a step that names one, or that was read without its metadata (a
/// slim row), leaves the gate unread.
pub(super) fn state(c: &Value, gate: &Value, reads: &GateReads) -> String {
    let branch = md_str(c, "branch");
    let recorded = |key: &str| {
        gate.pointer(&format!("/metadata/{}/{key}", car::LAST_VERDICT))
            .and_then(Value::as_str)
            .unwrap_or("")
    };
    let (last_run, last_verdict) = (recorded(car::GATE_RUN), recorded("verdict"));
    // What the step records of a gate-run other than the one just named.
    let beside = |named: &str| match last_verdict.is_empty() || last_run == named {
        true => String::new(),
        false => format!(
            "; its gate step records {last_verdict}, gate-run {}",
            id8(last_run)
        ),
    };
    let unread = |why: &str| {
        format!(
            "IN FLIGHT (car {branch}, gate UNREAD: {}{})",
            super::clipped(why),
            beside("")
        )
    };
    match reads.get(branch) {
        Some(Ok(Some(run))) => {
            let (id, status) = (text(run, "id"), text(run, "status"));
            match boss_jobs::flake::verdict(run) {
                Some(verdict) => format!(
                    "GATE {} (car {branch}, gate-run {}{})",
                    verdict.to_uppercase(),
                    id8(id),
                    beside(id)
                ),
                None if status == "open" => format!(
                    "IN FLIGHT (car {branch}, gate pending: gate-run {} has no verdict yet{})",
                    id8(id),
                    beside(id)
                ),
                None => unread(&format!(
                    "gate-run {} is {status} with no verdict recorded",
                    id8(id)
                )),
            }
        }
        Some(Ok(None)) => match gate.get("metadata") {
            None | Some(Value::Null) => unread(
                "no gate-run answered for its branch, and its gate step was read without metadata",
            ),
            Some(md) => match text(md, car::GATE_RUN).trim() {
                "" => format!(
                    "IN FLIGHT (car {branch}, not gated: no gate-run on its branch or its gate \
                     step)"
                ),
                held => unread(&format!(
                    "no gate-run answered for its branch, and its gate step names gate-run {}",
                    id8(held)
                )),
            },
        },
        Some(Err(why)) => unread(why),
        None => unread("its gate-runs were not read"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orient::carried_items;

    const ITEM: &str = "315edfab-75bd-4b12-b545-83f148867c34";
    const RUN: &str = "d9802187-4992-4f34-b6f1-0fde21b283fe";
    const RELAUNCH: &str = "fc5d6d2e-0000-4000-8000-000000000000";
    const BRANCH: &str = "fix/skip-guest-surface-open-writes";

    /// Car 1094347e as the system of record serves it: build handed in,
    /// the gate step READY again behind its red, review still pending.
    fn at_its_gate(status: &str, md: Value) -> Value {
        json!({
            "id": "1094347e-bdd9-46bc-aae2-e3853cdf33bc", "kind": "ship-a-change",
            "status": "open",
            "metadata": { "branch": BRANCH, "backlog_item": ITEM },
            "steps": [
                { "spec_slug": "build", "title": "Build it", "status": "completed" },
                { "spec_slug": "gate", "title": car::GATE, "status": status, "metadata": md },
                { "spec_slug": "review", "title": "Open for review", "status": "pending" }
            ]
        })
    }

    fn handed_back(verdict: &str) -> Value {
        json!({ "gate_run": RUN, "last_verdict": { "gate_run": RUN, "verdict": verdict } })
    }

    fn gate_run(id: &str, status: &str, verdict: Option<&str>) -> Value {
        let md = verdict.map_or(json!({}), |v| json!({ "verdict": v }));
        json!({
            "id": id, "kind": "gate-run", "status": status, "metadata": { "branch": BRANCH },
            "steps": [{ "spec_slug": "record-verdict", "metadata": md }]
        })
    }

    /// The whole path as `boss orient` runs it: the read, then the text
    /// MY WORK prints for the item, for whatever the branch query answers.
    async fn said(car: Value, answer: anyhow::Result<Option<Value>>) -> String {
        let cars = vec![car];
        let answer = std::sync::Mutex::new(Some(answer));
        let reads = read(&cars, |path| {
            assert_eq!(path, newest_query(BRANCH));
            let one = answer.lock().unwrap().take().expect("one read per branch");
            async move { one }
        })
        .await;
        carried_items(&cars, &reads, &[]).whole[ITEM].clone()
    }

    fn page(rows: &[Value]) -> anyhow::Result<Option<Value>> {
        Ok(Some(json!({ "data": rows, "total": rows.len() })))
    }

    /// THE MEASURED CASE: a READY gate behind a failed receipt reads as
    /// failed, with the packet, and never as the step's title.
    #[tokio::test]
    async fn a_ready_gate_with_a_failed_receipt_reads_as_failed_with_its_packet() {
        let state = said(
            at_its_gate("ready", handed_back("failed")),
            page(&[gate_run(RUN, "closed", Some("failed"))]),
        )
        .await;
        assert_eq!(
            state,
            "GATE FAILED (car fix/skip-guest-surface-open-writes, gate-run d9802187)"
        );
        assert!(!state.contains(car::GATE), "{state}");
    }

    /// A measurement launched since is no word on the car (review a364d8bb
    /// F1): the gate behind it is named, and with none behind it the car
    /// is not gated. A page of measurements alone cannot say which.
    #[tokio::test]
    async fn a_measurement_is_never_the_cars_gate() {
        let measured = |verdict: &str| {
            let mut run = gate_run(RELAUNCH, "closed", Some(verdict));
            run["metadata"] = crate::gate::measurement::accepted(BRANCH, &"a".repeat(40));
            run
        };
        for reading in ["green", "failed", "lost"] {
            let red = gate_run(RUN, "closed", Some("failed"));
            assert_eq!(
                said(
                    at_its_gate("ready", handed_back("failed")),
                    page(&[measured(reading), red])
                )
                .await,
                "GATE FAILED (car fix/skip-guest-surface-open-writes, gate-run d9802187)",
                "{reading}"
            );
            let alone = said(at_its_gate("ready", json!({})), page(&[measured(reading)])).await;
            assert!(alone.contains("not gated"), "{reading}: {alone}");
            let full = vec![measured(reading); crate::gate::measurement::NEWEST];
            let full = said(at_its_gate("ready", json!({})), page(&full)).await;
            assert!(full.contains("gate UNREAD"), "{reading}: {full}");
        }
        // Nor is a green whose record says two purposes the car's green
        // (review ef4e3a03 F1): it is named, never printed as one.
        for md in crate::gate::measurement::unclear(BRANCH, &"a".repeat(40)) {
            let mut run = gate_run(RELAUNCH, "closed", Some("green"));
            run["metadata"] = md;
            let state = said(at_its_gate("ready", json!({})), page(&[run])).await;
            assert!(state.contains("gate UNREAD"), "{state}");
            assert!(state.contains(&RELAUNCH[..8]), "{state}");
        }
    }

    #[tokio::test]
    async fn a_running_gate_reads_as_pending_and_an_unlaunched_one_as_not_gated() {
        let held = json!({ "gate_run": RUN });
        assert_eq!(
            said(
                at_its_gate("active", held),
                page(&[gate_run(RUN, "open", None)])
            )
            .await,
            "IN FLIGHT (car fix/skip-guest-surface-open-writes, gate pending: gate-run d9802187 \
             has no verdict yet)"
        );
        assert_eq!(
            said(at_its_gate("ready", json!({})), page(&[])).await,
            "IN FLIGHT (car fix/skip-guest-surface-open-writes, not gated: no gate-run on its \
             branch or its gate step)"
        );
    }

    /// A lost gate's relaunch restamps nothing on the car, so the car's
    /// own record lags it: the newest run is the verdict, and the step's
    /// record is named beside it.
    #[tokio::test]
    async fn a_relaunch_is_the_newest_gate_whatever_the_car_still_records() {
        let lost = at_its_gate("ready", handed_back("lost"));
        assert_eq!(
            said(lost.clone(), page(&[gate_run(RELAUNCH, "open", None)])).await,
            "IN FLIGHT (car fix/skip-guest-surface-open-writes, gate pending: gate-run fc5d6d2e \
             has no verdict yet; its gate step records lost, gate-run d9802187)"
        );
        assert_eq!(
            said(lost, page(&[gate_run(RELAUNCH, "closed", Some("failed"))])).await,
            "GATE FAILED (car fix/skip-guest-surface-open-writes, gate-run fc5d6d2e; its gate \
             step records lost, gate-run d9802187)"
        );
    }

    /// A read that fails, answers nothing, answers another branch's run,
    /// or answers empty for a car whose step names a gate-run, is UNREAD:
    /// never pending, never not gated. What the step records stays on the
    /// line, as a record.
    #[tokio::test]
    async fn a_gate_that_cannot_be_read_says_so_and_keeps_what_the_step_records() {
        let mut other = gate_run(RUN, "open", None);
        other["metadata"]["branch"] = json!("fix/another");
        for (answer, why) in [
            (Err(anyhow::anyhow!("HTTP 503")), "HTTP 503"),
            (Ok(None), "answered no JSON body"),
            (page(&[other]), "not this branch's gate-run"),
            (page(&[]), "its gate step names gate-run d9802187"),
            (
                page(&[gate_run(RUN, "closed", None)]),
                "gate-run d9802187 is closed with no verdict recorded",
            ),
        ] {
            let state = said(at_its_gate("ready", handed_back("failed")), answer).await;
            assert!(
                state.starts_with(
                    "IN FLIGHT (car fix/skip-guest-surface-open-writes, gate UNREAD: "
                ) && state.contains(why)
                    && state.ends_with("; its gate step records failed, gate-run d9802187)"),
                "{why}: {state}"
            );
        }
        // A slim row's step carries no metadata: absence there is no fact.
        let mut slim = at_its_gate("ready", json!({}));
        slim["steps"][1].as_object_mut().unwrap().remove("metadata");
        let state = said(slim, page(&[])).await;
        assert!(state.contains("gate UNREAD"), "{state}");
        assert!(state.contains("read without metadata"), "{state}");
        // And a caller that read no gates does not claim one.
        let cars = [at_its_gate("active", json!({ "gate_run": RUN }))];
        let state = &carried_items(&cars, &GateReads::new(), &[]).whole[ITEM];
        assert!(state.contains("its gate-runs were not read"), "{state}");
    }

    /// Only a car at its gate costs a read: a build, a parked car, a
    /// closed one and one that carries no item ask nothing, and keep the
    /// text they had.
    #[tokio::test]
    async fn only_a_car_standing_at_its_gate_is_read() {
        let mut building = at_its_gate("pending", json!({}));
        building["steps"][0]["status"] = json!("active");
        let mut parked = at_its_gate("completed", handed_back("green"));
        parked["steps"][2]["status"] = json!("ready");
        let mut closed = at_its_gate("ready", handed_back("failed"));
        closed["status"] = json!("closed");
        let mut no_item = at_its_gate("ready", handed_back("failed"));
        no_item["metadata"]["backlog_item"] = Value::Null;
        let cars = [building.clone(), parked.clone(), closed, no_item];
        let reads = read(
            &cars,
            |path| async move { panic!("unexpected read: {path}") },
        )
        .await;
        assert!(reads.is_empty());
        for (car, at) in [(building, "Build it"), (parked, "Open for review")] {
            assert_eq!(
                carried_items(&[car], &reads, &[]).whole[ITEM],
                format!("IN FLIGHT (car {BRANCH} at {at})")
            );
        }
    }
}
