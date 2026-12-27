//! The car-level brake for a released car that has its own Release step
//! (design e35dc601 Q2). Both acts preserve the Release row and leave the
//! legacy Review-step brake to its existing door.

use super::*;
use axum::extract::Path;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::car::{HOLD_SHA, OPERATOR_STOP, RELEASE, RELEASER};
use crate::car_release;
use crate::conditional_metadata::{Command, Expected, StepExpectation};
use crate::port::JobsError;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Ask {
    Place { reason: String },
    Lift { stop: Uuid },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stop {
    id: Uuid,
    by: String,
    reason: String,
}

fn expected(metadata: &Value, key: &str) -> Expected {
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
    let by = actor.to_string();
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

    let stored = car.metadata.get(OPERATOR_STOP);
    let (value, placing) = match ask {
        Ask::Place { reason } => {
            let reason = reason.trim();
            if reason.is_empty() || reason.len() > 1024 {
                return (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "the stop needs a reason of 1 to 1024 bytes",
                )
                    .into_response();
            }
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
                    reason: reason.to_owned()
                }),
                true,
            )
        }
        Ask::Lift { stop } => {
            let Some(stored) = stored else {
                return conflict("there is no car operator stop to lift");
            };
            let Ok(prior) = serde_json::from_value::<Stop>(stored.clone()) else {
                return conflict("the car operator stop record cannot be read");
            };
            if prior.id.is_nil() || prior.id != stop || prior.by.trim().is_empty() {
                return conflict("the car no longer carries the operator stop this request judged");
            }
            if prior.by != by {
                let reader = release::StoreReader {
                    state: &state,
                    history_scope: None,
                };
                let reserved = step.metadata[RELEASER]
                    .as_str()
                    .is_some_and(|actor| !actor.trim().is_empty());
                // The judge's own words: a registry that could not be read
                // is not a denial (review f2a36c58 F5).
                let refused = if reserved {
                    car_release::may_release_as_on_step(&reader, &packet, phase, &by)
                        .await
                        .err()
                } else {
                    Some("this car is reserved for nobody".into())
                };
                if let Some(why) = refused {
                    return (
                        StatusCode::FORBIDDEN,
                        format!(
                            "only the stop's operator or the reserved releaser may lift it: {why}"
                        ),
                    )
                        .into_response();
                }
            }
            (Value::Null, false)
        }
    };

    let command = Command {
        contract_version: 2,
        idempotency_key: Uuid::new_v4(),
        expected: [(
            OPERATOR_STOP.to_owned(),
            expected(&car.metadata, OPERATOR_STOP),
        )]
        .into(),
        patch: [(OPERATOR_STOP.to_owned(), value.clone())]
            .into_iter()
            .collect(),
        immutable_keys: Vec::new(),
        guarded_keys: Vec::new(),
        expected_step: Some(StepExpectation {
            id: step.id,
            status: step.status,
            metadata: ["hold", HOLD_SHA, OPERATOR_STOP, RELEASE, RELEASER]
                .into_iter()
                .map(|key| (key.to_owned(), expected(&step.metadata, key)))
                .collect(),
        }),
    };
    let stamp = state
        .publisher
        .stamp_with_actor(actor)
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
    if placing && let Err(why) = uncollected(state.jobs.as_ref(), &car).await {
        return recorded(why);
    }
    match state.jobs.get_job(&car.id).await {
        Ok(Some(current))
            if still_open(&current)
                && current.metadata.get(OPERATOR_STOP) == (!value.is_null()).then_some(&value) => {}
        Ok(_) => return recorded("the car or its stop changed on read-back".into()),
        Err(error) => return recorded(error.to_string()),
    }
    Json(json!({"car":car.id, "stop":value, "event_id":receipt.event_id})).into_response()
}
