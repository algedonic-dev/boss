//! Read-only evidence for the departed-operator fallback (0c35b081).
//! A writable editor projection cannot vouch for independence.

use super::*;
use crate::car::{BUILT_BY, GATE, GATE_SLUG, find_step, parse_receipt};
use crate::car_editor::{EDITORS, EDITORS_KEPT};
use crate::conditional_metadata::Receipt;
use crate::eligibility::AGENT_RUN;

// The auto-park handler is the only authority for the append; its existing
// conditional receipt holds both the judged prefix and the persisted list.
const AUTO_PARK: &str = "automation:rule:auto-park-on-gate-green";
const HISTORY_LIMIT: i64 = 128;

fn unread() -> Refusal {
    forbidden("the car does not carry complete corroborated build and repair history")
}

fn heads_and_editors(list: &[Value]) -> Option<Vec<(&str, &str)>> {
    list.iter()
        .map(|entry| {
            let editor = entry.get("actor")?.as_str()?.trim();
            let head = entry.get("sha")?.as_str()?;
            let kind = entry.get("kind")?.as_str()?;
            (!editor.is_empty()
                && matches!(kind, "build" | "repair")
                && car_release::reviewed_head_matches(head, head) == Some(true))
            .then_some((head, editor))
        })
        .collect()
}

fn holds_full_lineage(receipts: &[Receipt], car: &Job, list: &[Value]) -> bool {
    if list.is_empty() || list.len() >= EDITORS_KEPT || receipts.len() != list.len() {
        return false;
    }
    // Index by prefix length, not request timestamps. A duplicate,
    // alternate prefix or reassignment leaves a link unverifiable.
    let mut ordered: Vec<_> = receipts.iter().collect();
    ordered.sort_unstable_by_key(|receipt| {
        receipt.job.metadata[EDITORS].as_array().map_or(0, Vec::len)
    });
    ordered.into_iter().enumerate().all(|(index, receipt)| {
        let prefix = &list[..=index];
        let prior = if index == 0 {
            Expected {
                present: false,
                value: Value::Null,
            }
        } else {
            Expected {
                present: true,
                value: json!(&list[..index]),
            }
        };
        receipt.job_id == car.id
            && receipt.job.id == car.id
            && receipt.job.kind == car.kind
            && receipt.actor == AUTO_PARK
            && receipt.command.expected.get(EDITORS) == Some(&prior)
            && receipt
                .command
                .patch
                .get(EDITORS)
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                == Some(prefix)
            && receipt.job.metadata[EDITORS].as_array().map(Vec::as_slice) == Some(prefix)
    })
}

fn agrees_with_gate_history(
    events: &[boss_core::event::Event],
    packet: &Value,
    step: &Step,
    heads: &[&str],
) -> bool {
    let Some(first_gate) = find_step(packet, GATE_SLUG, GATE) else {
        return false;
    };
    let Some(first) = first_gate
        .pointer("/metadata/receipt")
        .and_then(parse_receipt)
    else {
        return false;
    };
    let Some(first_head) = first.get("head").and_then(Value::as_str) else {
        return false;
    };
    if first_gate["status"] != "completed"
        || first["verdict"] != "green"
        || events
            .first()
            .is_none_or(|event| event.source != "jobs" || event.kind != crate::events::JOB_CREATED)
        || events.len() as i64 >= HISTORY_LIMIT
    {
        return false;
    }
    let mut seen = vec![first_head.to_owned()];
    let mut release_seen = false;
    let mut original_seen = false;
    let release_step = step.id.to_string();
    for event in events {
        if event.source != "jobs" {
            continue;
        }
        if event.kind == crate::events::STEP_UPDATED {
            if event.payload["id"] == release_step {
                release_seen = event.payload["metadata"][RELEASE] == step.metadata[RELEASE];
            }
            if event.payload["id"] == first_gate["id"]
                && event.payload["status"] == "completed"
                && event.payload["_actor"] == AUTO_PARK
                && event.payload["metadata"]["receipt"] == first_gate["metadata"]["receipt"]
            {
                original_seen = true;
            }
        }
        if !matches!(
            event.kind.as_str(),
            crate::events::JOB_CREATED | crate::events::JOB_UPDATED
        ) {
            continue;
        }
        let Some(md) = event.payload["metadata"].as_object() else {
            return false;
        };
        let head = match md.get("regate_receipt") {
            None if seen.len() == 1 => first_head.to_owned(),
            Some(receipt) => {
                let Some(receipt) = parse_receipt(receipt).filter(|r| r["verdict"] == "green")
                else {
                    return false;
                };
                let Some(head) = receipt["head"].as_str() else {
                    return false;
                };
                head.to_owned()
            }
            None => return false,
        };
        if seen.last() != Some(&head) {
            if event.payload["_actor"] != AUTO_PARK {
                return false;
            }
            seen.push(head);
        }
    }
    let selected = crate::car::select_receipt(packet);
    original_seen
        && release_seen
        && selected.as_ref().is_some_and(|receipt| {
            receipt["verdict"] == "green" && receipt["head"].as_str() == heads.last().copied()
        })
        && seen.iter().map(String::as_str).eq(heads.iter().copied())
}

