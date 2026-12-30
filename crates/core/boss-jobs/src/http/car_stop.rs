//! The car-level brake for a released car that has its own Release step
//! (design e35dc601 Q2). Both acts preserve the Release row and leave the
//! legacy Review-step brake to its existing door.
//!
//! WHO (backlog 0c35b081, David's approval of 2026-12-27, which replaces the
//! reserved releaser's say). Only a person or agent registered in BOSS
//! places or lifts a stop. Its placer lifts it, under any registered name.
//! Once they are gone the platform owner may, or a registered agent that
//! neither built nor repaired the car. Every lift gives a reason, and
//! [`OPERATOR_STOP_LIFTED`] keeps who placed the stop and why.

use super::*;
use axum::extract::Path;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::car::{HOLD_SHA, OPERATOR_STOP, OPERATOR_STOP_LIFTED, RELEASE, RELEASER};
use crate::car_release;
use crate::conditional_metadata::{Command, Expected, StepExpectation};
use crate::owner_resolution::RosterLookup;
use crate::port::JobsError;
use boss_core::actor::ActorId;

#[path = "car_stop_history.rs"]
mod history;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Ask {
    Place { reason: String },
    Lift { stop: Uuid, reason: Option<String> },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stop {
    id: Uuid,
    by: String,
    reason: String,
}

type Refusal = (StatusCode, String);

fn forbidden(reason: &str) -> Refusal {
    (StatusCode::FORBIDDEN, reason.to_owned())
}

fn unavailable(reason: &str) -> Refusal {
    (StatusCode::SERVICE_UNAVAILABLE, reason.to_owned())
}

fn canonical(rows: &[Value], id: &str) -> Result<String, Refusal> {
    let ambiguous = || forbidden("the operator's registered identity is ambiguous");
    let canonical = crate::agents::identity::canonical_actor(rows, id).map_err(|_| ambiguous())?;
    // Do not reinterpret a stable identity already on a stop as a
    // different actor because somebody registered that spelling as
    // their alias after the placement.
    if has_stable_spelling(id) && canonical != id {
        return Err(ambiguous());
    }
    Ok(canonical)
}

async fn registered(
    rows: &[Value],
    roster: Option<&dyn RosterLookup>,
    id: &str,
) -> Result<bool, Refusal> {
    match id.parse::<ActorId>() {
        Ok(ActorId::RegisteredAgent(_)) => Ok(rows.iter().any(|row| row["id"] == id)),
        Ok(ActorId::Human(_)) if !crate::owner_resolution::is_automation_shaped(id) => {
            let roster = roster.ok_or_else(|| unavailable("the people roster is unavailable"))?;
            roster
                .is_active_employee(id)
                .await
                .map_err(|_| unavailable("the people roster could not be read"))
        }
        _ => Ok(false),
    }
}

/// Raw spellings on older stops can resolve through a current agent alias.
/// An unresolved login or session identity never proves its operator gone.
fn has_stable_spelling(id: &str) -> bool {
    crate::agents::types::is_agent_id(id)
        || id.strip_prefix("emp-").is_some_and(|suffix| {
            !suffix.is_empty()
                && suffix
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        })
}

fn stop_reason(reason: &str, action: &str) -> Result<String, Refusal> {
    let reason = reason.trim();
    if reason.is_empty() || reason.len() > 1024 {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("the {action} needs a reason of 1 to 1024 bytes"),
        ));
    }
    Ok(reason.to_owned())
}

const PLACER_STILL_HERE: &str =
    "only the stop placer can lift it while the placer is still registered";

