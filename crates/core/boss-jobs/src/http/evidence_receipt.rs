//! `POST /api/agent-runs/{id}/evidence-receipt`: the run's own agent ends
//! it on recorded evidence (backlog dd49f300, design a0951d90 Q1).
//!
//! The one door to [`JobsRepository::accept_evidence_receipt_at`]. The
//! public completion doors refuse both steps it writes
//! ([`crate::agent_runs::evidence_only::EvidenceAcceptance`]).
//!
//! IT SETTLES AFTER A REPLAY TOO. The acceptance commits the two steps
//! and leaves the run open; closing it is a second write. A crash between
//! them leaves a run whose terminal is completed and which still reads
//! open, and the same request again is what repairs it: the store reads
//! the receipt back and the close runs again, doing nothing to a run
//! that is already closed.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use boss_core::job::{Job, JobId, Step, StepId};
use boss_core::port::EventBus;
use boss_policy_client::{CurrentUser, Decision, User, controls};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::steps::settle_finished;
use super::{JobsApiState, packet_not_found, step_writable_reported};
use crate::agent_runs::evidence_only::{
    Acceptance, AcceptanceConflict, AcceptanceRequest, EVIDENCE_TERMINAL, PrepareReceiptError,
};
use crate::car_release::BUILDING_SLUG;
use crate::port::{JobsError, JobsRepository};

/// What the run's agent asks to have accepted. The parent is named, not
/// derived, so a caller that means another step is refused rather than
/// answered for the one the run records.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EvidenceReceiptBody {
    parent_job: Uuid,
    parent_step: Uuid,
    /// Why no car or gate exists.
    reason: String,
    /// The digest of the stored report the caller means.
    report_sha256: String,
    /// The claim `building` holds, as its executor read it.
    #[serde(default)]
    resource_claim_id: Option<String>,
}

/// One refusal: what is wrong, whether anything was written, and what to
/// do next. `code` is for a machine, the sentences for whoever reads it.
pub(super) fn refusal(status: StatusCode, code: &str, error: String, next: &str) -> Response {
    (
        status,
        Json(json!({ "code": code, "error": error, "written": false, "next": next })),
    )
        .into_response()
}

pub(super) async fn accept<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    caller: Option<axum::Extension<crate::field_writer::CredentialedCaller>>,
    Path(id): Path<Uuid>,
    Json(body): Json<EvidenceReceiptBody>,
) -> Response {
    let run_id = JobId::from_uuid(id);
    let owned = authorized_run(&state, &user, caller.as_deref(), &run_id, &ENDS_IT).await;
    let (run, agent) = match owned {
        Ok(OwnRun { run, agent, .. }) => (run, agent),
        Err(refused) => return refused,
    };
    // Recorded as the registered agent, whichever login it signed with.
    let Some(actor) = (User { id: agent, ..user }).ambient_actor() else {
        return not_the_runs_agent(&ENDS_IT, "the request names no actor".into());
    };
    let stamp = state
        .publisher
        .stamp_with_actor(actor.clone())
        .await
        .with_partition(run.partition);
    let request = AcceptanceRequest {
        run: run_id,
        parent_job: JobId::from_uuid(body.parent_job),
        parent_step: StepId::from_uuid(body.parent_step),
        reason: body.reason,
        report_sha256: body.report_sha256,
        resource_claim: body.resource_claim_id,
    };
    let (outcome, receipt) = match state
        .jobs
        .accept_evidence_receipt_at(&request, &stamp)
        .await
    {
        Ok(Acceptance::Accepted(receipt)) => ("accepted", receipt),
        Ok(Acceptance::Replayed(receipt)) => ("replayed", receipt),
        Ok(Acceptance::Conflict(conflict)) => return conflicted(conflict),
        Ok(Acceptance::Refused(error)) => return refused(&error),
        Err(error) => return not_accepted(&error),
    };
    if let Err(why) = settle_finished(&state, &run, &actor).await {
        tracing::error!(run = %run_id, error = %why, "evidence receipt accepted, but its run was not closed");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "code": "accepted-not-settled",
                "error": format!("the receipt is recorded, but run {run_id} was not closed: {why}"),
                "written": true,
                "receipt": receipt,
                "next": "send the same request again: it reads the receipt back and closes the run",
            })),
        )
            .into_response();
    }
    Json(json!({ "outcome": outcome, "run": run_id, "receipt": receipt })).into_response()
}

/// What a run's own agent asks a door to do, in the words its refusals
/// use.
pub(super) struct Act {
    /// "only a run's own agent …"
    does: &'static str,
    /// "… so the … not judged"
    judged: &'static str,
    /// "no other door …"
    no_other: &'static str,
}

