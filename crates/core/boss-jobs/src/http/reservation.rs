//! The two doors of [`crate::release_reservation`]: the identity question a
//! new reservation answers inside the step merge and evidence doors, and
//! `POST /api/jobs/{id}/release-reservation/corrections`, the one way an
//! old alias reservation is put right (backlog c3e83668, design 2b3a267e).
//!
//! Body: `{approval}`, the full id of a `correct-a-release-reservation`
//! packet the founder's passkey approved. Everything else the write needs
//! is read from that packet and the car, so a caller asserts nothing.
//! Answers 200 with `{car, step, approval, replayed, record}`; 409 with
//! the refusal as plain text, 503 when an identity could not be read, 422
//! for a body that is not one, 401 for an unnamed caller.
//!
//! WHO MAY SEND IT: any named actor the step-update policy admits to this
//! car's review step, an agent included. The sender is recorded and
//! authorises nothing; the approval does.

use axum::extract::Path;

use super::release::{packet_value, release_actor};
use super::*;
use crate::release_reservation::{self as reservation, Ask, Outcome, Plan, Refusal};

/// The answer to a refused NEW reservation. The whole patch is refused,
/// the hold in it too, so the sender is told how to hold the car anyway.
pub(super) async fn admit_new<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    value: &serde_json::Value,
) -> Result<(), Response> {
    let judged =
        reservation::judge_new(state.agents.as_deref(), state.roster.as_deref(), value).await;
    judged.map_err(|refusal| {
        let status = match &refusal {
            Refusal::Malformed(_) => StatusCode::BAD_REQUEST,
            Refusal::No(_) => StatusCode::CONFLICT,
            Refusal::Unread(_) => StatusCode::SERVICE_UNAVAILABLE,
        };
        (
            status,
            format!(
                "release reservation: REFUSED — {}. Nothing was written, the hold included: \
                 hold the car without a releaser first if it must stop now (backlog c3e83668).",
                refusal.why()
            ),
        )
            .into_response()
    })
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CorrectionAsk {
    approval: uuid::Uuid,
}

fn refused(status: StatusCode, why: &str) -> Response {
    (
        status,
        format!("release reservation correction: REFUSED — {why}. Nothing was written."),
    )
        .into_response()
}

pub(super) async fn correct<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path(id): Path<String>,
    CurrentUser(user): CurrentUser,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let CorrectionAsk { approval } = match serde_json::from_value(body) {
        Ok(ask) => ask,
        Err(e) => {
            return refused(
                StatusCode::UNPROCESSABLE_ENTITY,
                &format!("the body is {{approval}}, an approval packet's full id: {e}"),
            );
        }
    };
    let Some(actor) = user
        .ambient_actor()
        .filter(|_| user.id != boss_policy_client::User::ANONYMOUS_ID)
    else {
        return refused(
            StatusCode::UNAUTHORIZED,
            "the record names who corrected the reservation, and this caller has no name",
        );
    };
    let write = match state.policy.ask(&user, controls::UPDATE_STEP).await {
        Ok(Decision::Allow { scope }) => scope,
        Ok(Decision::Deny { reason }) => return (StatusCode::FORBIDDEN, reason).into_response(),
        Err(e) => return e.into_response(),
    };
    let read = match job_read_scope(&state, &user).await {
        Ok(scope) => scope,
        Err(refusal) => return refusal,
    };
    let job = match readable_path_job(&state, &user, &read, &id).await {
        Ok(job) => job,
        Err(refusal) => return refusal,
    };
    let car = match packet_value(&state, job.clone()).await {
        Ok(car) => car,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    };
    let Some(step_id) = crate::car_release::review_step(&car)
        .and_then(|step| step["id"].as_str())
        .and_then(parse_step_id)
    else {
        return refused(StatusCode::CONFLICT, "the packet has no car's review step");
    };
    let step = match state.jobs.get_step(&step_id).await {
        Ok(Some(step)) if step_writable_reported(&state, &user, &write, Some(&job), &step) => step,
        Ok(_) => return step_not_found(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let now = boss_clock_client::wall_now();
    let approvers = crate::publish_passkey::approvers();
    // A correction already recorded is answered from its record, so an
    // exact retry does not depend on a registry being up.
    let identity = if step.metadata.get(crate::car::RELEASER_CORRECTION).is_some() {
        Err("the step changed while this was judged; ask again".to_string())
    } else {
        let approval_id = boss_core::job::JobId::from_uuid(approval);
        let packet = match readable_job(&state, &user, &read, &approval_id).await {
            Ok(packet) if packet.kind == reservation::CORRECTION_KIND => packet,
            Ok(packet) => {
                return refused(
                    StatusCode::CONFLICT,
                    &format!(
                        "packet {approval} is a {}, not a {}",
                        packet.kind,
                        reservation::CORRECTION_KIND
                    ),
                );
            }
            Err(refusal) => return refusal,
        };
        let steps = match state.jobs.list_steps(&packet.id).await {
            Ok(steps) => steps,
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        };
        let words = crate::passkey_approval::Approval::of(&packet, &steps)
            .approve
            .map(|step| step.metadata)
            .unwrap_or_default();
        let plan = match Plan::read(&words) {
            Ok(plan) => plan,
            Err(why) => return refused(StatusCode::CONFLICT, &why),
        };
        // Only the two names are taken from this read. The store reads the
        // approval again under its locks, and refuses an identity that is
        // not of the names it finds there.
        match reservation::read_identity(
            state.agents.as_deref(),
            state.roster.as_deref(),
            approvers.first().map(String::as_str).unwrap_or_default(),
            &plan.old_releaser,
            &plan.new_releaser,
            now,
        )
        .await
        {
            Ok(identity) => Ok(identity),
            Err(Refusal::Unread(why)) => return refused(StatusCode::SERVICE_UNAVAILABLE, &why),
            Err(refusal) => return refused(StatusCode::CONFLICT, refusal.why()),
        }
    };
    let ask = Ask {
        car: job.id,
        step: step_id,
        approval,
        approvers,
        identity,
        now,
        by: release_actor(&user),
    };
    let stamp = state
        .publisher
        .stamp_with_actor(actor.clone())
        .await
        .with_partition(job.partition);
    let (replayed, record) = match state
        .jobs
        .correct_release_reservation_at(&ask, &stamp)
        .await
    {
        Ok(Outcome::Corrected(record)) => (false, record),
        Ok(Outcome::Replayed(record)) => (true, record),
        Ok(Outcome::Refused(why)) => return refused(StatusCode::CONFLICT, &why),
        Err(crate::port::JobsError::OverBudget(refusal)) => {
            return (StatusCode::PAYLOAD_TOO_LARGE, refusal.to_string()).into_response();
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!(
                    "the correction's outcome is unknown ({e}): send the same request again, \
                     which answers with the record if it landed"
                ),
            )
                .into_response();
        }
    };
    if !replayed {
        reevaluate_and_persist(&state, &job, &actor).await;
    }
    Json(serde_json::json!({
        "car": job.id,
        "step": step_id,
        "approval": approval,
        "replayed": replayed,
        "record": record.value,
        "recorded_at": record.recorded_at,
    }))
    .into_response()
}