async fn replacement_lifter<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    car: &Job,
    packet: &Value,
    step: &Step,
    rows: &[Value],
    placer: &str,
    by: &str,
) -> Result<(), Refusal> {
    // Read for either kind of lifter, and first: the placer is gone only on
    // the word of a roster that answered. An empty page is what a refused
    // people read looks like, and it names no owner, so it vouches for no
    // departure either.
    let roster = state
        .roster
        .as_deref()
        .ok_or_else(|| unavailable("the people roster is unavailable"))?;
    let (owner, placer_is_here) = roster
        .platform_owner_and_whether_active(placer)
        .await
        .map_err(|_| unavailable("the platform owner could not be read"))?
        .ok_or_else(|| {
            unavailable(
                "the people roster names no active platform owner, so it cannot show that the stop placer left",
            )
        })?;
    if placer_is_here {
        return Err(forbidden(PLACER_STILL_HERE));
    }
    if rows.iter().any(|row| row["id"] == by) {
        return history::independent(state, car, packet, step, rows, by).await;
    }
    if owner != by {
        return Err(forbidden(
            "only the platform owner or an independent registered agent may lift a departed operator's stop",
        ));
    }
    Ok(())
}

pub(super) fn expected(metadata: &Value, key: &str) -> Expected {
    let value = metadata.get(key);
    Expected {
        present: value.is_some(),
        value: value.cloned().unwrap_or(Value::Null),
    }
}

fn conflict(why: impl Into<String>) -> Response {
    (StatusCode::CONFLICT, why.into()).into_response()
}

/// The assembled consist is the record, even before the car has received
/// its own train stamp. Read every open original in the car's partition.
async fn uncollected(jobs: &impl JobsRepository, car: &Job) -> Result<(), String> {
    let filter = JobFilter {
        kind: Some("pr-train".into()),
        status: Some(JobStatus::Open),
        partition: Some(car.partition),
        ..Default::default()
    };
    let (trains, total) = jobs
        .list_jobs(&filter, 100, 0)
        .await
        .map_err(|error| format!("train collection could not be read: {error}"))?;
    if i64::try_from(trains.len()) != Ok(total) {
        return Err("the open train collection was not read whole".into());
    }
    let id = car.id.to_string();
    for train in trains {
        let Some(boarded) = train.metadata.get("boarded_jobs") else {
            continue;
        };
        let boarded = boarded
            .as_array()
            .filter(|boarded| boarded.iter().all(Value::is_string))
            .ok_or_else(|| format!("train {} has unreadable collection evidence", train.id))?;
        if boarded.iter().any(|boarded| boarded.as_str() == Some(&id)) {
            return Err(format!("train {} already collected this car", train.id));
        }
    }
    Ok(())
}

fn still_open(car: &Job) -> bool {
    car.status == JobStatus::Open
        && car.metadata.get("merge_ref").is_none()
        && match car.metadata.get("merged") {
            None | Some(Value::Bool(false)) => true,
            Some(Value::String(value)) => value == "false",
            _ => false,
        }
}

