//! `POST /api/jobs/{id}/retire-twin` — end a held car whose work already
//! landed inside another car, as the person its hold waits for (backlog
//! 36845335).
//!
//! WHY. The dispatcher retires a folded car when its carrier's train
//! arrives, and leaves one alone that carries an operator's stop or a
//! reserved release: no automation lifts a person's brake
//! ([`crate::car_fold::carried_home`]). The person had no door of their
//! own. Car 4ca585bc stood on emp-david's desk from 2026-12-16 asking for
//! a RELEASE, which would have boarded it on an empty diff.
//!
//! Body: `{carrier}`, the full id of the car the asker read its work
//! landed in. Answers 200 with `{car, carrier, outcome}`; 409 with the
//! refusal as plain text; 422 for a body that is not one; 401 for an
//! unnamed caller; and a door's own answer when it refuses a write.
//!
//! WHO MAY: whoever may lift the hold, by the rule the merge door asks
//! ([`crate::car_release::may_retire_as`]), so a reserved car is closed
//! by the person it is reserved for and by no one else. Every judgement
//! comes before the first write.
//!
//! THE WRITES are the retirement plan's evidence, marker and completion
//! ([`crate::car_retire::RetireWrites`]), each through the door that owns
//! it. The fold and the hold are never taken off (review bd73f191 F1): the
//! marker is ONE conditional write that lands only while the car and its
//! review step still read, whole, as this close was judged on. A hold or
//! reservation recorded since refuses it and stands, and a close cut short
//! before it leaves the car held. The marker's own size is judged before
//! the evidence is written, and a marker refused after it says the evidence
//! is there (review 22136d3f F2). `boss car retire` lifts
//! the hold first because its marker is not conditional; here that lift
//! would open a gap for the car to board in. The closed car keeps both on
//! its review step, the record of what the person ended.

use super::release::{StoreReader, packet_value, release_actor};
use super::*;

use axum::extract::Path;
use serde_json::{Value, json};

use crate::car_retire::{LANDED_TWIN_SLUG, RetireWrites};
use crate::conditional_metadata::{Command, StepExpectation};
use crate::{car_fold, car_retire};

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TwinAsk {
    carrier: String,
}

fn refused(why: impl AsRef<str>) -> Response {
    let why = why.as_ref().trim_end_matches('.');
    (
        StatusCode::CONFLICT,
        format!("close a landed twin: REFUSED — {why}. Nothing was written."),
    )
        .into_response()
}

/// A car whose work landed inside another, and the writes that end it.
pub(super) struct LandedTwin {
    /// The full id of the car that carried it.
    pub carrier: String,
    writes: RetireWrites,
}

/// Did `car`'s work land inside another car, as this caller can read it?
/// The carrier and its train are read by id, open or closed; one that
/// cannot be read is not evidence of a landing, so it answers `Err`.
pub(super) async fn landed_twin<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
    scope: &boss_policy_client::Scope,
    car: &Value,
) -> Result<LandedTwin, String> {
    let read = |id: String, what: &'static str| async move {
        let parsed = parse_job_id(&id).ok_or_else(|| format!("{what} {id:?} is no packet id"))?;
        match readable_job(state, user, scope, &parsed).await {
            Ok(job) => packet_value(state, job).await,
            Err(_) => Err(format!("{what} {id} could not be read")),
        }
    };
    let carrier_id = car_fold::twin_carrier(car)
        .ok_or_else(|| "this car is folded into no other car".to_string())?;
    let carrier = read(carrier_id.clone(), "its carrier car").await?;
    let retirement = car_fold::landed_carriage(car, &carrier)?;
    let writes = car_retire::retire_writes(car, &retirement)?;
    let train = carrier
        .pointer("/metadata/train")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !car_fold::train_arrived(&read(train.to_string(), "its carrier's train").await?) {
        return Err(format!(
            "its carrier's train {train} has not arrived, so its landing can still be undone"
        ));
    }
    Ok(LandedTwin {
        carrier: carrier_id,
        writes,
    })
}

