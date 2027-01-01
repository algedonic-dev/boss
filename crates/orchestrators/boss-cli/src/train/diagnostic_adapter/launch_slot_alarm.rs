//! The age of the retained record can raise an alarm. It supplies no native verdict.
use super::{ACTOR, Method, NativeDoor, Uuid, json, log, pinned_operation_version};
use crate::review_verdict::ExecutorRecordReader;
use anyhow::{Context, Result, bail};
use chrono::{DateTime, TimeDelta, Utc};

const SOURCE: &str = "diagnostic-launch-slot-overdue";
const INTENT: &str = "diagnostic.intent";
// The job history page does not project the nested first-record job id.
// Bound the point reads through the owning immutable-record door.
const MAX_PACKET_FACTS: usize = 16;

pub(super) async fn check(door: &NativeDoor<'_>, now: DateTime<Utc>) -> Result<()> {
    if door.job["kind"] != "diagnostic-request"
        || door.step["status"] != "active"
        || !door.job["metadata"]["launch_slot_alarm"].is_null()
    {
        return Ok(());
    }
    let directory = door.directory.clone();
    let journal = tokio::task::spawn_blocking(move || {
        super::super::diagnostic_journal::newest_original(&directory)
    })
    .await??;
    let mut newest = journal.map(|(at, file)| (DateTime::<Utc>::from(at), "journal", file));
    let step_metadata = &door.step["metadata"];
    let packet_keys: Vec<_> = step_metadata
        .as_object()
        .into_iter()
        .flat_map(|fields| fields.keys())
        .filter(|key| key.starts_with("diagnostic."))
        .take(MAX_PACKET_FACTS + 1)
        .collect();
    if newest.is_none() && packet_keys.is_empty() {
        return Ok(());
    }
    let conductor = door.conductor;
    let request = Uuid::parse_str(door.id()?)?;
    let alarm_id = Uuid::new_v5(&request, SOURCE.as_bytes()).to_string();
    let alarm = if let Some(existing) = conductor.job_packet(&alarm_id).await? {
        // Adopt after a lost POST or flag acknowledgement, even when the
        // alarm has already closed. Its stable id also fences concurrent POSTs.
        existing
    } else {
        let step_id = Uuid::parse_str(door.step_id()?)?;
        if packet_keys.len() > MAX_PACKET_FACTS {
            bail!(
                "diagnostic packet facts exceed the alarm's {MAX_PACKET_FACTS}-record observation bound"
            );
        }
        let mut intent_budget = None;
        for key in packet_keys {
            let record = conductor
                .executor_original(request, step_id, key)
                .await?
                .context("diagnostic projected record has no immutable original")?;
            if record.actor.to_string() != ACTOR
                || record.event_id.is_nil()
                || !record.matches(&step_metadata[key])
            {
                bail!("diagnostic packet fact differs from its immutable original");
            }
            if newest
                .as_ref()
                .is_none_or(|(at, ..)| record.recorded_at > *at)
            {
                newest = Some((record.recorded_at, "packet", key.clone()));
            }
            if key == INTENT {
                if record.value["kind"] == "chunked-json" {
                    bail!(
                        "retained diagnostic intent exceeds the alarm's single-file observation bound"
                    );
                }
                let intent = door.record_value(&record).await?;
                intent_budget = Some(
                    intent["inputs"]["policy"]["consist_budget_secs"]
                        .as_u64()
                        .filter(|seconds| *seconds > 0)
                        .context("retained diagnostic policy budget absent")?,
                );
            }
        }
        let (budget, bound_source) = match intent_budget {
            Some(budget) => (
                budget,
                "Retained intent's consist budget plus native startup allowance",
            ),
            None => (
                conductor.policy.consist_budget.as_secs(),
                "Configured consist budget plus native startup allowance before an intent is retained",
            ),
        };
        let bound_seconds = super::super::consist_job::native_deadline_seconds(budget);
        let bound = i64::try_from(bound_seconds)
            .ok()
            .and_then(TimeDelta::try_seconds)
            .context("diagnostic native deadline cannot be represented")?;
        let cutoff = now
            .checked_sub_signed(bound)
            .context("diagnostic alarm cutoff overflow")?;
        let Some((at, source, record)) = newest.filter(|(at, ..)| *at < cutoff) else {
            return Ok(());
        };
        let workflow_version = door.job["workflow_version"]
            .as_i64()
            .context("diagnostic workflow version absent")?;
        let workflow = conductor
            .protocol_version("diagnostic-request", workflow_version)
            .await?
            .context("diagnostic pinned workflow absent")?;
        if workflow["kind"] != "diagnostic-request"
            || workflow["version"] != workflow_version
            || !matches!(workflow["status"].as_str(), Some("active" | "retired"))
        {
            bail!("diagnostic pinned workflow identity differs");
        }
        let operation_version = pinned_operation_version(&workflow)
            .context("diagnostic pinned operation version absent")?;
        let request_title = door.job["title"]
            .as_str()
            .context("diagnostic request title absent")?;
        let title = format!(
            "Diagnostic request {request} has no new record within its native deadline bound"
        );
        let owner = conductor.owner_for_filing().await;
        let acknowledged = conductor.api(Method::POST, "/api/jobs", Some(json!({
            "id":alarm_id,
            "kind":"backlog-item","subject":{"subject_kind":"custom","id":"bosspipeline"},
            "title":title,"status":"open","priority":"critical","tags":[],"owner_id":owner,
            "metadata":{
                "title":title,"source":SOURCE,"reporter":"conductor",
                "diagnostic_request":request,"request_title":request_title,
                "operation_version":operation_version,
                "newest_record":{"at":at.to_rfc3339(),"source":source,"name":record},
                "bound_seconds":bound_seconds,
                "bound_source":bound_source,
                "next_act":format!("David decides whether to retire diagnostic request {request}.")
            }
        }))).await?.context("diagnostic alarm admission acknowledgement absent")?;
        if acknowledged["id"] != alarm_id {
            bail!("diagnostic alarm admission acknowledged a different id");
        }
        conductor
            .job_packet(&alarm_id)
            .await?
            .context("diagnostic alarm admission readback absent")?
    };
    if alarm["id"] != alarm_id
        || alarm["kind"] != "backlog-item"
        || alarm["metadata"]["source"] != SOURCE
        || alarm["metadata"]["diagnostic_request"] != request.to_string()
    {
        bail!("diagnostic stable alarm identity differs");
    }
    let metadata = &alarm["metadata"];
    let last_record_at = metadata["newest_record"]["at"]
        .as_str()
        .context("diagnostic alarm newest record instant absent")?
        .parse::<DateTime<Utc>>()?;
    let bound_seconds = metadata["bound_seconds"]
        .as_u64()
        .context("diagnostic alarm deadline absent")?;
    conductor.api(Method::PATCH, &format!("/api/jobs/{request}/metadata"),
        Some(json!({"launch_slot_alarm":{
            "at":now,"alarm":alarm_id,"last_record_at":last_record_at,"bound_seconds":bound_seconds
        }}))
    ).await?;
    log(format!(
        "diagnostic {request}: launch-slot alarm {alarm_id} recorded"
    ));
    Ok(())
}
