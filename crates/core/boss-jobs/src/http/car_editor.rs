//! `POST /api/jobs/{id}/editor-from-gate` — supply the missing editor of
//! a car from its own gate-run (backlog fd463d62). This is the ONE door
//! for a car filed before the auto-park recorded a run-less gate's
//! opener; `boss car editor-from-gate <car>` calls it.
//!
//! Body `{}`. The door reads only the gate-run the car records
//! ([`crate::car_editor::recorded_gate_run`]); a caller may not name one,
//! because naming one let the caller choose whose opener became the
//! editor (review a8abd76a F1), so a body carrying `gate_run` is refused
//! 422 like any other key. A car that records no gate-run stays refused
//! to every seat. The rule is [`crate::car_editor::judge`]. Answers 200
//! `{car, branch, built_by, built_by_source, event_id}` after the car
//! reads back its editor; 409 with the rule's refusal as plain text, and
//! nothing written; 401 for an unnamed caller; 422 for a body that is
//! not `{}`; the conditional metadata door's own answer when it refuses
//! the write.
//!
//! THE WRITE IS JUDGED WHERE IT LANDS. It goes through the conditional
//! metadata door unchanged, so it passes that door's policy (`Update` on
//! the job, in the caller's scope) and is recorded as an event with an
//! actor-bound receipt; and it carries `built_by` and `agent_run` ABSENT
//! as its precondition, checked under the row's lock, so an editor
//! recorded between this door's read and its write refuses the write
//! rather than being replaced.

use super::*;

use axum::extract::Path;

/// The body is empty: the gate-run is the car's own record, never the
/// caller's choice (review a8abd76a F1).
#[derive(Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EditorAsk {}

fn refused(why: impl std::fmt::Display) -> Response {
    (
        StatusCode::CONFLICT,
        format!("boss car editor-from-gate: REFUSED — {why}. Nothing was written."),
    )
        .into_response()
}

pub(super) async fn editor_from_gate<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path(id): Path<String>,
    CurrentUser(user): CurrentUser,
    caller: Option<axum::Extension<crate::field_writer::CredentialedCaller>>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    if let Err(e) = serde_json::from_value::<EditorAsk>(body) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "an editor-from-gate body is {{}}: the door reads only the gate-run the car \
                 records, and a named gate_run is refused (review a8abd76a F1): {e}"
            ),
        )
            .into_response();
    }
    // Who supplied the editor is the record's own fact; an unnamed
    // caller is refused before anything is read.
    if user.id.trim().is_empty() || user.id == boss_policy_client::User::ANONYMOUS_ID {
        return (
            StatusCode::UNAUTHORIZED,
            "an unnamed editor repair is refused: the record names who supplied the editor",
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
    let car = match super::release::packet_value(&state, car_job).await {
        Ok(v) => v,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    };
    let Some(gate_ref) = crate::car_editor::recorded_gate_run(&car) else {
        return refused(format!(
            "car {} records no gate-run (no gate step gate_run, no authored scope gate_run), so \
             no gate-run can be shown to be its own and its review stays refused to every seat",
            &car_id.to_string()[..8]
        ));
    };
    let Some(gate_id) = parse_job_id(gate_ref) else {
        return refused(format!("{gate_ref:?} is not a full gate-run id"));
    };
    let gate = match readable_job(&state, &user, &scope, &gate_id).await {
        Ok(job) => match super::release::packet_value(&state, job).await {
            Ok(v) => v,
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
        },
        Err(refusal) => return refusal,
    };
    let by = super::release::release_actor(&user);
    let at = crate::car::stamp(boss_clock_client::wall_now());
    let patch = match crate::car_editor::judge(&car, &gate, &by, &at) {
        Ok(patch) => patch,
        Err(why) => return refused(why),
    };
    let absent = crate::conditional_metadata::Expected {
        present: false,
        value: serde_json::Value::Null,
    };
    let command = crate::conditional_metadata::Command {
        contract_version: 1,
        idempotency_key: uuid::Uuid::new_v4(),
        expected: [crate::car::BUILT_BY, crate::eligibility::AGENT_RUN]
            .into_iter()
            .map(|key| (key.to_string(), absent.clone()))
            .collect(),
        patch: patch.clone(),
        immutable_keys: Vec::new(),
        expected_step: None,
        guarded_keys: Vec::new(),
    };
    let written = conditional_job_metadata(
        State(state.clone()),
        Path(car_id.to_string()),
        CurrentUser(user),
        caller,
        Json(command),
    )
    .await;
    if !written.status().is_success() {
        return written;
    }
    let (_, body) = written.into_parts();
    let receipt = axum::body::to_bytes(body, 4 * 1024 * 1024)
        .await
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .unwrap_or_default();
    // Read back: an answered write that does not read as the editor is a
    // failure, said aloud.
    let after = match state.jobs.get_job(&car_id).await {
        Ok(Some(job)) => job.metadata,
        Ok(None) => return packet_not_found(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let who = patch.get(crate::car::BUILT_BY).cloned().unwrap_or_default();
    if after.get(crate::car::BUILT_BY) != Some(&who) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "the editor was written but car {car_id} does not read back built_by {who}: it \
                 reads {}",
                after.get(crate::car::BUILT_BY).cloned().unwrap_or_default()
            ),
        )
            .into_response();
    }
    Json(serde_json::json!({
        "car": car_id.to_string(),
        "branch": after.get("branch").cloned().unwrap_or_default(),
        "built_by": who,
        "built_by_source": after.get(crate::car_editor::SOURCE).cloned().unwrap_or_default(),
        "event_id": receipt.get("event_id").cloned().unwrap_or_default(),
    }))
    .into_response()
}
