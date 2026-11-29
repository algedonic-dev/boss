//! Versioned reciprocal LINK/receipt facts alongside unchanged state facts.
//! Historical comparison tokens validate the original decision only;
//! they never become rebuilt concurrency tokens or present ownership.
use super::{EVENT, LINK_EVENT, Link, Receipt};
use crate::{packet_translation::Request, port::JobsError};
use boss_core::event::Event;
use boss_core::job::{Job, Step};
use boss_events::replay::ReplayEvent;
use chrono::{DateTime, Utc};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

#[cfg(test)]
#[path = "replay_tests.rs"]
mod tests;

fn decode<T: serde::de::DeserializeOwned>(event: &ReplayEvent) -> Result<T, String> {
    let mut body = event.payload.clone();
    // Envelope evidence is independently checked. No arbitrary state
    // or metadata key is reserved, stripped or interpreted as a link.
    if let Some(body) = body.as_object_mut() {
        for key in ["_actor", "_partition", "_simulated"] {
            body.remove(key);
        }
    }
    serde_json::from_value(body).map_err(|e| e.to_string())
}

/// Receipt contract 1 allowed an omitted or null opened_at in the
/// retained JOB_CREATED body. Compare the complete row at the command's
/// recorded instant, then reconstruct the exact normalized sibling.
/// Changing today's admission checks cannot change this comparison.
fn receipt_v1_successor_birth(
    request: &Request,
    opened_at: DateTime<Utc>,
) -> Result<Event, JobsError> {
    // The command validator has already checked the single birth and the
    // presence of a recorded admission instant on the successor row.
    let invalid = |why: &str| JobsError::Storage(format!("admission birth: {why}"));
    let mut birth = request.successor_job_events[0].clone();
    let payload = birth
        .payload
        .as_object_mut()
        .ok_or_else(|| invalid("JOB_CREATED payload must be an object"))?;
    let mut fact: Job = serde_json::from_value(serde_json::Value::Object(payload.clone()))
        .map_err(|_| invalid("JOB_CREATED payload must be a replayable job"))?;
    let original_at = fact.opened_at;
    if original_at.is_some_and(|original_at| original_at != opened_at) {
        return Err(invalid(
            "JOB_CREATED opened_at contradicts the admitted row",
        ));
    }
    fact.opened_at = Some(opened_at);
    if fact != request.translation.successor {
        return Err(invalid("JOB_CREATED contradicts the admitted row"));
    }
    if original_at.is_none() {
        payload.insert(
            "opened_at".into(),
            serde_json::to_value(opened_at)
                .map_err(|_| invalid("JOB_CREATED opened_at cannot be encoded"))?,
        );
    }
    Ok(birth)
}

