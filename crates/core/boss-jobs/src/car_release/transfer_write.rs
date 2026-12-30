//! The paired Review-to-Release write for design e35dc601 Q1. Each store
//! calls this over the two packets under its own write lock.

use boss_core::event::Event;
use boss_core::job::{Assurance, Job, JobId, JobStatus, Step, StepStatus};
use boss_core::publisher::EventStamp;
use serde_json::{Value, json};

use super::ReviewTransfer;
use crate::port::JobsError;
use crate::registry::{WorkflowSpec, WorkflowStatus};
use crate::step_registry::{Completion, ConditionalCompletion};

pub(crate) const RECEIPT: &str = "review_transfer";
pub const HOLD_WAKE_ACTOR: &str =
    "automation:rule:release-a-held-car-when-its-review-hold-is-placed";

pub fn station_actor(actor: &str) -> bool {
    matches!(actor, super::RELEASE_VERDICT_RULE_ACTOR | HOLD_WAKE_ACTOR)
}

pub struct Request<'a> {
    pub car: JobId,
    pub run: JobId,
    pub judgement: &'a ReviewTransfer<'a>,
    pub protocol: &'a WorkflowSpec,
    pub types: &'a crate::step_registry::StepRegistry,
    pub history_readable: &'a HistoryReadable<'a>,
}

pub type HistoryReadable<'a> = dyn Fn(&Job, &[Step]) -> bool + Send + Sync + 'a;

pub(crate) struct HistoryRow {
    pub job: Job,
    pub steps: Vec<Step>,
    pub original: Option<crate::first_record::FirstRecord>,
}

fn judge_history(request: &Request<'_>, history: Vec<HistoryRow>) -> anyhow::Result<()> {
    let car = request.car.to_string();
    anyhow::ensure!(
        history.len() <= super::REVIEW_HISTORY_LIMIT as usize,
        "the car's review history was not read whole"
    );
    let (rows, originals): (Vec<_>, Vec<_>) = history
        .into_iter()
        .filter(|row| super::review_history_member(&row.job.metadata, &car))
        .map(|row| {
            anyhow::ensure!(
                (request.history_readable)(&row.job, &row.steps),
                "the caller cannot read the whole review history of this car"
            );
            Ok((
                super::review_history_row(&row.job, &row.steps),
                row.original,
            ))
        })
        .collect::<anyhow::Result<_>>()?;
    super::ensure_review_history(&car, &rows, Some(rows.len() as u64))?;
    let candidate_id = *request.run.inner().as_uuid();
    let judgment = request.judgement;
    let candidate = &judgment.run["metadata"][super::REVIEW_KEY];
    let at = super::prior_candidate_at(candidate, judgment.recorded_at);
    let mut history = Vec::with_capacity(rows.len());
    for (row, original) in rows.iter().zip(originals) {
        let id = super::str_at(row, "/id").parse()?;
        if id == candidate_id {
            continue;
        }
        let building = super::historical_building(row)?;
        if let (Some(record), Some(step)) = (&original, building) {
            super::immutable_record_resource(record, id, step, super::ORIGINAL_VERDICT_KEY)?;
        }
        history.push((id, row, super::historical_verdict(row, building, original)));
    }
    super::blockers_from_history(&car, history, &judgment.builder, at).judge(candidate, at)
}

/// Canonical view of the stored rows for a transfer judgment. Omits the
/// outward HTTP decorations and orders the rows the same way in both stores.
pub(crate) fn packet(job: &Job, steps: &[Step]) -> Result<Value, JobsError> {
    let mut steps: Vec<_> = steps.iter().collect();
    steps.sort_by_key(|step| (step.sort_order, *step.id.inner().as_uuid()));
    let mut packet = serde_json::to_value(job).map_err(storage)?;
    packet["steps"] = serde_json::to_value(steps).map_err(storage)?;
    Ok(packet)
}

fn storage(error: impl std::fmt::Display) -> JobsError {
    JobsError::Storage(error.to_string())
}

fn conflict(why: impl Into<String>) -> JobsError {
    JobsError::SelectionConflict(why.into())
}

pub(crate) fn phase_steps(steps: &[Step]) -> Result<(&Step, &Step), JobsError> {
    let pick = |slug| {
        let mut matching = steps
            .iter()
            .filter(|step| step.spec_slug.as_deref() == Some(slug));
        match (matching.next(), matching.next()) {
            (Some(step), None) => Ok(step),
            _ => Err(conflict(format!(
                "the car does not have exactly one {slug} step"
            ))),
        }
    };
    Ok((
        pick(crate::car::REVIEW_SLUG)?,
        pick(crate::eligibility::RELEASE_STEP)?,
    ))
}

/// Read an earlier success, with no new step or event write. Only the
/// same run can replay that receipt.
pub(crate) fn replay(steps: &[Step], run: JobId) -> Result<Option<Value>, JobsError> {
    let (review, release) = phase_steps(steps)?;
    if review.status != StepStatus::Completed {
        return Ok(None);
    }
    review
        .metadata
        .get(RECEIPT)
        .filter(|record| {
            review
                .completed_by
                .as_ref()
                .is_some_and(|actor| station_actor(&actor.to_string()))
                && record["review"] == run.to_string()
                && record["release_step"] == release.id.to_string()
        })
        .cloned()
        .map(Some)
        .ok_or_else(|| conflict("completed Review has no transfer receipt for this run"))
}

pub(crate) struct Commit {
    pub review: Step,
    pub release: Step,
    pub receipt: Value,
    pub events: Vec<Event>,
}