const ENDS_IT: Act = Act {
    does: "ends it on recorded evidence",
    judged: "receipt was",
    no_other: "writes this receipt",
};

/// The other thing only a run's own agent may do (`run_progress.rs`).
pub(super) const SAYS_ITS_LINES: Act = Act {
    does: "says what it is doing",
    judged: "lines were",
    no_other: "takes a run's lines",
};

/// A run whose own agent is asking.
pub(super) struct OwnRun {
    pub run: Job,
    pub steps: Vec<Step>,
    /// The agent's registered id, whichever login it signed with.
    pub agent: String,
}

/// The run, once the caller is shown to be its own agent. One judgement
/// for every door that asks it.
///
/// Policy first, as at every step write; then identity. The caller, the
/// run's recorded `agent` and the holder of its `building` must be ONE
/// registered agent, in whatever spelling each was recorded. A registry
/// that cannot answer refuses, and a person is nobody's run.
pub(super) async fn authorized_run<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    user: &User,
    caller: Option<&crate::field_writer::CredentialedCaller>,
    run_id: &JobId,
    act: &Act,
) -> Result<OwnRun, Response> {
    if user.is_anonymous() {
        return Err(not_the_runs_agent(act, "the request names no actor".into()));
    }
    let scope = match state.policy.ask(user, controls::UPDATE_STEP).await {
        Ok(Decision::Allow { scope }) => scope,
        Ok(Decision::Deny { reason }) => {
            return Err(refusal(
                StatusCode::FORBIDDEN,
                "policy-denied",
                reason,
                &format!(
                    "ask for a role that may update steps; no other door {}",
                    act.no_other
                ),
            ));
        }
        Err(error) => return Err(error.into_response()),
    };
    let run = match state.jobs.get_job(run_id).await {
        Ok(Some(run)) if run.kind == crate::agent_budget::RUN_KIND => run,
        Ok(_) => return Err(packet_not_found()),
        Err(error) => return Err(unread(act, "the run", &error)),
    };
    let steps = state
        .jobs
        .list_steps(run_id)
        .await
        .map_err(|error| unread(act, "the run's steps", &error))?;
    let Some(building) = steps
        .iter()
        .find(|step| step.spec_slug.as_deref() == Some(BUILDING_SLUG))
    else {
        return Err(refused(&PrepareReceiptError::InvalidBuildingStep));
    };
    if !step_writable_reported(state, user, &scope, Some(&run), building) {
        return Err(packet_not_found());
    }

    let Some(agents) = state.agents.as_ref() else {
        return Err(unread(act, "the agents registry", &"it is not configured"));
    };
    let rows = agents
        .list()
        .await
        .map_err(|error| unread(act, "the agents registry", &error))?;
    // The one row a spelling names; two rows claiming it name nobody, as
    // `BudgetDoor::caller_row` rules.
    let registered = |spelling: &str| {
        let mut named = rows
            .iter()
            .filter(|row| row.id == spelling || row.aliases.iter().any(|login| login == spelling));
        match (named.next(), named.next()) {
            (Some(row), None) => Some(row.id.clone()),
            _ => None,
        }
    };
    let Some(asking) = registered(&user.id) else {
        return Err(not_the_runs_agent(
            act,
            format!("{} is no registered agent", user.id),
        ));
    };
    let agent = run.metadata["agent"].as_str().unwrap_or_default();
    let holder = building.assignee_id.as_deref().unwrap_or_default();
    for (what, recorded) in [
        ("is recorded as run by", agent),
        ("has its building step held by", holder),
    ] {
        if registered(recorded).as_ref() != Some(&asking) {
            let recorded = match recorded.trim() {
                "" => "nobody",
                named => named,
            };
            return Err(not_the_runs_agent(
                act,
                format!("run {run_id} {what} {recorded}, and the caller is {asking}"),
            ));
        }
    }
    // The building step may reserve its execution to a proven credential,
    // which every door that ends it asks for.
    if let Err(why) = crate::credential_executor::judge(
        &building.metadata,
        caller,
        run.metadata
            .get(crate::field_writer::HOST_KEY)
            .and_then(Value::as_str),
    ) {
        return Err((
            StatusCode::CONFLICT,
            Json(crate::credential_executor::refusal(
                &building.metadata,
                &user.id,
                &why,
            )),
        )
            .into_response());
    }
    Ok(OwnRun {
        run,
        steps,
        agent: asking,
    })
}

fn not_the_runs_agent(act: &Act, why: String) -> Response {
    refusal(
        StatusCode::FORBIDDEN,
        "not-the-runs-agent",
        format!("only a run's own agent {}: {why}", act.does),
        "sign as the agent that holds the run's building step; a building step nobody holds is \
         claimed by `boss dispatch <run> --started`",
    )
}