pub(super) async fn independent<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    car: &Job,
    packet: &Value,
    step: &Step,
    rows: &[Value],
    by: &str,
) -> Result<(), Refusal> {
    let list = car.metadata[EDITORS]
        .as_array()
        .filter(|list| !list.is_empty() && list.len() < EDITORS_KEPT)
        .ok_or_else(unread)?;
    let editors = heads_and_editors(list).ok_or_else(unread)?;
    let latest = editors.last().map(|(head, _)| *head);
    if step.metadata[RELEASE]["verdict"] != "release"
        || step.metadata[RELEASE]["sha"].as_str() != latest
    {
        return Err(unread());
    }
    let receipts = state
        .jobs
        .conditional_field_receipts(&car.id, AUTO_PARK, EDITORS, EDITORS_KEPT as i64)
        .await
        .map_err(|_| unavailable("the car editor receipts could not be read"))?;
    if !holds_full_lineage(&receipts, car, list) {
        return Err(unread());
    }
    let events = state
        .jobs
        .drained_events_for_job(car, HISTORY_LIMIT)
        .await
        .map_err(|_| unavailable("the car's gate history could not be read"))?
        .ok_or_else(|| {
            unavailable("the car's gate history and current record are not yet corroborated")
        })?;
    let heads: Vec<_> = editors.iter().map(|(head, _)| *head).collect();
    if !agrees_with_gate_history(&events, packet, step, &heads) {
        return Err(unread());
    }
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        for (entry, (_, editor)) in list.iter().zip(&editors) {
            // A manual gate opener is a useful name on the yard, but
            // does not certify who edited the source. A run's ordinary
            // agent metadata also cannot substitute for its signer.
            let id = entry["run"]
                .as_str()
                .and_then(parse_job_id)
                .ok_or_else(unread)?;
            let run = state
                .jobs
                .get_job(&id)
                .await
                .map_err(|_| unavailable("the car's editor run could not be read"))?
                .filter(|run| run.kind == "agent-run")
                .ok_or_else(unread)?;
            let signer = run.metadata[crate::opened_by::OPENED_BY_KEY]
                .as_str()
                .ok_or_else(unread)?;
            let declared = run.metadata["agent"].as_str().ok_or_else(unread)?;
            let verified = canonical(rows, signer)?;
            if verified != canonical(rows, editor)? || verified != canonical(rows, declared)? {
                return Err(unread());
            }
        }
        Ok(())
    })
    .await
    .map_err(|_| unavailable("the car's editor runs did not answer within the read bound"))??;

    // Other builder fields can only disqualify a caller. They cannot
    // stand in for a missing authenticated editor receipt.
    let mut names: Vec<_> = editors.into_iter().map(|(_, editor)| editor).collect();
    if let Some(builder) = car.metadata.get(BUILT_BY) {
        names.push(builder.as_str().ok_or_else(unread)?);
    }
    let run = if let Some(run) = car.metadata.get(AGENT_RUN) {
        let run = run.as_str().and_then(parse_job_id).ok_or_else(unread)?;
        state
            .jobs
            .get_job(&run)
            .await
            .map_err(|_| unavailable("the car's builder run could not be read"))?
            .filter(|run| run.kind == "agent-run")
            .ok_or_else(unread)
            .map(Some)?
    } else {
        None
    };
    if let Some(run) = &run {
        names.push(run.metadata["agent"].as_str().ok_or_else(unread)?);
    }
    for editor in names {
        let editor = canonical(rows, editor)?;
        if !has_stable_spelling(&editor) {
            return Err(unread());
        }
        if editor == by {
            return Err(forbidden(
                "an agent who built or repaired this car cannot lift this stop",
            ));
        }
    }
    Ok(())
}