pub(crate) fn read(events: &[ReplayEvent]) -> Result<HashMap<Uuid, Receipt>, String> {
    let mut by_id = HashMap::new();
    for event in events {
        if by_id.insert(event.event_id, event).is_some() {
            return Err("duplicate immutable translation event identity".into());
        }
    }
    let mut links = HashMap::new();
    for event in events.iter().filter(|event| event.kind == LINK_EVENT) {
        let link: Link = decode(event)?;
        if link.contract_version != 1
            || link.receipt_event_id.is_nil()
            || link.command_id.is_nil()
            || link.receipt_event_id == event.event_id
            || event
                .payload
                .get("_actor")
                .and_then(serde_json::Value::as_str)
                != Some(link.actor.as_str())
        {
            return Err(
                "translation link has an unknown contract or inconsistent identity/actor".into(),
            );
        }
        links.insert(event.event_id, (link, event));
    }
    let mut receipts = HashMap::new();
    let mut commands = HashSet::new();
    let mut used_links = HashSet::new();
    let mut used_states = HashSet::new();
    for marker in events.iter().filter(|event| event.kind == EVENT) {
        let receipt: Receipt = decode(marker)?;
        if receipt.contract_version != 1 {
            return Err(format!(
                "translation receipt {} has unsupported contract {}",
                marker.event_id, receipt.contract_version
            ));
        }
        let birth = receipt
            .command
            .validate_with_admission(receipt_v1_successor_birth)
            .map_err(|e| e.to_string())?;
        receipt.validate_history().map_err(|e| e.to_string())?;
        super::validate_partition(&marker.payload, receipt.source.partition)
            .map_err(|e| e.to_string())?;
        let t = &receipt.command.request.translation;
        if receipt.event_id != marker.event_id
            || receipt.applied_at.timestamp_micros() != marker.ts.timestamp_micros()
            || marker
                .payload
                .get("_actor")
                .and_then(serde_json::Value::as_str)
                != Some(receipt.actor.as_str())
            || receipt.source.id != t.basis.source
            || !commands.insert((
                t.basis.source,
                receipt.actor.clone(),
                receipt.command.idempotency_key,
            ))
        {
            return Err(
                "translation receipt disagrees with its original command identity or marker".into(),
            );
        }
        let (link, link_event) = links
            .get(&receipt.link_event_id)
            .ok_or("translation receipt lacks its original reciprocal link")?;
        super::validate_partition(&link_event.payload, receipt.source.partition)
            .map_err(|e| e.to_string())?;
        if *link != receipt.link()
            || link_event.audit_id >= marker.audit_id
            || link_event.ts.timestamp_micros() != receipt.applied_at.timestamp_micros()
            || !used_links.insert(receipt.link_event_id)
        {
            return Err(
                "translation link disagrees with its receipt, order or original identity".into(),
            );
        }
        let admission_count = 1 + receipt.command.request.successor_step_events.len();
        if receipt.state_events.len() != admission_count + receipt.moved_steps.len() + 1 {
            return Err("translation receipt lacks its complete state siblings".into());
        }
        let mut previous = 0;
        for (index, id) in receipt.state_events.iter().enumerate() {
            let fact = by_id
                .get(id)
                .ok_or("translation receipt lacks an immutable sibling")?;
            // Audit sequence is authoritative. UUID values and equal wall
            // clocks establish no order and are never used to infer one.
            if !used_states.insert(*id)
                || fact.audit_id <= previous
                || fact.audit_id >= link_event.audit_id
            {
                return Err(
                    "translation state siblings are duplicated or out of audit order".into(),
                );
            }
            previous = fact.audit_id;
            if index < admission_count {
                let expected = if index == 0 {
                    &birth
                } else {
                    &receipt.command.request.successor_step_events[index - 1]
                };
                if fact.event_id != expected.id
                    || fact.kind != expected.kind
                    || fact.payload != expected.payload
                    || fact.ts.timestamp_micros() != expected.timestamp.timestamp_micros()
                {
                    return Err(
                        "translation admission sibling differs from its original request".into(),
                    );
                }
            } else {
                super::validate_partition(&fact.payload, receipt.source.partition)
                    .map_err(|e| e.to_string())?;
                if fact
                    .payload
                    .get("_actor")
                    .and_then(serde_json::Value::as_str)
                    != Some(receipt.actor.as_str())
                    || fact.ts.timestamp_micros() != receipt.applied_at.timestamp_micros()
                {
                    return Err(
                        "translation state actor or instant differs from its receipt".into(),
                    );
                }
                if let Some(step) = receipt.moved_steps.get(index - admission_count) {
                    if fact.kind != crate::events::STEP_UPDATED
                        || serde_json::from_value::<Step>(fact.payload.clone())
                            .map_err(|e| e.to_string())?
                            != *step
                    {
                        return Err(
                            "translation moved-step sibling differs from its receipt".into()
                        );
                    }
                } else {
                    match fact.kind.as_str() {
                        crate::events::JOB_UPDATED
                            if serde_json::from_value::<Job>(fact.payload.clone())
                                .map_err(|e| e.to_string())?
                                == receipt.source => {}
                        crate::events::JOB_CLOSED_OVER_BOUND => {
                            let delta: crate::packet_budget::BoundedClose =
                                serde_json::from_value(fact.payload.clone())
                                    .map_err(|e| e.to_string())?;
                            let (hash, bytes) = crate::packet_budget::row_digest(&receipt.source);
                            let writes = super::super::Writes {
                                old_status: receipt.source_before.status,
                                source: receipt.source.clone(),
                                steps: receipt.moved_steps.clone(),
                            };
                            if delta.id != receipt.source.id
                                || delta.status != receipt.source.status
                                || delta.closed_on != receipt.source.closed_on
                                || delta.merged != writes.merged(t)
                                || delta.row_sha256 != hash
                                || delta.row_bytes != bytes
                            {
                                return Err(
                                    "bounded translation close differs from its receipt".into()
                                );
                            }
                        }
                        _ => return Err("translation source state differs from its receipt".into()),
                    }
                }
            }
        }
        receipts.insert(marker.event_id, receipt);
    }
    if used_links.len() != links.len() {
        return Err("translation link lacks its original reciprocal receipt".into());
    }
    Ok(receipts)
}