/// A read this judgement needs did not answer: nothing was judged.
fn unread(act: &Act, what: &str, error: &dyn std::fmt::Display) -> Response {
    refusal(
        StatusCode::SERVICE_UNAVAILABLE,
        "unread",
        format!(
            "{what} could not be read, so the {} not judged: {error}",
            act.judged
        ),
        "send the same request again",
    )
}

/// 409: the record moved away from what this request names.
fn conflicted(conflict: AcceptanceConflict) -> Response {
    let (code, next) = match conflict {
        AcceptanceConflict::AlreadyRecorded => (
            "already-recorded",
            "read the receipt on the run's evidence-recorded step: it stands, and no other \
             replaces it. The request it carries, sent again, closes a run left open",
        ),
        AcceptanceConflict::ReportChanged => (
            "report-changed",
            "read the run's metadata.report; record the report you mean, then send its sha256",
        ),
        AcceptanceConflict::ClaimNotNamed => (
            "claim-not-named",
            "send resource_claim_id as the executor read it when it claimed the building step; \
             if another claim holds the step now, this run's work is no longer yours to end",
        ),
    };
    refusal(StatusCode::CONFLICT, code, conflict.to_string(), next)
}

/// 422: this run cannot end on recorded evidence as it stands. The one
/// exception is a delivery source that did not answer: nothing was found
/// out, so it is 503 and the same request may succeed.
fn refused(error: &PrepareReceiptError) -> Response {
    use PrepareReceiptError as Refused;
    let (status, code, next) = match error {
        Refused::DeliveryUnread => (
            StatusCode::SERVICE_UNAVAILABLE,
            "delivery-unread",
            "send the same request again; if it stays unread, GET \
             /api/agent-runs/{run}/delivery-evidence names the source, which is reconciled \
             before the run ends. An unread source is never taken for no delivery",
        ),
        Refused::DeliveryConflict => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "delivery-recorded",
            "a car, gate or other delivery names this run, so it is not evidence-only: its gate \
             verdict ends it. GET /api/agent-runs/{run}/delivery-evidence says which source",
        ),
        Refused::InvalidRun => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "run-not-open",
            "read the run: one that has ended owes nothing, and only a builder run ends this way",
        ),
        Refused::InvalidBuildingStep => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "building-not-active",
            "read the run's building step: a ready one is claimed by `boss dispatch <run> \
             --started`, and one that carries a result already says how the run ends",
        ),
        Refused::ProtocolIneligible => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "protocol-without-terminal",
            "this run is pinned to an agent-run version with no evidence-recorded ending: end it \
             with `boss step complete <run> --step building --field result=delivered`",
        ),
        Refused::ParentClaimMismatch => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "parent-claim-moved",
            "compare the run's metadata.claim_receipt with the step it names: the step was \
             released, reassigned or taken by another run. Reconcile that before ending this run",
        ),
        Refused::InvalidReport => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "no-report",
            "record the report first, as text: `boss dispatch <run> --report --summary-file <file>` \
             writes it",
        ),
        Refused::InvalidReason => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid-reason",
            "say in at most 1024 bytes why no car or gate exists; the report holds the rest",
        ),
    };
    refusal(status, code, error.to_string(), next)
}

/// The store gave no answer about the receipt itself.
fn not_accepted(error: &JobsError) -> Response {
    match error {
        JobsError::NotFound(_) => packet_not_found(),
        JobsError::RecoveryHold(_) => refusal(
            StatusCode::CONFLICT,
            "recovery-hold",
            error.to_string(),
            "the run stands in its recovery window: wait for it to pass, or resume the run",
        ),
        JobsError::JobChanged { .. } => refusal(
            StatusCode::CONFLICT,
            "run-changed",
            error.to_string(),
            "send the same request again",
        ),
        JobsError::OverBudget(_) => refusal(
            StatusCode::PAYLOAD_TOO_LARGE,
            "over-budget",
            error.to_string(),
            "the run is too large to take its receipt: its large values are externalised first",
        ),
        // A commit whose acknowledgement was lost may have landed, so
        // this does not say nothing was written.
        _ => {
            tracing::error!(%error, "evidence receipt acceptance failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "code": "acceptance-uncertain",
                    "error": format!("whether the receipt was recorded is not known: {error}"),
                    "written": Value::Null,
                    "next": format!(
                        "send the same request again: a receipt that did land is read back from \
                         `{EVIDENCE_TERMINAL}`, and one that did not is judged afresh"
                    ),
                })),
            )
                .into_response()
        }
    }
}