pub(crate) fn prepare_commit(
    request: &Request<'_>,
    (car, steps): (&Job, &[Step]),
    (run, run_steps): (&Job, &[Step]),
    history: Vec<HistoryRow>,
    stamp: &EventStamp,
) -> Result<Commit, JobsError> {
    let protocol = request.protocol;
    if !station_actor(&stamp.actor().to_string())
        || car.id != request.car
        || run.id != request.run
        || car.status != JobStatus::Open
        || run.partition != car.partition
        || protocol.kind != car.kind
        || protocol.version != car.workflow_version
        || !matches!(
            protocol.status,
            WorkflowStatus::Active | WorkflowStatus::Retired
        )
    {
        return Err(conflict(
            "the station's transfer no longer matches its car, run or pinned protocol",
        ));
    }
    let writes = request
        .judgement
        .writes_if_current(&packet(car, steps)?, &packet(run, run_steps)?)
        .map_err(conflict)?;
    judge_history(request, history).map_err(|why| conflict(format!("{why:#}")))?;
    crate::recovery_hold::admit_completion(&car.metadata, stamp.timestamp)?;
    let (before, target) = phase_steps(steps)?;
    let definition = protocol
        .steps
        .iter()
        .find(|spec| spec.title == crate::car::REVIEW_SLUG)
        .ok_or_else(|| conflict("the pinned protocol has no review step"))?;
    let kind = request
        .types
        .get(&before.kind)
        .ok_or_else(|| conflict("the review step type is unread"))?;
    // Transfer does not exercise the resource exit authority of the
    // executor holding Review's claim.
    if before
        .metadata
        .get(crate::flow_resources::TOKEN_KEY)
        .is_some()
    {
        return Err(conflict(
            "Review holds a resource claim that the station transfer cannot end",
        ));
    }
    // This verdict can complete an ordinary car Review. A human answer,
    // credentialed executor, passkey or authored completion contract is
    // still owed at its own door.
    if definition.kind != before.kind
        || kind.decision_shaped
        || kind.is_gate()
        || !matches!(kind.completion, Completion::Human | Completion::Agent)
        || kind.conditional_completion != ConditionalCompletion::RowAndOutbox
        || kind.assurance_floor != Assurance::Session
        || !kind.required_roles.is_empty()
        || !kind.sign_offs_required.is_empty()
        || definition.terminal.is_some()
        || !definition.sign_offs_required.is_empty()
        || !before.sign_offs_required.is_empty()
        || !before.sign_offs.is_empty()
        || [definition.assurance_required, before.assurance_required]
            .into_iter()
            .flatten()
            .any(|assurance| assurance != Assurance::Session)
        || definition
            .metadata_defaults
            .get("completion_contract")
            .is_some()
        || before.metadata.get("completion_contract").is_some()
        || before
            .metadata
            .get(crate::credential_executor::KEY)
            .is_some()
        || before.metadata.get(RECEIPT).is_some()
        || crate::human_only::declared(&definition.metadata_defaults)
        || crate::human_only::reserved_for_a_person(before)
    {
        return Err(conflict(
            "Review has additional completion authority that the station transfer cannot spend",
        ));
    }
    let mut review = before.clone();
    review.status = StepStatus::Completed;
    review.completed_by = Some(stamp.actor().clone());
    review.completed_at = Some(
        chrono::DateTime::from_timestamp_micros(stamp.timestamp.timestamp_micros())
            .ok_or_else(|| storage("the transfer time cannot be stored"))?,
    );
    review.completed_on = Some(stamp.timestamp.date_naive());
    review.metadata.clone_from(&writes.review_metadata);
    let receipt = json!({
        "review": run.id,
        "head": writes.release_metadata[crate::car::HOLD_SHA],
        "release_step": target.id,
        "by": stamp.actor().to_string(),
        "at": stamp.timestamp,
    });
    review.metadata[RECEIPT] = receipt.clone();
    request
        .types
        .validate_metadata(&before.kind, &review.metadata)
        .map_err(|_| {
            conflict("Review does not satisfy its step type's required completion fields")
        })?;
    crate::step_registry::StepRegistry::validate_authored_fields(&before.fields, &review.metadata)
        .map_err(|_| conflict("Review does not satisfy its required completion fields"))?;
    crate::step_registry::StepRegistry::validate_authored_fields(
        &definition.fields,
        &review.metadata,
    )
    .map_err(|_| conflict("Review does not satisfy its pinned completion fields"))?;

    let mut projected = steps.to_vec();
    for step in &mut projected {
        if step.id == review.id {
            step.clone_from(&review);
        } else if step.id == target.id {
            step.metadata.clone_from(&writes.release_metadata);
        }
    }
    crate::registry::reevaluate(protocol, &mut projected, &car.subject, &car.metadata);
    let release = projected
        .into_iter()
        .find(|step| step.id == target.id && step.status == StepStatus::Ready)
        .ok_or_else(|| conflict("the pinned protocol would not open Release after this Review"))?;
    let mut events = vec![
        stamp.event(
            crate::events::STEP_UPDATED,
            crate::events::step_state_payload(&review),
        ),
        stamp.event(
            crate::events::STEP_UPDATED,
            crate::events::step_state_payload(&release),
        ),
    ];
    events.extend(crate::events::step_completion_markers(
        stamp,
        Some(car),
        &review,
        None,
    ));
    events.push(crate::events::step_ready_marker(stamp, car, &release));
    Ok(Commit {
        review,
        release,
        receipt,
        events,
    })
}