pub(super) async fn retire_twin<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path(id): Path<String>,
    CurrentUser(user): CurrentUser,
    caller: Option<axum::Extension<crate::field_writer::CredentialedCaller>>,
    headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let ask = match serde_json::from_value::<TwinAsk>(body) {
        Ok(ask) => ask,
        Err(e) => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("the body is {{carrier}}, the full id of the car its work landed in: {e}"),
            )
                .into_response();
        }
    };
    if user.id.trim().is_empty() || user.id == boss_policy_client::User::ANONYMOUS_ID {
        return (
            StatusCode::UNAUTHORIZED,
            "an unnamed close is refused: the record names who ended the car",
        )
            .into_response();
    }
    let scope = match job_read_scope(&state, &user).await {
        Ok(scope) => scope,
        Err(refusal) => return refusal,
    };
    let car_job = match readable_path_job(&state, &user, &scope, &id).await {
        Ok(job) => job,
        Err(refusal) => return refusal,
    };
    let car_id = car_job.id;
    let car = match packet_value(&state, car_job.clone()).await {
        Ok(car) => car,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    };
    let twin = match landed_twin(&state, &user, &scope, &car).await {
        Ok(twin) if twin.carrier == ask.carrier.trim() => twin,
        Ok(twin) => {
            return refused(format!(
                "its work landed in car {}, not in the car this request names",
                twin.carrier
            ));
        }
        Err(why) => return refused(why),
    };
    let reader = StoreReader {
        state: &state,
        history_scope: None,
    };
    if let Err(why) = crate::car_release::may_retire_as(&reader, &car, &release_actor(&user)).await
    {
        return refused(why);
    }
    let marker = match judged_marker(&car, &twin.writes) {
        Ok(command) => command,
        Err(why) => return (StatusCode::INTERNAL_SERVER_ERROR, why).into_response(),
    };
    let actor = user
        .ambient_actor()
        .unwrap_or_else(|| boss_core::actor::ActorId::Automation("platform".into()));
    let stamp = state
        .publisher
        .stamp_with_actor(actor)
        .await
        .with_partition(car_job.partition);
    if let Err(e) = crate::conditional_metadata::fits(&stamp, &marker, &car_job) {
        return super::jobs::persist_error_response(e);
    }
    let answer = patch_step_metadata(
        State(state.clone()),
        Path((car_id.to_string(), twin.writes.outcome.step_id.clone())),
        CurrentUser(user.clone()),
        caller.clone(),
        headers.clone(),
        Json(twin.writes.outcome.metadata.clone()),
    )
    .await;
    if !answer.status().is_success() {
        return answer;
    }
    let answer = super::jobs::conditional_job_metadata_on(
        state.clone(),
        car_id.to_string(),
        user.clone(),
        caller.clone().map(|axum::Extension(c)| c),
        marker,
        Some(&car_job),
    )
    .await;
    if !answer.status().is_success() {
        return not_closed(&car_id.to_string(), answer).await;
    }
    // The dispatcher completes a ready outcome on its own, so this can
    // find it done; the read-back judges either way.
    let answer = update_step(
        State(state.clone()),
        Path((car_id.to_string(), twin.writes.outcome.step_id.clone())),
        CurrentUser(user),
        caller,
        headers,
        Json(twin.writes.outcome.status_body.clone()),
    )
    .await;
    if !answer.status().is_success() {
        tracing::info!(car = %car_id, status = %answer.status(), "completing \
            `{LANDED_TWIN_SLUG}` was refused; the read-back says whether it is done");
    }
    // Read back: only a car that reads its terminal completed is closed.
    let after = match state.jobs.get_job(&car_id).await {
        Ok(Some(job)) => packet_value(&state, job).await,
        Ok(None) => Err("the packet is gone".to_string()),
        Err(e) => Err(e.to_string()),
    };
    match after {
        Ok(after) if twin.writes.completed(&after) => Json(json!({
            "car": car_id.to_string(),
            "carrier": twin.carrier,
            "outcome": LANDED_TWIN_SLUG,
        }))
        .into_response(),
        other => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "every write was answered but car {car_id} does not read closed through \
                 `{LANDED_TWIN_SLUG}`{}; read the packet",
                other.err().map(|e| format!(" ({e})")).unwrap_or_default()
            ),
        )
            .into_response(),
    }
}

/// PURE: the marker that closes `car`, landing only while its review step
/// still reads, whole, as it was judged: a new hold, stop, reservation,
/// release or fold changes its digest. The car's own row is judged whole
/// beside it (`conditional_job_metadata_on`), so a train, a landing or a new
/// head refuses it too. The adapter compares both under the row locks its
/// write holds, and the receipt carries neither twice. The carrier and its
/// train are not judged again: an arrived train is closed, and nothing
/// unlands after it.
fn judged_marker(car: &Value, writes: &RetireWrites) -> Result<Command, String> {
    let review = crate::car::find_step(car, crate::car::REVIEW_SLUG, crate::car::REVIEW)
        .ok_or("the car has no review step to judge its close on")?;
    let patch = writes
        .marker
        .as_object()
        .cloned()
        .ok_or("the close's marker is not an object")?;
    let unread = |e: serde_json::Error| format!("the car's review step could not be read: {e}");
    let marker = car_retire::LANDED_TWIN_MARKER;
    Ok(Command {
        contract_version: 2,
        idempotency_key: uuid::Uuid::new_v4(),
        expected: [(
            marker.to_owned(),
            super::car_stop::expected(&car["metadata"], marker),
        )]
        .into(),
        expected_step: Some(StepExpectation {
            id: serde_json::from_value(review["id"].clone()).map_err(unread)?,
            status: serde_json::from_value(review["status"].clone()).map_err(unread)?,
            metadata: Default::default(),
            metadata_sha256: Some(StepExpectation::digest(&review["metadata"])),
        }),
        patch,
        immutable_keys: Vec::new(),
        guarded_keys: Vec::new(),
    })
}

/// The marker's refusal under its own status, saying what the car was left
/// as: the evidence was written before it, whatever the refusal says of its
/// own write.
async fn not_closed(id: &str, answer: Response) -> Response {
    let status = answer.status();
    let why = axum::body::to_bytes(answer.into_body(), 64 * 1024)
        .await
        .map(|body| String::from_utf8_lossy(&body).into_owned())
        .unwrap_or_default();
    let cause = match status {
        StatusCode::CONFLICT => "it changed while it was being closed",
        _ => "the write that closes it was refused",
    };
    (
        status,
        format!(
            "car {id} is not closed: {cause}. Only the evidence on its terminal was written, \
             and its hold stands. Read the car again. The refused write answered: {why}"
        ),
    )
        .into_response()
}