pub(super) async fn write<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path(id): Path<String>,
    CurrentUser(user): CurrentUser,
    Json(ask): Json<Ask>,
) -> Response {
    // A blank id parses as a person with no name. A stop stored under it is
    // one no caller can lift, so it is refused as an absent id is, the way
    // the release door does (review f2a36c58 F1).
    let named = !user.id.trim().is_empty();
    let Some(actor) = user.ambient_actor().filter(|_| named) else {
        return (
            StatusCode::UNAUTHORIZED,
            "a car operator stop names its operator",
        )
            .into_response();
    };
    if actor.executor_kind() == boss_core::actor::ExecutorKind::Automaton {
        return (
            StatusCode::FORBIDDEN,
            "an automaton cannot place or lift an operator stop",
        )
            .into_response();
    }
    let signed_as = actor.to_string();
    let scope = match job_read_scope(&state, &user).await {
        Ok(scope) => scope,
        Err(refusal) => return refusal,
    };
    let car = match readable_path_job(&state, &user, &scope, &id).await {
        Ok(job) => job,
        Err(refusal) => return refusal,
    };
    // Same scoped Update step grant as the existing brake. A write to
    // the car itself cannot borrow scope from a step's mutable assignee.
    match state.policy.ask(&user, controls::UPDATE_STEP).await {
        Ok(Decision::Allow { scope }) if scope_matches(&user, &scope, &car) => {}
        Ok(Decision::Allow { .. }) => {
            return (
                StatusCode::FORBIDDEN,
                "the car is outside your operator stop scope",
            )
                .into_response();
        }
        Ok(Decision::Deny { reason }) => return (StatusCode::FORBIDDEN, reason).into_response(),
        Err(error) => return error.into_response(),
    }
    if car.kind != "ship-a-change" || !still_open(&car) {
        return conflict("only an open, unmerged car can take a car operator stop change");
    }
    let steps = match state.jobs.list_steps(&car.id).await {
        Ok(rows) => rows,
        Err(error) => return persist_error_response(error),
    };
    let packet = match serde_json::to_value(JobDetail::new(car.clone(), steps.clone())) {
        Ok(packet) => packet,
        Err(error) => return persist_error_response(error),
    };
    if car_release::separate_release_step(&packet).is_none() {
        return conflict("this car has no separate Release step; use the legacy boss hold door");
    }
    let Some(phase) = car_release::release_phase(&packet) else {
        return conflict("this car's separate Release phase has not opened");
    };
    let Some(step) = steps.iter().find(|step| phase["id"] == step.id.to_string()) else {
        return conflict("the judged Release step was not read");
    };
    if crate::car_retire::withdrawal_recorded(&packet) {
        return conflict("a recorded withdrawal owns this car's next step");
    }
    if let Err(why) = crate::car_fold::refuse_release(&packet) {
        return conflict(why);
    }

    // The scope grant is necessary but insufficient. The same registry
    // observation judges the caller, a former alias, and the editors.
    let Some(registry) = state.agents.as_ref() else {
        return unavailable("the agents registry could not be read").into_response();
    };
    let rows = match registry.list().await.and_then(|rows| {
        rows.into_iter()
            .map(serde_json::to_value)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|err| crate::agents::AgentsError::Storage(err.to_string()))
    }) {
        Ok(rows) => rows,
        Err(_) => return unavailable("the agents registry could not be read").into_response(),
    };
    let by = match canonical(&rows, &signed_as) {
        Ok(by) => by,
        Err(refusal) => return refusal.into_response(),
    };
    let roster = state.roster.as_deref();
    match registered(&rows, roster, &by).await {
        Ok(true) => {}
        Ok(false) => {
            return forbidden("only a registered person or agent may change an operator stop")
                .into_response();
        }
        Err(refusal) => return refusal.into_response(),
    }

    let stored = car.metadata.get(OPERATOR_STOP);
    let (value, lifted) = match ask {
        Ask::Place { reason } => {
            let reason = match stop_reason(&reason, "stop") {
                Ok(reason) => reason,
                Err(refusal) => return refusal.into_response(),
            };
            if stored.is_some() {
                return conflict("the car already carries an operator stop; read its record");
            }
            let released = step.metadata[RELEASE]["sha"].as_str().unwrap_or_default();
            if let Err(why) = car_release::boards_on_its_release(&packet, released) {
                return conflict(why);
            }
            if let Err(why) = uncollected(state.jobs.as_ref(), &car).await {
                return conflict(why);
            }
            (
                json!(Stop {
                    id: Uuid::new_v4(),
                    by: by.clone(),
                    reason
                }),
                None,
            )
        }
        Ask::Lift { stop, reason } => {
            let Some(stored) = stored else {
                return conflict("there is no car operator stop to lift");
            };
            let Ok(prior) = serde_json::from_value::<Stop>(stored.clone()) else {
                return conflict("the car operator stop record cannot be read");
            };
            if prior.id.is_nil()
                || prior.id != stop
                || prior.by.trim().is_empty()
                || prior.reason.trim().is_empty()
                || prior.reason.len() > 1024
            {
                return conflict("the car no longer carries the operator stop this request judged");
            }
            let reason = match stop_reason(reason.as_deref().unwrap_or_default(), "lift") {
                Ok(reason) => reason,
                Err(refusal) => return refusal.into_response(),
            };
            let placer = match canonical(&rows, &prior.by) {
                Ok(placer) => placer,
                Err(refusal) => return refusal.into_response(),
            };
            if placer != by {
                if !has_stable_spelling(&placer) {
                    return forbidden("the stop placer has no readable stable identity")
                        .into_response();
                }
                match registered(&rows, roster, &placer).await {
                    Ok(true) => {
                        return forbidden(PLACER_STILL_HERE).into_response();
                    }
                    Ok(false) => {}
                    Err(refusal) => return refusal.into_response(),
                }
                if let Err(refusal) =
                    replacement_lifter(&state, &car, &packet, step, &rows, &placer, &by).await
                {
                    return refusal.into_response();
                }
            }
            (
                Value::Null,
                Some(json!({
                    "id": prior.id, "by": prior.by, "reason": prior.reason,
                    "lifted_by": by, "lift_reason": reason,
                })),
            )
        }
    };

    let mut patch = serde_json::Map::from_iter([(OPERATOR_STOP.to_owned(), value.clone())]);
    if let Some(lifted) = &lifted {
        patch.insert(OPERATOR_STOP_LIFTED.to_owned(), lifted.clone());
    }
    let command = Command {
        contract_version: 2,
        idempotency_key: Uuid::new_v4(),
        expected: [
            OPERATOR_STOP,
            OPERATOR_STOP_LIFTED,
            crate::car_editor::EDITORS,
            crate::eligibility::AGENT_RUN,
            crate::car::BUILT_BY,
            "regate_receipt",
        ]
        .into_iter()
        .map(|key| (key.to_owned(), expected(&car.metadata, key)))
        .collect(),
        patch,
        immutable_keys: Vec::new(),
        guarded_keys: Vec::new(),
        expected_step: Some(StepExpectation {
            id: step.id,
            status: step.status,
            metadata: ["hold", HOLD_SHA, OPERATOR_STOP, RELEASE, RELEASER]
                .into_iter()
                .map(|key| (key.to_owned(), expected(&step.metadata, key)))
                .collect(),
            metadata_sha256: None,
        }),
    };
    let stamp = state
        .publisher
        .stamp_with_actor(by.parse::<ActorId>().unwrap_or(actor))
        .await
        .with_partition(car.partition);
    let receipt = match state
        .jobs
        .conditional_job_metadata_decision_at(&car.id, &command, Some(&car), &stamp)
        .await
    {
        Ok(outcome) => outcome.receipt,
        Err(JobsError::JobChanged { .. }) => {
            return conflict("the car or its judged Release changed before the write");
        }
        Err(error) => return persist_error_response(error),
    };
    // A successful write is not a claim about a train whose merge
    // inspection may already have passed. Preserve the recorded brake
    // and report the exact receipt even when its effect is uncertain.
    let recorded = |why: String| {
        conflict(format!(
            "operator stop change recorded in event {}, but its effect could not be confirmed: {why}",
            receipt.event_id
        ))
    };
    if lifted.is_none()
        && let Err(why) = uncollected(state.jobs.as_ref(), &car).await
    {
        return recorded(why);
    }
    match state.jobs.get_job(&car.id).await {
        Ok(Some(current))
            if still_open(&current)
                && current.metadata.get(OPERATOR_STOP) == (!value.is_null()).then_some(&value)
                && (lifted.is_none()
                    || current.metadata.get(OPERATOR_STOP_LIFTED) == lifted.as_ref()) => {}
        Ok(_) => return recorded("the car or its stop changed on read-back".into()),
        Err(error) => return recorded(error.to_string()),
    }
    let mut answer = json!({"car":car.id, "stop":value, "event_id":receipt.event_id});
    if let Some(lifted) = lifted {
        answer["lifted"] = lifted;
    }
    Json(answer).into_response()
}
