//! Step handlers — list, add, update (the readiness/sign-off/dispatch
//! engine), and sign-off stamping.

use super::*;

use crate::audience::{self, Authority, Holder};
use crate::conditional_completion::CompletionOutcome;

const NOMINATION_REQUESTED: &str = crate::human_only::NOMINATION_KEY;

// A proxy may name the person it represents; an agent is itself the CPU.
// Both create and update use this same predicate and record attribution
// separately from authority, without changing the event's signed actor.
// A request with no identity stands in for nobody (backlog f5dbc226): it
// was listed here until 2026-12-01, so a headerless write was credited to
// whoever its body named. It is credited to the platform, like any other
// write `ambient_actor` can put no name to.
fn writer_is_proxy_reported<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
) -> bool {
    let predicate = |candidate: &boss_policy_client::User| {
        candidate.id.starts_with("automation:")
            || candidate.id.starts_with("rule:")
            || candidate.id.ends_with("-sim")
            || candidate.id.ends_with("-runner")
            || candidate.role == "system-sim"
            || candidate.role == "system"
    };
    match &state.role_guards {
        Some(report) => report.evaluate("step-writer-proxy", "attribution", user, predicate),
        None => predicate(user),
    }
}

use axum::extract::Path;
use boss_policy_client::User;

use crate::registry::ProtocolReading;

/// The wire spelling of a step status, for messages the caller reads.
/// Local rather than borrowed from the postgres adapter: an HTTP error
/// string has no business depending on the storage layer, and the two
/// are free to diverge without either noticing.
fn status_word(s: StepStatus) -> &'static str {
    match s {
        StepStatus::Pending => "pending",
        StepStatus::Ready => "ready",
        StepStatus::Active => "active",
        StepStatus::Completed => "completed",
        StepStatus::Skipped => "skipped",
    }
}

pub(super) async fn list_steps<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
) -> Response {
    // Every step's metadata is the packet's content: the detail's read
    // scope, asked before the id is parsed (backlog 046832d3).
    let scope = match job_read_scope(&state, &user).await {
        Ok(scope) => scope,
        Err(refusal) => return refusal,
    };
    // The job segment resolves a short id like the job doors' (backlog
    // 97f98011): it is the page's route id, and the surfaces read their
    // steps back with it after every write.
    let job = match super::jobs::readable_path_job(&state, &user, &scope, &id).await {
        Ok(job) => job,
        Err(refusal) => return refusal,
    };

    match state.jobs.list_steps(&job.id).await {
        Ok(steps) => Json(
            steps
                .into_iter()
                .map(|step| StepDetail::new(&job, step))
                .collect::<Vec<_>>(),
        )
        .into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// Original evidence follows the same packet read authority as step detail.
/// It returns the stored receipt, never a projection reconstructed from metadata.
pub(super) async fn get_first_step_record<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path((id, sid, key)): Path<(String, String, String)>,
) -> Response {
    let scope = match job_read_scope(&state, &user).await {
        Ok(scope) => scope,
        Err(refusal) => return refusal,
    };
    let Some(step_id) = parse_step_id(&sid) else {
        return (StatusCode::BAD_REQUEST, "invalid step id").into_response();
    };
    if !crate::first_record::valid_key(&key) {
        return (StatusCode::BAD_REQUEST, "invalid record key").into_response();
    }
    // A short job segment resolves (backlog 97f98011); the step id does not.
    let job_id = match super::jobs::readable_path_job(&state, &user, &scope, &id).await {
        Ok(job) => job.id,
        Err(refusal) => return refusal,
    };
    match state.jobs.get_step(&step_id).await {
        Ok(Some(step)) if step.job_id == job_id => (),
        Ok(_) => return step_not_found(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
    match state.jobs.first_step_record(&step_id, &key).await {
        Ok(Some(record))
            if record.job_id == job_id && record.step_id == step_id && record.key == key =>
        {
            Json(record).into_response()
        }
        Ok(Some(_)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "original record resource mismatch",
        )
            .into_response(),
        Ok(None) => step_not_found(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

pub(super) async fn add_step<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
    Json(mut step): Json<Step>,
) -> Response {
    if let Err(error) = crate::qualified_slice::preserve(&serde_json::Value::Null, &step.metadata) {
        return (StatusCode::CONFLICT, error.to_string()).into_response();
    }
    let job_id = match super::jobs::resolve_path_job_id(&state, &id).await {
        Ok(job_id) => job_id,
        Err(refusal) => return refusal,
    };

    // The same coarse (Update, step) authority every other step write
    // is gated on. This door had none at all (afbf4f73); a write that
    // creates a step is at least a write to steps.
    match state.policy.ask(&user, controls::UPDATE_STEP).await {
        Ok(Decision::Deny { reason }) => {
            return (StatusCode::FORBIDDEN, reason).into_response();
        }
        Ok(_) => {}
        Err(e) => {
            return e.into_response();
        }
    }

    // A JOB'S STEP SET IS FIXED AT ADMISSION, because a step is
    // PROTOCOL — not because appending one breaks the engine. It used
    // to do both. Readiness was recomputed by pairing spec steps with
    // job steps positionally, so one appended step misaligned every
    // pair after it and `registry::reevaluate` refused to advance
    // anything; the job froze with its terminal pending and never left
    // its owner's queue. Design review 32a4e70d did exactly that on
    // 2026-08-13, producing feedback 55c92985: "I finished the top
    // design review and it still shows the same metadata and is in the
    // same queue." The divergence was logged at warn the whole time,
    // and a warn in a log nobody reads is not a signal.
    //
    // Steps now pair by `spec_slug` (`registry::pair_steps`), so an
    // extra row is ignored and the job keeps moving. The freezing
    // consequence is gone; the refusal below is not, and the paragraph
    // after this one is now its whole justification.
    //
    // Refusing here is the honest boundary: a new step is a change to
    // the WORKFLOW, and the registry is where that belongs — publish a
    // new version and admit new packets under it. In-flight packets
    // stay pinned to the version they were admitted under, which is the
    // whole point of the versioning.
    //
    // The route stays for the case it is safe in: a job whose kind has
    // no spec to diverge from.
    //
    // WHOLE, NOT ONLY WHEN FULL (backlog afbf4f73). This guard used to
    // refuse only a job that already held as many steps as its spec, so
    // an EMPTY packet — which `?materialize_steps=false` produced on
    // request — passed it, and a caller could post that packet's steps
    // itself: an ops-request's presence-assured `approve`, born
    // completed, carrying a passkey stamp for a person who never touched
    // a passkey. The opt-out is refused at admission now; this refuses
    // the residue it left, because a spec'd packet's steps come from its
    // spec and from nowhere else. And it fails CLOSED: an unreadable job
    // or registry is an error, not a reason to let the write through.
    if let Some(reg) = &state.kind_registry {
        let job = match state.jobs.get_job(&job_id).await {
            Ok(Some(job)) => job,
            Ok(None) => return (StatusCode::NOT_FOUND, "job not found").into_response(),
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        };
        match reg.get_version(&job.kind, job.workflow_version).await {
            Ok(_) => {
                return (
                    StatusCode::CONFLICT,
                    format!(
                        "refusing to add a step to job {job_id}: its steps are those of \
                         workflow {} v{}, fixed at admission. A step is PROTOCOL, so adding \
                         one is a change to the WORKFLOW, not to a single in-flight job: add \
                         it to the workflow and publish a new version, and new packets are \
                         admitted under it. In-flight jobs stay pinned to the version they \
                         were admitted under, which is the whole point of the versioning.",
                        job.kind, job.workflow_version
                    ),
                )
                    .into_response();
            }
            Err(crate::registry::WorkflowError::NotFound(_)) => {}
            Err(e) => {
                return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
            }
        }
    }

    // A STEP IS NOT BORN ACTIVE (backlog e639899a (1), the review of
    // claim-door car 2). The registry guard above refuses only when the
    // packet's pinned version READS, and the resolved-status check below
    // refused only completed and skipped — so on an unreadable version
    // (no registry wired, an experiment arm's discarded draft) a step was
    // posted Active naming anyone, past the claim CAS, the claim-for
    // rule, the station gate, the budget and the calendar hold. Refused
    // here, as the PUT refuses the same move
    // (`active_holder::opens_by_put`): a step becomes Active only through
    // the claim door. After the packet's own answers, so a missing packet
    // says 404 and a spec'd one 409 whatever the step's shape (439ad3ed:
    // both said 422 while this came first). Measured before this landed:
    // none of 100,000 `jobs.step.created` rows between 2026-09-19 and
    // 2026-09-27 was born active, and nothing in the tree posts one.
    if step.status == StepStatus::Active {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({
                "error": "a posted step cannot be born active",
                "refused_fields": ["status"],
                "claim_door": format!(
                    "/api/jobs/{job_id}/steps/{}/claim",
                    step.id
                ),
                "hint": crate::active_holder::OPENING_HINT,
            })),
        )
            .into_response();
    }

    // NOR HOLDING A BLANK (backlog d88d9601 (b)). A blank holder was
    // stored as `Some("")`, which both claim CASes read as a holder, so a
    // step posted `ready` with `assignee_id: ""` could never be claimed.
    // The PUT stores a blank as nobody (`active_holder::stored`); this
    // door REFUSES one, because a create has no stored holder to keep and
    // the caller meant either someone or nobody — `null` says nobody.
    if step
        .assignee_id
        .as_deref()
        .is_some_and(|h| h.trim().is_empty())
    {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({
                "error": "a posted step's holder names someone or is null — never blank",
                "refused_fields": ["assignee_id"],
                "hint": "send `assignee_id: null` for a step nobody holds, or the id of \
                         the one who does",
            })),
        )
            .into_response();
    }

    // A POSTED STEP CARRIES NO EVIDENCE (afbf4f73). A sign-off stamp is
    // the record of a ceremony — the sign-off door verifies the role
    // and, for presence, the gateway-vouched passkey assertion — and
    // this door runs none, so a body's stamps are refused, not kept.
    // Refused rather than stripped so the caller learns the rule at the
    // call; a silently emptied list is a write that half-landed.
    if !step.sign_offs.is_empty() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({
                "error": "a posted step cannot carry sign-offs",
                "detail": "a sign-off stamp is written only by the sign-off door \
                           (POST /api/jobs/{id}/steps/{step_id}/sign-offs), which runs \
                           the ceremony the stamp records. Post the step with \
                           `sign_offs: []` and stamp it there.",
            })),
        )
            .into_response();
    }

    // NOR A COMPLETION STAMP (backlog a5956b1a (1), f3e78bdf; 6872e458
    // for the other two). A step born completed is stamped by the server
    // below, who and when from the write itself; one born open has no
    // completion to stamp. Refused, not overwritten, for the reason the
    // sign-offs are, and from everyone: a proxy names the person it
    // stands for as the step's `assignee_id` here.
    let stamped = moved_completion_stamps(&step, None);
    if !stamped.is_empty() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({
                "error": "a posted step cannot carry a completion stamp",
                "refused_fields": stamped,
                "hint": COMPLETION_STAMP_HINT,
            })),
        )
            .into_response();
    }

    // NOR IS A STEP THAT DEMANDS EVIDENCE BORN RESOLVED. Completing a
    // step is judged at the step PUT — the assurance guard, the
    // human-only check — and the sign-off door is where required stamps
    // come from; a step posted straight in as completed or skipped
    // passes through none of them. So a step that declares a demand is
    // born open and resolved through the door that judges it. A skip
    // counts, as it does on the PUT: `ready_when` reads `steps.x.done`,
    // which a skipped step satisfies. A step that demands nothing may
    // still be born completed, with the server's stamps below.
    if matches!(step.status, StepStatus::Completed | StepStatus::Skipped) {
        let floor = state
            .step_registry
            .get(&step.kind)
            .map(|t| t.assurance_floor)
            .unwrap_or_default();
        let required = step.assurance_required.unwrap_or_default().max(floor);
        let mut demands = Vec::new();
        if !step.sign_offs_required.is_empty() {
            demands.push(format!(
                "sign-offs by {}",
                step.sign_offs_required.join(", ")
            ));
        }
        if required > boss_core::job::Assurance::Session {
            demands.push(format!("{required:?} assurance").to_lowercase());
        }
        if crate::human_only::declared(&step.metadata) {
            demands.push("completion by a person (human_only)".to_string());
        }
        if !demands.is_empty() {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!({
                    "error": "a step that demands evidence cannot be posted already resolved",
                    "demands": demands,
                    "detail": "post it open (pending or ready), then complete it \
                               through PUT /api/jobs/{id}/steps/{step_id}, which judges \
                               what it demands.",
                })),
            )
                .into_response();
        }
    }

    let parent_route_wait = crate::station_returns::HELD_FOR_PARENT_ROUTE;
    if step.metadata.get(parent_route_wait).is_some() {
        return (
            StatusCode::CONFLICT,
            format!("{parent_route_wait} is written by the station return transaction"),
        )
            .into_response();
    }

    // A posted step holds no value its kind refuses, whatever its status
    // (backlog e9e1bdcb): the schema check below runs only on a step born
    // completed, and an open one is stored and evented all the same.
    if let Some(refusal) = refuse_values(state.step_registry.refused_values(
        &step.kind,
        &step.metadata,
        |_| true,
    )) {
        return refusal;
    }

    // Ensure the step belongs to this job.
    step.job_id = job_id;

    // A step born human-only with a non-human assignee is the same
    // assignment the PUT refuses (c17871fe), one door earlier.
    if crate::human_only::declared(&step.metadata)
        && let Some(assignee) = step.assignee_id.as_deref()
        && let Err(why) = crate::human_only::person_check(state.roster.as_deref(), assignee).await
    {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(crate::human_only::refusal_body(
                &step.id.to_string(),
                &step.title,
                step.metadata.get("authority_role").and_then(|v| v.as_str()),
                assignee,
                &why,
            )),
        )
            .into_response();
    }

    if matches!(step.status, StepStatus::Completed | StepStatus::Skipped) {
        let job = match state.jobs.get_job(&step.job_id).await {
            Ok(Some(job)) => job,
            _ => return (StatusCode::CONFLICT, "completion parent unavailable").into_response(),
        };
        if let Err(why) = crate::completion_contract::validate(
            state.kind_registry.as_ref(),
            &state.contracts_in_force(),
            state.jobs.as_ref(),
            &job,
            &step,
            &user,
        )
        .await
        {
            return contract_refusal(&job, &why);
        }
    }

    // Schema validation runs only when the step is being marked done —
    // required fields represent what must be true for the work to count
    // as complete, not what must be true for it to exist. A brand-new
    // scheduling step can have no `scheduled_at`; it gets filled in by
    // the person doing the work.
    if step.status == StepStatus::Completed
        && let Err(errors) = state
            .step_registry
            .validate_metadata(&step.kind, &step.metadata)
            .and_then(|()| {
                // Inline authoring: the completion contract is
                // the union of the kind bundle's fields and the step's
                // own authored fields.
                crate::step_registry::StepRegistry::validate_authored_fields(
                    &step.fields,
                    &step.metadata,
                )
            })
    {
        let msg = errors
            .iter()
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
            .join("; ");
        return (
            StatusCode::BAD_REQUEST,
            format!("invalid step metadata: {msg}"),
        )
            .into_response();
    }

    // OUTBOX (phase 2): STEP_CREATED (full row state, what the
    // rebuild consumes) records in the SAME transaction as the row.
    // The actor is stamped from the authenticated session per the
    // Level-B actor-stamping invariant. Sim / runner back-channel
    // paths (role=system-sim|system, or an `automation:`/`rule:` id)
    // include an `assignee_id` on the Step body that names the real
    // Employee taking on the work; we honor that as the audit actor
    // so step.created rows attribute to a person, not a process.
    // Otherwise the actor is the session's own identity — a human
    // operator, a named automation (`automation:<authority>`), or an
    // agent session (`<mode>:<model>`); a request with no identity is
    // the platform's, whoever its body names.
    //
    // Agents deliberately do NOT belong in `is_automation`. This flag
    // means "the caller is a proxy standing in for a person, so honor
    // the person it names" — the sim's whole purpose. An agent is not
    // a proxy: it IS the CPU that did the work, and redirecting its
    // attribution to `assignee_id` would erase exactly the agent
    // attribution the `<mode>:<model>` actor id exists to record.
    let is_automation = writer_is_proxy_reported(&state, &user);
    let actor = match (is_automation, step.assignee_id.as_deref()) {
        (true, Some(emp_id)) if !emp_id.is_empty() => {
            boss_core::actor::ActorId::Human(emp_id.to_string())
        }
        _ => user
            .ambient_actor()
            .unwrap_or_else(|| boss_core::actor::ActorId::Automation("platform".into())),
    };
    let mut stamp = state.publisher.stamp_with_actor(actor.clone()).await;
    // Step events inherit the parent packet's admission-fixed
    // partition (the packet, not the request's transport
    // context, is the source of truth). A step posted against a
    // missing Job keeps the chain default — Pg rejects it on the FK
    // anyway.
    if let Ok(Some(job)) = state.jobs.get_job(&job_id).await {
        stamp = stamp.with_partition(job.partition);
    }
    // The completion stamps are server-owned here as on the PUT
    // (c17871fe): a body cannot name who completed a step or when. A
    // step born `completed` is a completion, and carries the same
    // stamps the flip would have written; any other status has none.
    // The same stamps, from the same source: ONE read of the clock port
    // dates the day and the instant, as on the PUT (f3e78bdf) — not the
    // record stamp's wall time, which on a simulated instance is not
    // the day the step completed in.
    if step.status == StepStatus::Completed {
        let now = boss_clock_client::now_from(&state.clock).await;
        step.completed_by = Some(actor);
        step.completed_at = Some(now);
        step.completed_on = Some(now.date_naive());
    }
    // The plugin version the row will be stored at, stamped before the
    // event is built so the event carries it (backlog aba364fe).
    if let Err(e) = stamp_step_plugin_version(state.jobs.as_ref(), &mut step).await {
        return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
    }
    let step_event = stamp.event(events::STEP_CREATED, events::step_state_payload(&step));
    if let Err(e) = state
        .jobs
        .add_step_at(&step, stamp.timestamp, &[step_event])
        .await
    {
        return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
    }

    (
        StatusCode::CREATED,
        Json(serde_json::json!({ "id": step.id.to_string() })),
    )
        .into_response()
}

/// Dispatch path for the `workflow-publish` StepType — the
/// terminal step of every `workflow-design` Job. Reads
/// `workflow_spec` out of the step metadata, validates it, and
/// calls `WorkflowRegistry::publish_authored`. Returns the
/// published spec on success or a (status, message) pair the
/// caller can short-circuit with.
///
/// The stamp's `actor` + `now` ride into `publish_authored` so the
/// registry adapter records `jobs.kind.published` atomically with
/// the workflows row — the step path no longer emits its own copy.
///
/// Viability is NOT re-linted here: `publish_authored` runs
/// `workflow_lint::gate_active` itself, because it is one of the
/// paths that can set a row ACTIVE and every such path must refuse
/// on its own (a pre-check in one caller protects only that caller).
/// A refusal arrives as `WorkflowError::Unviable` and leaves as 422
/// with the problem list, matching `POST /api/workflows/{kind}/publish`.
/// `spec` as the registry would hold it had it been published as
/// `row`: the fields the registry writes on a publish (`version`,
/// `status`, `created_at`, `authoring_job_id`) taken from `row`, every
/// authored field from `spec` — so `row == published_as(spec, row)`
/// says `row` IS the publish of `spec` (backlog 558396ff, SF3).
fn published_as(
    spec: &crate::registry::WorkflowSpec,
    row: &crate::registry::WorkflowSpec,
) -> crate::registry::WorkflowSpec {
    crate::registry::WorkflowSpec {
        version: row.version,
        status: row.status,
        created_at: row.created_at,
        authoring_job_id: row.authoring_job_id,
        ..spec.clone()
    }
}

async fn dispatch_workflow_publish(
    registry: &dyn crate::registry::WorkflowRegistry,
    step: &boss_core::job::Step,
    job_id: boss_core::job::JobId,
    actor: &boss_core::actor::ActorId,
    now: chrono::DateTime<chrono::Utc>,
    insert_if_absent: bool,
    guard: crate::registry::PublishGuard<'_>,
) -> Result<crate::registry::WorkflowSpec, (StatusCode, String)> {
    let spec_value = step.metadata.get("workflow_spec").ok_or((
        StatusCode::BAD_REQUEST,
        "workflow-publish step missing required metadata field `workflow_spec`".to_string(),
    ))?;

    let spec: crate::registry::WorkflowSpec =
        serde_json::from_value(spec_value.clone()).map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                format!("`workflow_spec` did not deserialize as WorkflowSpec: {e}"),
            )
        })?;

    // PUBLISHED ONCE PER AUTHORING PACKET (backlog 558396ff). This runs
    // before the step write, and since car 88123ae0 that write can be
    // refused as stale — "nothing was written; send the same request
    // again" — AFTER this registry row was written. Each re-send then
    // published the same spec as one more version, retiring the last.
    // The row carries the packet that authored it, so a re-send finds
    // its own publish active and answers it instead of writing another —
    // but only a re-send of the SAME spec (the round-2 review of car
    // 983696b5, SF3). Keyed on the packet alone, a spec edited between
    // the refused attempt and its re-send was answered with the earlier
    // publish, and the step completed recording a spec the registry
    // never published. A different spec is a new publish.
    //
    // ITS OWN ROW, ACTIVE OR RETIRED (backlog 4bdb8150, the round-3
    // review of car 983696b5). Consulting only the ACTIVE row made a
    // concurrent publish last-writer-wins: another packet publishing the
    // same kind between this one's refused attempt and its re-send left
    // an active row that was not this packet's, so the re-send published
    // this spec again and retired the other packet's newer version. This
    // packet's publish happened once, and a later one superseding it does
    // not undo that; the re-send is answered with the row it wrote.
    //
    // A ROW THAT WAS PUBLISHED, NOT ONE THAT IS NOT A DRAFT (backlog
    // 50ded63d, the review of car e3c4a326, B1). A rejected row is a
    // draft that met traffic and lost: it was never published, so a
    // re-send that took it for this packet's publish completed the step
    // with no version live.
    let authored_here = Some(*job_id.inner().as_uuid());
    if !insert_if_absent
        && let Ok(versions) = registry.list_versions(&spec.kind).await
        && let Some(own) = versions.into_iter().rev().find(|row| {
            row.authoring_job_id == authored_here
                && row.status.was_published()
                && *row == published_as(&spec, row)
        })
    {
        return Ok(own);
    }

    let result = if insert_if_absent {
        registry
            .publish_authored_if_absent(spec, job_id, actor, now)
            .await
    } else {
        // The passkey rule binds this road too (backlog a4b57aca): a
        // workflow-publish step carries no signature, so over a live row
        // that is passkey-protected it is refused, judged inside the
        // write exactly as `POST /api/workflows/{kind}/publish` judges —
        // the same guard, reading the rule graph inside the write's
        // passkey-edges fence (review R3 of car 8715776d).
        registry
            .publish_authored_guarded(spec, job_id, guard, actor, now)
            .await
    };
    result.map_err(|e| match e {
        crate::registry::WorkflowError::CoverageUnavailable(message)
        | crate::registry::WorkflowError::StationsUnavailable(message) => {
            (StatusCode::SERVICE_UNAVAILABLE, message)
        }
        crate::registry::WorkflowError::Conflict(message) => (StatusCode::CONFLICT, message),
        crate::registry::WorkflowError::Unviable(problems) => {
            let mut msg = String::from("workflow-publish: spec is not viable:");
            for p in &problems {
                msg.push_str(&format!("\n  {p}"));
            }
            (StatusCode::UNPROCESSABLE_ENTITY, msg)
        }
        other => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("publish_authored failed: {other}"),
        ),
    })
}

/// What a step DEMANDS and what a request can actually PRODUCE.
///
/// ONE JUDGEMENT, CALLED FROM EVERY PATH THAT COMPLETES A STEP
/// (backlog 148549c5). This used to live only inside
/// `post_step_sign_off`, which made the control OPT-IN: a step reaches
/// that path only when it also declares a required sign-off role, and
/// everything else completes through the ordinary PUT below. Measured
/// on packet d5efbb3c, 2026-09-22 — the first presence-assured step in
/// the system was completed by a status flip with no ceremony, no
/// stamp and no refusal, and the host then ran the verb it was gating.
///
/// `assurance_required` is a property of the STEP, so the answer must
/// not depend on which door the caller used. §9a: one definition.
///
/// `Presence` is producible exactly one way — the gateway verified a
/// WebAuthn assertion over `sha256(shape_hash || ":" || nonce)` and
/// signed a ticket for it. The gateway listener verifies the signature,
/// and this service checks the returned claims against the step and actor.
/// Until backlog 72fe3640 (2026-09-24) the header held the ticket's
/// fields as plain JSON and was trusted because the gateway's edge strip
/// removes inbound `x-boss-*` — but the machine door (:7900) is
/// reachable without the gateway, so every machine-token holder could
/// stamp presence on any step as any person. The binding is then
/// re-checked against the step's CURRENT shape: a stale hash means the
/// content moved after the ceremony, and an approval must not survive
/// an edit it never saw.
pub(super) struct Assured {
    pub required: boss_core::job::Assurance,
    pub produced: boss_core::job::Assurance,
    pub presence_nonce: Option<String>,
    /// What to tell a caller that fell short, or "" when it did not.
    pub detail: &'static str,
    /// A presence claim was made and did not verify. Refused on every
    /// judged write, whatever the step requires: a claim this service
    /// cannot check is a forgery or a fault, and either one said aloud
    /// beats a stamp quietly downgraded to Session.
    pub unverified: bool,
    /// The request carried an `x-boss-presence` header at all — what the
    /// completion's record says of it, whatever it was worth.
    pub presented: bool,
    /// The step declares `human_only`, which is what raised `required`
    /// to presence when the step itself asked for less.
    pub human_only: bool,
}

impl Assured {
    pub fn falls_short(&self) -> bool {
        self.unverified || self.required > self.produced
    }

    /// The refusal both doors return, in one shape so a caller cannot
    /// tell which door it knocked on.
    pub fn refusal(&self) -> Response {
        if self.unverified {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!({
                    "error": "the presence claim on this request did not verify",
                    "required": self.required,
                    "produced": self.produced,
                    "detail": self.detail,
                })),
            )
                .into_response();
        }
        let mut body = serde_json::json!({
            "error": "step requires stronger assurance than this request carries",
            "required": self.required,
            "produced": self.produced,
            "detail": format!(
                "this step requires proof of presence — a passkey assertion bound \
                 to the step's shape hash.{}",
                self.detail
            ),
        });
        // A HUMAN-ONLY STEP SAYS SO, AND SAYS HOW (David, 2026-10-07).
        // This is the answer `boss step complete` and every machine
        // caller now meet on such a step, so it names the declaration,
        // why a passkey, and both ways out — a refusal that only said
        // "presence" would send the reader to find out why a step that
        // never declared presence asks for it.
        if self.human_only
            && let Some(obj) = body.as_object_mut()
        {
            obj.insert("human_only".into(), serde_json::Value::Bool(true));
            obj.insert("rule".into(), crate::human_only::PASSKEY_RULE.into());
            obj.insert(
                "ways_out".into(),
                serde_json::json!(crate::human_only::WAYS_OUT),
            );
        }
        (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response()
    }
}

/// What the presence-content refusal in `update_step` tells its caller
/// (backlog c0b56fd9).
const PRESENCE_CONTENT_HINT: &str = "write the content first through the merge door \
     (PATCH .../metadata), have every required role sign the step as it then stands \
     (POST .../sign-offs, each on a passkey ceremony), and complete with \
     {\"status\":\"completed\"} alone: the stamps carry the completion, and it needs no \
     ticket of its own (design 1ce67f7e). Only a presence step that names no sign-off role \
     carries a ceremony's ticket on the completing request. \
     A presence-assured step is not skipped: leave it open, or cancel the packet.";

/// What the completion-stamp refusals in `update_step` and `add_step`
/// tell their caller (backlog f3e78bdf, 6872e458).
const COMPLETION_STAMP_HINT: &str = "completed_by, completed_at and completed_on are stamped \
     by the server at the flip to completed: who signed the write, and one read of the clock \
     (the sim clock on a simulated instance). Send the status alone, or send back the values \
     you read; to correct a finished step's record, use boss correct.";

/// The completion stamps `step` carries that are not the ones stored:
/// the three are one record, judged by one rule at both step doors
/// (backlog 6872e458). `stored` is `None` for a step being created,
/// which has none. Until this, a body's `completed_on` was refused while
/// its `completed_by` and `completed_at` were dropped without a word.
fn moved_completion_stamps(step: &Step, stored: Option<&Step>) -> Vec<&'static str> {
    [
        (
            "completed_by",
            step.completed_by.as_ref() != stored.and_then(|s| s.completed_by.as_ref()),
        ),
        (
            "completed_at",
            step.completed_at != stored.and_then(|s| s.completed_at),
        ),
        (
            "completed_on",
            step.completed_on != stored.and_then(|s| s.completed_on),
        ),
    ]
    .into_iter()
    .filter_map(|(field, moved)| moved.then_some(field))
    .collect()
}

pub(super) fn judge_assurance(
    floor: boss_core::job::Assurance,
    step: &boss_core::job::Step,
    step_id_str: &str,
    user_id: &str,
    claim: Option<
        Result<boss_core::presence::PresenceTicket, boss_core::gateway_verifier::VerifyError>,
    >,
) -> Assured {
    use boss_core::gateway_verifier::VerifyError;
    // The step's own requirement wins when it is stronger than the
    // kind's floor; a Workflow may raise, never lower.
    //
    // AND `human_only` RAISES IT TO PRESENCE (David, 2026-10-07: "human-
    // only step completion should use passkey for enforcement"). The
    // declaration was enforced by the roster alone, on the id a caller
    // ASSERTS — and the machine door believes any id, so every holder of
    // the machine token could complete or stamp a human-only step as any
    // employee (review 3f7b70bc measured emp-ghost and emp-david, with no
    // presence, writing one). A passkey is the one proof of a person this
    // service can check, so a step reserved for a person asks for it —
    // here, in the one function both doors read their requirement from,
    // so the stamp and the completion cannot disagree about it. The
    // roster check stays beside it (`judge_completion`).
    let human_only = crate::human_only::declared(&step.metadata);
    let declared = step.assurance_required.unwrap_or_default().max(floor);
    let required = if human_only {
        declared.max(boss_core::job::Assurance::Presence)
    } else {
        declared
    };
    let shape = boss_core::job::step_shape_hash(&step.title, &step.metadata);
    // A claim carries the gateway's verdict before this step judges the
    // actor, step id and shape bound to the ticket.
    let (produced, presence_nonce, detail, unverified) = match &claim {
        Some(Ok(t)) if t.s == step_id_str && t.h == shape && t.i == user_id => (
            boss_core::job::Assurance::Presence,
            Some(t.n.clone()),
            "",
            false,
        ),
        Some(Ok(_)) => (
            boss_core::job::Assurance::Session,
            None,
            " A presence ticket WAS presented but did not match: either the step's \
             content changed after the ceremony (stale shape hash — re-run it against \
             the current content) or it was minted for a different step or actor.",
            false,
        ),
        Some(Err(VerifyError::InvalidCredential)) => (
            boss_core::job::Assurance::Session,
            None,
            "An x-boss-presence header was presented and did not verify: it is not a \
             ticket the gateway signed, or it has expired. Run the passkey ceremony through the gateway and \
             present the ticket it issues.",
            true,
        ),
        Some(Err(VerifyError::Unavailable)) => (
            boss_core::job::Assurance::Session,
            None,
            "An x-boss-presence header was presented and the session verifier is unavailable.",
            true,
        ),
        None => (
            boss_core::job::Assurance::Session,
            None,
            " Complete the passkey ceremony for this step \
             (POST /api/auth/passkey/assert/begin, then .../finish) and retry with \
             the issued ticket.",
            false,
        ),
    };
    Assured {
        required,
        produced,
        presence_nonce,
        detail,
        unverified,
        presented: claim.is_some(),
        human_only,
    }
}

/// What a request that leaves the open states was assured BY — the
/// answer of [`judge_completion`], and what the completion's marker
/// event records of it.
pub(super) struct CompletionAssured {
    pub required: boss_core::job::Assurance,
    /// `assured` on the `jobs.step.completed` marker, for a step that
    /// requires more than a session; `None` for one that does not.
    pub record: Option<serde_json::Value>,
}

/// THE ONE JUDGEMENT OF A COMPLETION'S ASSURANCE (design 1ce67f7e,
/// decided 2026-10-07; backlog 570c66e9). Every request that moves a
/// step out of its open states is judged here and nowhere else: the
/// status PUT and `POST .../complete-if` both run
/// `update_step_with_condition`, which calls this once (CLAUDE.md §9a —
/// two doors that judged separately are two doors that will disagree).
///
/// WHAT IT REPLACED. The completion was judged on the request's own
/// ticket alone ([`judge_assurance`]), and the stamps the step already
/// held were never consulted — so a step a passkey had just stamped
/// refused a bare completion 422, and the surfaces kept the stamp's
/// ticket client-side to send it a second time (`presenceTicketHeld`,
/// sign-off.js, b568044a): a credential held between two requests, a
/// two-minute race, and a failure whenever the stamp and the completion
/// happened on different surfaces. On the live registry all eight steps
/// that require presence also declare sign-off roles, so that second
/// proof was redundant in every case there was.
///
/// THE RULE, in the order it is judged:
///
/// 1. A header that does not verify is refused, whatever else is true
///    of the step. A claim this service cannot check is a forgery or a
///    fault; it is never ignored because the stamps would have sufficed.
/// 2. A step that requires only a session is assured by one.
/// 3. A presence step that declares sign-off roles completes on its
///    STAMPS: every required role holds a live stamp a passkey produced
///    over the step's current shape, inside the declared age
///    (`Step::stamped_presence`,
///    `boss_core::job::PRESENCE_STAMP_COMPLETES_FOR_HOURS`). The request
///    then needs a session only, and may come from any actor the
///    step-update policy admits — David's answer on `completer`: "think
///    about an admin grabbing 5 sign-offs". A ticket on the request is
///    not an alternative to a missing stamp: the roles are who approves,
///    and the completer's passkey is not theirs.
/// 4. A presence step with NO roles keeps the rule it had: the request
///    carries a verifying ticket for this step, shape and actor, because
///    that completion is the only act there is.
///
/// A HUMAN-ONLY STEP IS THE SAME JUDGEMENT WITH A PERSON IN IT (David,
/// 2026-10-07, item 570c66e9 `human_only_by_passkey_20261007`).
/// `judge_assurance` has already raised its requirement to presence, so
/// rules 3 and 4 apply to it whether or not it declared presence, and
/// the roster check that was the whole enforcement stays beside the
/// passkey — added to, not swapped for:
///
/// - rule 3 (roles): every stamp that carries it is BY A PERSON
///   (`human_only::person_check` on the stamp's authority). Who sends
///   the completion is then free — his second sentence: "I stamp the
///   instructions so the step no longer requires human completion".
/// - rule 4 (no roles): the actor sending the completion is a person,
///   and the ticket is theirs. Asked BEFORE the ticket, so an automation
///   is told it is not a person (403, as it always was) rather than sent
///   to run a ceremony it has no passkey for.
///
/// The completer's roster check used to stand alone above this call
/// (adac8fa4). It lives here now so the two arms cannot drift: with
/// roles it moved from the completer to the signers; without, it stayed
/// on the completer.
///
/// Read off `step` as STORED, never the body laid over it: the caller
/// refuses a completing write that moves anything the stamps signed.
/// The clock is the port the sign-off door stamps with, read only when a
/// stamp's age is actually in question.
pub(super) async fn judge_completion(
    ticket: Assured,
    step: &boss_core::job::Step,
    job_id: &boss_core::job::JobId,
    clock: &Arc<dyn boss_clock_client::ClockClient>,
    roster: Option<&dyn crate::owner_resolution::RosterLookup>,
    actor_id: &str,
) -> Result<CompletionAssured, Response> {
    use boss_core::job::{Assurance, PRESENCE_STAMP_COMPLETES_FOR_HOURS, StampedPresence};
    if ticket.unverified {
        return Err(ticket.refusal());
    }
    let required = ticket.required;
    if required < Assurance::Presence {
        return Ok(CompletionAssured {
            required,
            record: None,
        });
    }
    let now = if step.sign_offs_required.is_empty() {
        // Not read: `stamped_presence` answers NoRoles before any date.
        chrono::DateTime::<chrono::Utc>::UNIX_EPOCH
    } else {
        boss_clock_client::now_from(clock).await
    };
    match step.stamped_presence(now) {
        StampedPresence::NoRoles => {
            if ticket.human_only
                && let Err(why) = crate::human_only::person_check(roster, actor_id).await
            {
                return Err((
                    StatusCode::FORBIDDEN,
                    Json(crate::human_only::completion_refusal_body(
                        &step.id.to_string(),
                        &step.title,
                        step.metadata.get("authority_role").and_then(|v| v.as_str()),
                        actor_id,
                        &why,
                    )),
                )
                    .into_response());
            }
            if ticket.falls_short() {
                return Err(ticket.refusal());
            }
            let mut record = serde_json::json!({
                "required": required,
                "by": "ticket",
                "ticket_presented": ticket.presented,
                "presence_nonce": ticket.presence_nonce,
            });
            if ticket.human_only {
                record["human_only"] = true.into();
                record["person"] = actor_id.into();
            }
            Ok(CompletionAssured {
                required,
                record: Some(record),
            })
        }
        StampedPresence::Carried(stamps) => {
            if ticket.human_only {
                for st in &stamps {
                    if let Err(why) =
                        crate::human_only::person_check(roster, &st.authority_id).await
                    {
                        return Err((
                            StatusCode::FORBIDDEN,
                            Json(crate::human_only::stamp_refusal_body(
                                &step.id.to_string(),
                                &step.title,
                                &st.role,
                                &st.authority_id,
                                st.stamped_at,
                                &why,
                            )),
                        )
                            .into_response());
                    }
                }
            }
            let mut record = serde_json::json!({
                "required": required,
                "by": "stamps",
                "ticket_presented": ticket.presented,
                "judged_at": now,
                "stamps": stamps
                    .iter()
                    .map(|st| serde_json::json!({
                        "role": st.role,
                        "authority_id": st.authority_id,
                        "stamped_at": st.stamped_at,
                        "presence_nonce": st.presence_nonce,
                    }))
                    .collect::<Vec<_>>(),
            });
            if ticket.human_only {
                record["human_only"] = true.into();
            }
            Ok(CompletionAssured {
                required,
                record: Some(record),
            })
        }
        StampedPresence::Owed(owed) => {
            let sentences = owed
                .iter()
                .map(|o| o.sentence())
                .collect::<Vec<_>>()
                .join("; ");
            let roles: Vec<&str> = owed.iter().map(|o| o.role.as_str()).collect();
            Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!({
                    "error": "this step completes on its sign-off stamps, and they do not \
                              carry it",
                    "completes_on": "stamps",
                    "human_only": ticket.human_only,
                    "assurance_required": required,
                    // The key the sign-offs-incomplete 409 names its
                    // roles under, so a surface offers these signatures
                    // again by the reading it already has.
                    "missing_or_stale_roles": roles,
                    "owed": owed,
                    "max_stamp_age_hours": PRESENCE_STAMP_COMPLETES_FOR_HOURS,
                    "detail": format!(
                        "this step {} and completes on its sign-off stamps: \
                         every required role holds a live passkey stamp over the current \
                         content, none older than {PRESENCE_STAMP_COMPLETES_FOR_HOURS} hours. \
                         Here: {sentences}. Have each role named sign again at POST \
                         /api/jobs/{job_id}/steps/{}/sign-offs with a fresh passkey ceremony \
                         over the step as it stands; the completion itself then carries no \
                         ticket, and any actor that may update the step can send it.",
                        if ticket.human_only {
                            "is human_only (a person's passkey is the proof)"
                        } else {
                            "requires presence"
                        },
                        step.id
                    ),
                })),
            )
                .into_response())
        }
    }
}

async fn recorded_completion<R: JobsRepository>(
    jobs: &R,
    request: &crate::conditional_completion::CompletionRequest,
    step: &Step,
    caller: &str,
) -> Result<Option<crate::conditional_completion::CompletionReceipt>, crate::port::JobsError> {
    if step.status != StepStatus::Completed {
        return Ok(None);
    }
    let Some(event) = jobs
        .recorded_event(request.event_id(&step.job_id, &step.id, caller))
        .await?
    else {
        return Ok(None);
    };
    let recorded = event
        .payload
        .get(crate::conditional_completion::RECEIPT_KEY)
        .cloned()
        .and_then(|value| {
            serde_json::from_value::<crate::conditional_completion::RecordedCompletion>(value).ok()
        });
    Ok(recorded
        .filter(|record| {
            record.request == *request
                && record.caller == caller
                && record.authenticated_by(&event, step)
        })
        .map(|record| record.receipt))
}

pub(super) async fn update_step<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path((id, step_id_str)): Path<(String, String)>,
    CurrentUser(user): CurrentUser,
    caller: Option<axum::Extension<crate::field_writer::CredentialedCaller>>,
    // The presence claim rides here, exactly as it does on the sign-off
    // door: `x-boss-presence`, the gateway's signed ticket, verified by
    // `judge_assurance` before it is believed, so this handler judges
    // the same way (backlog 148549c5; verification 72fe3640).
    headers: axum::http::HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> Response {
    update_step_with_condition(
        state,
        (id, step_id_str),
        user,
        headers,
        body,
        None,
        caller.map(|axum::Extension(value)| value),
    )
    .await
}

pub(super) async fn complete_step_if<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path((id, step_id_str)): Path<(String, String)>,
    CurrentUser(user): CurrentUser,
    headers: axum::http::HeaderMap,
    caller: Option<axum::Extension<crate::field_writer::CredentialedCaller>>,
    Json(request): Json<crate::conditional_completion::CompletionRequest>,
) -> Response {
    if user.id.trim().is_empty()
        || boss_core::roles::is_anonymous_visitor(&user.id, &user.role)
        || user.ambient_actor().is_none()
    {
        return (
            StatusCode::FORBIDDEN,
            "conditional completion requires an authenticated named writer",
        )
            .into_response();
    }
    if !request.valid() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid conditional completion expectation or evidence",
        )
            .into_response();
    }
    update_step_with_condition(
        state,
        (id, step_id_str),
        user,
        headers,
        serde_json::json!({"status": "completed"}),
        Some(StepWriteCondition::Completion(request)),
        caller.map(|axum::Extension(value)| value),
    )
    .await
}

pub(super) async fn retire_changes_alarm<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path(ids): Path<(String, String)>,
    CurrentUser(user): CurrentUser,
    headers: axum::http::HeaderMap,
    caller: Option<axum::Extension<crate::field_writer::CredentialedCaller>>,
    Json(retirement): Json<crate::changes_alarm_retirement::Retirement>,
) -> Response {
    if user.id != crate::changes_alarm_retirement::RETIREMENT_ACTOR {
        return (
            StatusCode::FORBIDDEN,
            "only the alarm retirement rule may use this door",
        )
            .into_response();
    }
    let completion = retirement.completion();
    if !completion.valid() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid retirement expectation",
        )
            .into_response();
    }
    update_step_with_condition(
        state,
        ids,
        user,
        headers,
        serde_json::json!({"status": "completed"}),
        Some(StepWriteCondition::Retirement(completion, retirement)),
        caller.map(|axum::Extension(value)| value),
    )
    .await
}

/// `POST /api/jobs/{id}/steps/{step_id}/admit` — HAND THE PACKET TO THE
/// STATION its ready `at-station` step names (backlog 074cb7c8, approved
/// by David 2026-12-05). The station's frame is admitted onto the packet
/// and the step goes active in one transaction; a retry answers the same
/// frame. 200 `{"admitted": frame}`; 409 `{"refused": why}` when the
/// station cannot take it, the reason recorded on the step, which stays
/// ready. Gated like every step write: (Update, step), scoped to the packet.
pub(super) async fn hand_off_to_station<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path((id, step_id_str)): Path<(String, String)>,
    CurrentUser(user): CurrentUser,
) -> Response {
    let scope = match state.policy.ask(&user, controls::UPDATE_STEP).await {
        Ok(Decision::Deny { reason }) => return (StatusCode::FORBIDDEN, reason).into_response(),
        Ok(Decision::Allow { scope }) => scope,
        Err(e) => return e.into_response(),
    };
    let job_id = match super::jobs::resolve_path_job_id(&state, &id).await {
        Ok(job_id) => job_id,
        Err(refusal) => return refusal,
    };
    let Some(step_id) = parse_step_id(&step_id_str) else {
        return step_not_found();
    };
    let step = match state.jobs.get_step(&step_id).await {
        Ok(Some(step)) if step.job_id == job_id => step,
        Ok(_) => return step_not_found(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let job = match state.jobs.get_job(&job_id).await {
        Ok(job) => job,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    if !step_writable(&user, &scope, job.as_ref(), &step) {
        return (
            StatusCode::FORBIDDEN,
            "this grant does not reach the packet this step belongs to",
        )
            .into_response();
    }
    let actor = user
        .ambient_actor()
        .unwrap_or_else(|| boss_core::actor::ActorId::Automation("platform".into()));
    let stamp = state.publisher.stamp_with_actor(actor).await;
    match state
        .jobs
        .hand_off_to_station_at(&job_id, step_id, &stamp)
        .await
    {
        Ok(crate::station_frames::HandOff::Admitted(frame)) => {
            Json(serde_json::json!({ "admitted": frame })).into_response()
        }
        Ok(crate::station_frames::HandOff::Refused(why)) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "refused": why })),
        )
            .into_response(),
        Err(crate::port::JobsError::SelectionConflict(why)) => {
            (StatusCode::CONFLICT, why).into_response()
        }
        Err(crate::port::JobsError::NotFound(_) | crate::port::JobsError::StepNotFound(_)) => {
            step_not_found()
        }
        Err(crate::port::JobsError::OverBudget(why)) => {
            (StatusCode::PAYLOAD_TOO_LARGE, why.to_string()).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AutomaticNomination {
    assignee_id: String,
    why: String,
    by: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    at: Option<String>,
}

pub(super) enum StepWriteCondition {
    Completion(crate::conditional_completion::CompletionRequest),
    Retirement(
        crate::conditional_completion::CompletionRequest,
        crate::changes_alarm_retirement::Retirement,
    ),
    Nomination(serde_json::Value),
    Return(crate::step_release::StepReturn),
}

/// Returns whether this write judged a review, so the metadata door can
/// carry the version of the step it judged into its merge.
async fn judge_review_nomination<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    job: Option<&Job>,
    step: &Step,
    holder: &str,
) -> Result<bool, Response> {
    use crate::eligibility::{self, NotOffered, RunFact};

    // Use the active agent-block fallback for older car steps. A missing
    // or unreadable active row leaves their review rule unknown. New
    // steps with the predicate on their own row need no workflow read.
    let resolved;
    let step = if !eligibility::is_review(step)
        && step.spec_slug.is_some()
        && crate::agent_spec::projected(&step.metadata).is_none()
        && let Some(job) = job.filter(|job| job.kind == crate::regions::CAR_KIND)
        && let Some(registry) = &state.kind_registry
    {
        let active = registry.get_active(&job.kind).await.map_err(|error| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                format!("reading the active workflow for {} failed: {error}", job.id),
            )
                .into_response()
        })?;
        resolved = crate::agent_spec::resolved(step, Some(&active));
        &resolved
    } else {
        step
    };
    let not_the_reviewer = eligibility::declares(step, eligibility::Predicate::NotTheReviewer);
    if !eligibility::is_review(step) && !not_the_reviewer {
        return Ok(false);
    }
    let job = job.ok_or_else(step_not_found)?;

    // The nominee's seat is resolved by id or alias, as at claim time.
    // A failed registry or latest-green read cannot establish independence.
    let holder = holder.trim();
    let agent = match &state.agent_budget {
        Some(door) => door.caller_row(holder).await.map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("agents registry could not answer for {holder}: {error}"),
            )
                .into_response()
        })?,
        None => None,
    };
    let is_holder = |id: &str| {
        id == holder
            || agent
                .as_ref()
                .is_some_and(|row| row.id == id || row.aliases.iter().any(|alias| alias == id))
    };
    // NOT THE REVIEWER (backlog 74515a2c, design efb0e44d D2/D4): the
    // claim door's predicate, judged before any assignment is recorded.
    if not_the_reviewer {
        let reviewers = super::release::reviewers_for_release(state, job)
            .await
            .map_err(|error| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!(
                        "reading the release review history for {} failed: {error}",
                        job.id
                    ),
                )
                    .into_response()
            })?;
        let is_reviewer = |id: &str| {
            id.eq_ignore_ascii_case(holder)
                || agent.as_ref().is_some_and(|row| {
                    row.id.eq_ignore_ascii_case(id)
                        || row
                            .aliases
                            .iter()
                            .any(|alias| alias.eq_ignore_ascii_case(id))
                })
        };
        if let Some(refused) = eligibility::reviewer_refusal(step, &reviewers, is_reviewer) {
            let body = super::stations::reviewer_refusal_body(refused, step, holder);
            return Err((StatusCode::FORBIDDEN, Json(body)).into_response());
        }
    }
    if !eligibility::is_review(step) {
        return Ok(true);
    }
    let run_agents = super::stations::review_run_agents(state.jobs.as_ref(), [job])
        .await
        .map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("reading the latest green for {} failed: {error}", job.id),
            )
                .into_response()
        })?;
    let run_agent = run_agents.get(&job.id.to_string()).map(String::as_str);
    let refused = eligibility::review_refusal(job, step, RunFact::Read(run_agent), is_holder);
    let mut body = match refused {
        None => return Ok(true),
        Some(NotOffered::IsLatestEditor(editor)) => serde_json::json!({
            "error": "the car's latest editor cannot be assigned its review",
            "latest_editor": editor.actor,
            "latest_editor_from": editor.source.as_str(),
        }),
        Some(NotOffered::NoEditorRecorded) => serde_json::json!({
            "error": "this car records no editor, so no seat may be assigned its review",
        }),
    };
    body["step_id"] = serde_json::json!(step.id);
    body["holder"] = serde_json::json!(holder);
    body["rule"] = serde_json::json!("not-latest-editor");
    Err((StatusCode::FORBIDDEN, Json(body)).into_response())
}

/// Commits the one nomination record and its holder together. A
/// separate door makes older Jobs APIs refuse this request outright.
pub(super) async fn nominate_if_unassigned<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path(ids): Path<(String, String)>,
    CurrentUser(user): CurrentUser,
    headers: axum::http::HeaderMap,
    caller: Option<axum::Extension<crate::field_writer::CredentialedCaller>>,
    Json(nomination): Json<AutomaticNomination>,
) -> Response {
    if nomination.assignee_id.trim().is_empty()
        || nomination.assignee_id.trim() != nomination.assignee_id
        || nomination.by.trim().is_empty()
        || nomination.why.trim().is_empty()
        || nomination
            .at
            .as_ref()
            .is_some_and(|at| chrono::DateTime::parse_from_rfc3339(at).is_err())
    {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid nomination record",
        )
            .into_response();
    }
    let nomination = serde_json::json!(nomination);
    if nomination.to_string().len() > 4096 {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            "nomination record exceeds 4096 bytes",
        )
            .into_response();
    }
    update_step_with_condition(
        state,
        ids,
        user,
        headers,
        serde_json::json!({"assignee_id": nomination["assignee_id"]}),
        Some(StepWriteCondition::Nomination(nomination)),
        caller.map(|axum::Extension(value)| value),
    )
    .await
}

/// `POST /api/jobs/{id}/steps/{step_id}/return-claim` — GIVE BACK THE STEP
/// AN ENDED RUN HELD, in one commit ([`crate::step_release::ClaimReturn`];
/// backlog ea0b576b, design a0951d90). 204 when it went back; 200 with the
/// record that stands when this run's claim went back before, nothing
/// written; 409 `step_changed` when the step is another claim. It takes no
/// authority the two writes it replaces did not: the step PUT's policy,
/// scope and every refusal judge it.
///
/// A REVIEW GOING BACK ([`crate::step_release::ReviewReturn`]) takes the
/// same door and keeps its run edge. Its body states every fact of the step
/// it was decided on ([`crate::step_release::ReviewJudged`]): one left out
/// is 422, one that has moved is 409 `step_changed`, each naming the fact,
/// and a step that is no car's review is 422. Nothing is written by any.
pub(super) async fn return_claim<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path(ids): Path<(String, String)>,
    CurrentUser(user): CurrentUser,
    headers: axum::http::HeaderMap,
    caller: Option<axum::Extension<crate::field_writer::CredentialedCaller>>,
    Json(returned): Json<crate::step_release::StepReturn>,
) -> Response {
    if let Some(why) = returned.refusal() {
        return (StatusCode::UNPROCESSABLE_ENTITY, why).into_response();
    }
    let body = serde_json::json!({
        "status": "ready",
        "assignee_id": returned.assignee_id(),
        (crate::flow_resources::EXIT_CLAIM_KEY): returned.resource_claim_id(),
    });
    update_step_with_condition(
        state,
        ids,
        user,
        headers,
        body,
        Some(StepWriteCondition::Return(returned)),
        caller.map(|axum::Extension(value)| value),
    )
    .await
}

pub(super) async fn get_step_version<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path((id, step_id_str)): Path<(String, String)>,
    CurrentUser(user): CurrentUser,
) -> Response {
    let scope = match job_read_scope(&state, &user).await {
        Ok(scope) => scope,
        Err(refusal) => return refusal,
    };
    let Some(step_id) = parse_step_id(&step_id_str) else {
        return (StatusCode::BAD_REQUEST, "invalid job or step id").into_response();
    };
    // A short job segment resolves (backlog 97f98011); the step id does not.
    let job_id = match super::jobs::readable_path_job(&state, &user, &scope, &id).await {
        Ok(job) => job.id,
        Err(refusal) => return refusal,
    };
    match state.jobs.get_step_versioned(&step_id).await {
        Ok(Some((step, version))) if step.job_id == job_id => Json(
            serde_json::json!({"step": step, "version": version.scoped_token(&job_id, &step_id)}),
        )
        .into_response(),
        Ok(_) => step_not_found(),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            "versioned step read unavailable",
        )
            .into_response(),
    }
}

/// `GET /api/jobs/{id}/steps/{step_id}/completion-check` (design a62c9eac
/// D5, backlog 4aac7fa7): what the step's completion contract would say of
/// completing it as it stands. Nothing is written, so a page asks this
/// before it asks for a passkey. `refused` is the contract's own words, or
/// null; `contract` is null for a step whose protocol names none. A judgement
/// that could not be made is the 500 the completing door gives.
///
/// The contract alone. The completing door also judges blockers, sign-offs,
/// presence and required fields, and it asks the contract again.
pub(super) async fn step_completion_check<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path((id, step_id)): Path<(String, String)>,
    CurrentUser(user): CurrentUser,
) -> Response {
    let scope = match job_read_scope(&state, &user).await {
        Ok(scope) => scope,
        Err(refusal) => return refusal,
    };
    let Some(step_id) = parse_step_id(&step_id) else {
        return (StatusCode::BAD_REQUEST, "invalid job or step id").into_response();
    };
    let job = match super::jobs::readable_path_job(&state, &user, &scope, &id).await {
        Ok(job) => job,
        Err(refusal) => return refusal,
    };
    let mut step = match state.jobs.get_step(&step_id).await {
        Ok(Some(step)) if step.job_id == job.id => step,
        Ok(_) => return step_not_found(),
        Err(_) => {
            return (StatusCode::SERVICE_UNAVAILABLE, "step read unavailable").into_response();
        }
    };
    if matches!(step.status, StepStatus::Completed | StepStatus::Skipped) {
        return (StatusCode::CONFLICT, "this step is settled already").into_response();
    }
    step.status = StepStatus::Completed;
    let registry = state.kind_registry.as_ref();
    let judged = async {
        let jobs = state.jobs.as_ref();
        let contract = crate::completion_contract::declaration(registry, jobs, &job, &step).await?;
        let refused = crate::completion_contract::validate(
            registry,
            &state.contracts_in_force(),
            jobs,
            &job,
            &step,
            &user,
        )
        .await
        .err();
        match refused {
            Some(why) if crate::completion_contract::unread(&why).is_some() => Err(why),
            refused => Ok((contract, refused.map(|why| why.to_string()))),
        }
    };
    match judged.await {
        Ok((contract, refused)) => {
            Json(serde_json::json!({"contract": contract, "refused": refused})).into_response()
        }
        Err(why) => contract_refusal(&job, &why),
    }
}

/// The step PUT's whole judgement and write. Also the readiness sweep's
/// door for a ready marker whose `step.ready` was lost (backlog
/// ee399c2c): the same PUT the event's rule sends, in process.
pub(super) async fn update_step_with_condition<
    R: JobsRepository + 'static,
    B: EventBus + 'static,
>(
    state: Arc<JobsApiState<R, B>>,
    ids: (String, String),
    user: User,
    headers: axum::http::HeaderMap,
    body: serde_json::Value,
    condition: Option<StepWriteCondition>,
    caller: Option<crate::field_writer::CredentialedCaller>,
) -> Response {
    let (condition, nomination, returned, retirement) = match condition {
        Some(StepWriteCondition::Completion(request)) => (Some(request), None, None, None),
        Some(StepWriteCondition::Retirement(request, guard)) => {
            (Some(request), None, None, Some(guard))
        }
        Some(StepWriteCondition::Nomination(record)) => (None, Some(record), None, None),
        Some(StepWriteCondition::Return(returned)) => (None, None, Some(returned), None),
        None => (None, None, None, None),
    };
    let (id, step_id_str) = ids;
    // The job segment is the id the page was opened with, so a short one
    // resolves as at the job doors — ambiguous 409, absent 404 (backlog
    // 97f98011: the completion PUT of a ratify refused 400 here). The
    // step id below stays a full uuid, and the step must still belong to
    // the job this resolves to.
    let job_id = match super::jobs::resolve_path_job_id(&state, &id).await {
        Ok(job_id) => job_id,
        Err(refusal) => return refusal,
    };
    let step_id = match parse_step_id(&step_id_str) {
        Some(id) => id,
        None => return (StatusCode::BAD_REQUEST, "invalid step id").into_response(),
    };
    // The step-metadata keys the writer judged this write on, in the
    // header the merge door reads (cd1f68c6), read before anything else
    // is: one that cannot be read is refused, never dropped into the
    // unjudged write it asked not to be. Judged at the foot, against the
    // row the version compare freezes.
    let judged = match headers.get(crate::step_metadata_write::EXPECT_HEADER) {
        None => None,
        Some(raw) => match crate::step_metadata_write::expectation_from_header(raw.as_bytes()) {
            Ok(judged) => Some(judged),
            Err(why) => return (StatusCode::BAD_REQUEST, why).into_response(),
        },
    };
    // The step of this packet the writer judged OPEN, when it names one
    // (backlog 130ecb26; `crate::while_open`): judged by the adapter
    // under the write's own lock at the foot. One that is not a step id
    // is refused, never dropped into the unjudged write it asked not to be.
    let while_open = match headers.get(crate::while_open::HEADER) {
        None => None,
        Some(raw) => match raw.to_str().ok().and_then(parse_step_id) {
            Some(open) => Some(open),
            None => {
                return (
                    StatusCode::BAD_REQUEST,
                    format!("{} is not a step id", crate::while_open::HEADER),
                )
                    .into_response();
            }
        },
    };
    // The packet keys the writer judged (backlog 4d416279;
    // `crate::while_packet_reads`), read and judged the same way.
    let packet_reads = match headers.get(crate::while_packet_reads::HEADER) {
        None => None,
        Some(raw) => match crate::while_packet_reads::from_header(raw.as_bytes()) {
            Ok(expect) => Some(expect),
            Err(why) => return (StatusCode::BAD_REQUEST, why).into_response(),
        },
    };
    if retirement.is_some() && (while_open.is_some() || packet_reads.is_some()) {
        return (
            StatusCode::BAD_REQUEST,
            "alarm retirement has its own write guard",
        )
            .into_response();
    }
    // One write is judged on one or the other: no caller needs both, and
    // honouring one in silence would land a write unjudged on the other.
    if while_open.is_some() && packet_reads.is_some() {
        return (
            StatusCode::BAD_REQUEST,
            format!(
                "send {} or {}, not both",
                crate::while_open::HEADER,
                crate::while_packet_reads::HEADER
            ),
        )
            .into_response();
    }

    // Audit-write authorization. Every step PUT emits at least a
    // STEP_UPDATED row below, so the write is gated here on a coarse
    // (Update, step) decision — the caller's role must be permitted to
    // update steps at all. The sign-off transition adds the role-scoped
    // `step-signoff:<role>` authority on top (see further down).
    // Simulator traffic is allowed by the SimBypassPolicyClient on a sim
    // instance, for a sim caller only (backlog 85e7f10f; the write is
    // still stamped `_simulated`), so this gate never stalls a regen.
    // The grant's SCOPE is judged against the packet once it is read
    // (`step_writable`, backlog 0a8a2463).
    let scope = match state.policy.ask(&user, controls::UPDATE_STEP).await {
        Ok(Decision::Deny { reason }) => {
            return (StatusCode::FORBIDDEN, reason).into_response();
        }
        Ok(Decision::Allow { scope }) => scope,
        Err(e) => {
            return e.into_response();
        }
    };

    // PATCH semantics: fetch the current step, then overlay the caller's
    // body on top. Any field the caller omits keeps its current value,
    // so clients can send `{"status": "completed"}` without having to round-
    // trip the whole Step. Full replacements still work — a body that
    // includes every field just overwrites everything.
    //
    // Read WITH its version: the write at the foot lands only over the
    // row as this read saw it (backlog 6ec22d71).
    let (old, old_version) = match state.jobs.get_step_versioned(&step_id).await {
        Ok(Some(read)) => read,
        Ok(None) => {
            return if condition.is_some() {
                (
                    StatusCode::NOT_FOUND,
                    Json(CompletionOutcome::NotFound { step_id }),
                )
                    .into_response()
            } else {
                (StatusCode::NOT_FOUND, "step not found").into_response()
            };
        }
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    // Same containment rule as the metadata PATCH and the claim route,
    // which have carried it all along — this handler did not, and it is
    // the most-used write of the three (packet 730ea77e). The step is
    // found by its OWN id, so without this the path's job id is
    // decorative: a fabricated one was accepted live on 2026-09-21, the
    // step flipped on the real packet, and the caller got 204. What it
    // costs is below this line, not here — a job id naming nothing
    // makes `parent_job` `None`, the event's subject and workflow fall
    // back to empty strings, and the `if let Some(job)` at the foot
    // skips BOTH the re-evaluator and the terminal close. The packet is
    // left wedged with no error anywhere.
    if old.job_id != job_id {
        return (StatusCode::NOT_FOUND, "step not on this job").into_response();
    }

    // A delayed matchmaking event must not replace newer operator intent.
    // This judgment shares the final row-version CAS with the assignment:
    // a nomination merged after this read invalidates the write too.
    // Defer the refusal until the packet's scope has been authorized below.
    let assignment_refusal = || {
        if old.status == StepStatus::Ready
            && body
                .get("automatic_assignment")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            && let Some(target) = body.get("assignee_id").and_then(serde_json::Value::as_str)
        {
            let requested = old.metadata.get(NOMINATION_REQUESTED);
            // The one reading of "the nomination still stands", shared
            // with the dispatcher's run-close release (item 740b25b2).
            let standing =
                crate::step_release::standing_nomination(&old.metadata, NOMINATION_REQUESTED);
            if old
                .assignee_id
                .as_deref()
                .is_some_and(|holder| !holder.trim().is_empty() && holder != target)
                || standing.is_some_and(|actor| actor != target)
            {
                return Some((StatusCode::CONFLICT, Json(serde_json::json!({
                "code":crate::step_release::AUTOMATIC_ASSIGNMENT_SUPERSEDED,
                "error":"automatic assignment cannot replace the current holder or a newer explicit nomination",
                "step_id":step_id.to_string(),
                "holder":old.assignee_id,
                "nomination_requested":requested
            }))).into_response());
            }
        }
        None
    };

    // The parent packet, fetched ONCE: the event stamp inherits its
    // partition, the step.done / step.assigned markers read
    // its Subject identity, and the re-evaluator runs against it.
    // The step write below never touches the jobs row, so this read
    // stays current through all of those. (The auto-close pass at
    // the bottom re-fetches — close_job_on_terminal may have closed
    // the Job in between.)
    //
    // A READ THAT FAILS IS REFUSED, NOT READ AS "NO PACKET" (backlog
    // 5186c5e1). This was `.ok().flatten()`, so a storage error became
    // `None`: the abort exemption and the predicate gate below both
    // read no protocol (`protocol_reading` answers `Unpaired` for no
    // packet), a terminal waiting on a job marker completed without it,
    // and the close at the foot was skipped — a completed terminal on
    // an open packet, answered 204. A gate that cannot read its
    // protocol does not open. `Ok(None)` — a read that answered, with
    // no row — stays `None` and is judged as it always was; only the
    // read that did not answer is refused.
    let parent_job = match state.jobs.get_job(&job_id).await {
        Ok(job) => job,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("reading packet {job_id} failed, so its step is not written: {e}"),
            )
                .into_response();
        }
    };
    // THE PACKET IS IN THE CALLER'S SCOPE, OR THE STEP IS ALREADY THEIRS
    // (backlog 0a8a2463). Judged on the STORED step, before the body is
    // laid over it: a PUT naming the caller as holder is exactly the
    // write that must not be able to make itself admissible.
    if !step_writable_reported(&state, &user, &scope, parent_job.as_ref(), &old) {
        return step_not_found();
    }

    // The alarm must leave even a same-target manual reason alone. A
    // person records intent before assigning, so a blank holder alone
    // is insufficient. The final row-version compare freezes all three
    // facts through the write (backlog abcd8e8e).
    if nomination.is_some()
        && (old.status != StepStatus::Ready
            || old
                .assignee_id
                .as_deref()
                .is_some_and(|holder| !holder.trim().is_empty())
            || old
                .metadata
                .get(NOMINATION_REQUESTED)
                .is_some_and(|record| !record.is_null()))
    {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "code": crate::step_release::AUTOMATIC_ASSIGNMENT_SUPERSEDED,
                "error": "automatic nomination requires a ready step without a holder or nomination",
                "step_id": step_id.to_string(),
            })),
        )
            .into_response();
    }

    // Judged on the row the version compare freezes through the write, so
    // a claim, a hand or a second return that lands after this line is
    // refused there (backlog ea0b576b).
    if let Some(returned) = &returned {
        if !returned.may_be_asked_of(parent_job.as_ref().map(|job| job.kind.as_str()), &old) {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!({
                    "error": "this step is not a car's review, so it takes no review's return; \
                              nothing was written",
                    "step_id": step_id.to_string(),
                })),
            )
                .into_response();
        }
        match returned.judge(&old) {
            crate::step_release::ReturnJudged::Held => {}
            crate::step_release::ReturnJudged::AlreadyReturned(record) => {
                return Json(serde_json::json!({
                    "outcome": "already_returned", "record": record,
                }))
                .into_response();
            }
            crate::step_release::ReturnJudged::Moved => {
                return (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({
                        "error": crate::step_metadata_write::STEP_CHANGED_ERROR,
                        "code": crate::step_metadata_write::STEP_CHANGED_CODE,
                        "step_id": step_id.to_string(),
                        "hint": format!("nothing was written; {}", returned.moved(&old)),
                    })),
                )
                    .into_response();
            }
        }
    }

    if let Some(refusal) = assignment_refusal() {
        return refusal;
    }

    // A credential proves the executor; policy still grants authority.
    // Judge before overlay and preserve the versioned write below, so a
    // concurrent change cannot remove the declaration we just judged.
    let executor = match crate::credential_executor::judge(
        &old.metadata,
        caller.as_ref(),
        parent_job
            .as_ref()
            .and_then(|j| j.metadata.get(crate::field_writer::HOST_KEY))
            .and_then(|h| h.as_str()),
    ) {
        Ok(c) => c,
        Err(why) => {
            return (
                StatusCode::CONFLICT,
                Json(crate::credential_executor::refusal(
                    &old.metadata,
                    &user.id,
                    &why,
                )),
            )
                .into_response();
        }
    };
    if let Some(c) = executor
        && body
            .get("assignee_id")
            .is_some_and(|v| v.as_str() != Some(c.actor_id.as_str()))
    {
        return (
            StatusCode::CONFLICT,
            Json(crate::credential_executor::refusal(
                &old.metadata,
                &user.id,
                "a credentialed execution is assigned to its authenticated actor",
            )),
        )
            .into_response();
    }

    if let Some(request) = &condition {
        match state.step_registry.get(&old.kind) {
            Some(kind)
                if kind.conditional_completion
                    == crate::step_registry::ConditionalCompletion::RowAndOutbox => {}
            declared => {
                return (StatusCode::CONFLICT, Json(CompletionOutcome::UnsupportedCapability {
                    step_id: old.id, kind: old.kind.clone(),
                    capability: declared.map(|kind| kind.conditional_completion),
                    error: "this kind has no supported atomic row-and-outbox conditional completion; no evidence, completion or inline effect was written".into(),
                })).into_response();
            }
        }
        if matches!(old.status, StepStatus::Completed | StepStatus::Skipped) {
            match recorded_completion(state.jobs.as_ref(), request, &old, &user.id).await {
                Ok(Some(receipt)) => {
                    return Json(CompletionOutcome::Replayed { receipt }).into_response();
                }
                Err(_) => {
                    return (
                        StatusCode::SERVICE_UNAVAILABLE,
                        "completion receipt unavailable",
                    )
                        .into_response();
                }
                _ => {}
            }
            return (
                StatusCode::CONFLICT,
                Json(CompletionOutcome::TerminalConflict { step_id: old.id }),
            )
                .into_response();
        }
        if !request.matches(&old, &old_version.scoped_token(&job_id, &step_id))
            || (retirement.is_some() && !crate::changes_alarm_retirement::retirement_step(&old))
        {
            return (
                StatusCode::CONFLICT,
                Json(CompletionOutcome::PreconditionFailed { step_id: old.id }),
            )
                .into_response();
        }
    }

    let mut merged = match serde_json::to_value(&old) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("serialize old step: {e}"),
            )
                .into_response();
        }
    };
    let merged_obj = match merged.as_object_mut() {
        Some(obj) => obj,
        None => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "old step did not serialize to an object",
            )
                .into_response();
        }
    };
    let body_obj = match body.as_object() {
        Some(obj) => obj,
        None => return (StatusCode::BAD_REQUEST, "body must be a JSON object").into_response(),
    };

    // A STEP PUT DOES NOT WRITE METADATA (backlog e39a9d2a; design
    // 93d2bddb, its decided end state — Stage 2's last car).
    //
    // The overlay below replaces `metadata` WHOLESALE, so a body that
    // omits a key deletes it. Three keys were hand-carried past that
    // replace — `authority_role`, `human_only`, `agent_run` — each
    // after someone lost it in production (the run edge: a completer
    // erased it and the run died four hours later on the silence clock,
    // b91a2103), and two more step-level keys were in flight. The list
    // grew by incident; this removes the class instead: the merge door,
    // `PATCH .../steps/{id}/metadata`, is the ONE writer of step
    // metadata, and every writer in the tree sends its keys there and
    // PUTs the status alone.
    //
    // WHY REFUSE AND NOT MERGE, since merging looks obviously nicer:
    // merging silently changes the meaning of EVERY existing call at
    // once — a caller that clears a key by omitting it would stop
    // clearing it, invisibly and retroactively. A refusal is loud and
    // arrives at the one call site that must change, which is the shape
    // the terminal-step refusal below already has.
    //
    // WHY ANY BODY, not only one that omits a key. Stage 1 (car
    // b8a1d469) refused the omission, which stopped the silent wipe
    // but kept a second writer: a read-merge-write sent every key it
    // READ, so a key a concurrent writer landed between that read and
    // this write was refused at best and, for a writer that re-read,
    // overwritten with the value it read. The merge door lands only
    // the keys a caller names, against the row as it stands.
    //
    // A TERMINAL STEP WHOSE METADATA THE BODY WOULD CHANGE is left to
    // the terminal refusal below. The merge door refuses that change
    // too, so routing the caller there would send it from one 409 to
    // another; the terminal hint names the doors that work on a record.
    // An UNCHANGED re-send to a terminal step is refused here like any
    // metadata body — the merge door answers that re-send 204
    // (`patch_is_noop`), so the route works.
    let is_terminal = matches!(old.status, StepStatus::Completed | StepStatus::Skipped);
    if crate::step_metadata_write::put_carries_metadata(&body)
        && !(is_terminal && body_obj.get("metadata") != Some(&old.metadata))
    {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "a step PUT does not write metadata — send the keys through \
                          this step's merge door, then PUT the status alone",
                "step_id": step_id.to_string(),
                "merge_door": format!("/api/jobs/{job_id}/steps/{step_id}/metadata"),
                "hint": crate::step_metadata_write::METADATA_BODY_HINT,
            })),
        )
            .into_response();
    }

    for (k, v) in body_obj {
        merged_obj.insert(k.clone(), v.clone());
    }

    let evidence = match (&condition, nomination) {
        (Some(request), _) => Some(request.evidence.clone()),
        (_, Some(record)) => Some(serde_json::Map::from_iter([(
            NOMINATION_REQUESTED.to_string(),
            record,
        )])),
        _ => returned.map(|returned| returned.metadata()),
    };
    if let Some(mut evidence) = evidence {
        // Evidence is a metadata write too. Judge the same original
        // reservation as the merge door; the final old_version CAS
        // freezes that judgment through the write and its outbox.
        if let Err(refusal) =
            review_reservation_expectation(&state, &user, &old, parent_job.as_ref(), &evidence)
                .await
        {
            return refusal;
        }
        // Evidence cannot introduce a protocol declaration and complete
        // against the earlier declaration in the same act.
        if evidence
            .get(crate::human_only::KEY)
            .is_some_and(|value| old.metadata.get(crate::human_only::KEY) != Some(value))
        {
            return (
                StatusCode::FORBIDDEN,
                Json(crate::human_only::change_refusal_body(
                    &step_id.to_string(),
                    &old.title,
                    &old.metadata,
                )),
            )
                .into_response();
        }
        if let Some(refusal) =
            metadata_patch_refusal(&state, &user, &old, caller.as_ref(), &mut evidence, false).await
        {
            return refusal;
        }
        // The station request goes with the run edge here as it does in the
        // merge door, so a returned step names no pull (backlog ea0b576b).
        let evidence =
            crate::agent_runs::claim_request::merge_patch(&old.metadata, &evidence, None, None);
        let mut metadata = old.metadata.as_object().cloned().unwrap_or_default();
        for (key, value) in evidence {
            if value.is_null() {
                metadata.remove(&key);
            } else {
                metadata.insert(key, value);
            }
        }
        merged_obj.insert("metadata".into(), serde_json::Value::Object(metadata));
    }

    let mut step: Step = match serde_json::from_value(merged) {
        Ok(s) => s,
        Err(e) => {
            return (StatusCode::BAD_REQUEST, format!("invalid step fields: {e}")).into_response();
        }
    };
    // Path params are authoritative — reject body-driven ID swaps.
    step.job_id = job_id;
    step.id = step_id;
    // A BLANK HOLDER IS STORED AS NOBODY (backlog 6ef4a36b, the review
    // of car 781b9209). `{"status":"ready","assignee_id":""}` is a
    // release, and it stored `Some("")` — which the claim CAS reads as
    // a holder, so the freed step could never be claimed. Before every
    // judgement below, so each one reads the value that will be
    // written. Not on a terminal row: its holder is frozen, and a
    // re-send of a legacy blank must stay the no-op the freeze allows.
    if !is_terminal {
        step.assignee_id = crate::active_holder::stored(step.assignee_id);
    }
    if old.status == StepStatus::Active
        && old.metadata.get(crate::flow_resources::TOKEN_KEY).is_some()
        && (step.status != StepStatus::Active || step.assignee_id != old.assignee_id)
    {
        let original = body
            .get(crate::flow_resources::EXIT_CLAIM_KEY)
            .and_then(serde_json::Value::as_str);
        let current = crate::flow_resources::held_claim_id(&old.metadata);
        let original_version = condition
            .as_ref()
            .and_then(|request| request.expected.version.as_deref());
        if !(original.is_some() && original == current)
            && original_version != Some(old_version.scoped_token(&job_id, &step_id).as_str())
        {
            return (StatusCode::CONFLICT, crate::flow_resources::EXIT_REFUSAL).into_response();
        }
    }

    // A STEP BECOMES ACTIVE ONLY THROUGH A CLAIM (backlog 6ef4a36b,
    // finding (2) of the review of car 781b9209; design 611fbffd clause
    // (b)). This PUT used to open a Ready or Pending step to Active
    // naming anyone, so "release, then claim" was a hint nothing
    // enforced: after a release, `{status: active, assignee_id: X}`
    // installed a holder who never claimed, past the claim CAS, the
    // claim-for rule, the station gate and the budget. Every start in
    // the tree now goes through the claim door (the web's Start, the
    // sim's workforce, the ops runner), so this is refused before any
    // other judgement, naming the door, and nothing is written. An
    // Active step's own writes — a re-send of `active`, its completion — do not open it and are not judged here.
    if crate::active_holder::opens_by_put(old.status, step.status) {
        return (
            StatusCode::CONFLICT,
            Json(crate::active_holder::opening_refusal_body(
                &job_id.to_string(),
                &step_id.to_string(),
                status_word(old.status),
            )),
        )
            .into_response();
    }

    // A STEP'S PLACE IN ITS PROTOCOL DOES NOT MOVE (backlog b433bdf3).
    // The overlay above took every field from the body, so a writer
    // could pick which terminal closes the packet (`sort_order` is the
    // index the close pairs a completed step to its spec by), complete
    // out of order (`blocked_by: []` emptied the list the gate reads),
    // or complete without the evidence the protocol asks for (`fields:
    // []`, or a `kind` whose bundle requires less and whose assurance
    // floor is lower). Refused rather than dropped — the caller learns
    // the rule at the call; a body sending each back as read is not a move. Every read of these
    // below is from `old` as well, so the refusal is not the only
    // thing standing between a body and the gate.
    let reshaped = crate::step_metadata_write::reshaped_fields(&old, &step);
    if !reshaped.is_empty() {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "a step's place in its protocol is fixed",
                "step_id": step_id.to_string(),
                "refused_fields": reshaped,
                "hint": crate::step_metadata_write::RESHAPED_FIELDS_HINT,
            })),
        )
            .into_response();
    }

    // Stamps are server-minted (POST .../sign-offs) and requirements
    // are materialization data — a PUT body controls neither. The
    // assurance requirement is one of those requirements: the guard
    // below judges `old`, so a body that lowered it would pass THIS
    // write and step over the bar on the next (afbf4f73).
    step.sign_offs = old.sign_offs.clone();
    step.sign_offs_required = old.sign_offs_required.clone();
    step.assurance_required = old.assurance_required;

    // AND SO ARE THE THREE COMPLETION STAMPS (c17871fe, f3e78bdf,
    // 6872e458). `completed_by`, `completed_at` and `completed_on` are
    // the server's record of who flipped the step and when; the flip
    // below stamps all three, the day and the instant from one clock
    // read. A body that names a different value is REFUSED, naming the
    // field, rather than overwritten: the caller learns the rule at the
    // call, where a silently dropped stamp is a write that half-landed.
    // A re-send of the stored value (a whole-row body) names nothing
    // new. One rule on every partition, the simulated one included.
    //
    // ONE WRITER MAY NAME SOMEONE, ONCE: a proxy completing a step names
    // in `completed_by` the person whose work it reports, and the flip
    // below credits that person.
    //
    // A FINISHED ROW'S STAMPS RIDE THROUGH. A repeated completion must
    // stay the harmless success the freeze below keeps it, and it cannot
    // move a stamp: `completed_by` and `completed_at` are read from the
    // stored row, and the freeze refuses a changed `completed_on`.
    let is_automation = writer_is_proxy_reported(&state, &user);
    if !is_terminal {
        let names_whose_work = is_automation && step.status == StepStatus::Completed;
        let refused: Vec<&str> = moved_completion_stamps(&step, Some(&old))
            .into_iter()
            .filter(|field| !(names_whose_work && *field == "completed_by"))
            .collect();
        if !refused.is_empty() {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": "a completion is stamped by the server",
                    "step_id": step_id.to_string(),
                    "refused_fields": refused,
                    "hint": COMPLETION_STAMP_HINT,
                })),
            )
                .into_response();
        }
    }
    step.completed_by = old.completed_by.clone();
    step.completed_at = old.completed_at;

    // SIX METADATA GUARDS LEFT THIS HANDLER WITH THE LAST METADATA BODY
    // (backlog e39a9d2a, Stage 2's last car; the last two of them
    // 13fd9670). The `authority_role` carry, the `human_only` change
    // refusal (adac8fa4), the protocol-key refusal (b433bdf3), the
    // one-declared-writer refusal (f623e425), the person's-record
    // refusal (50f012ed) and the standing refusals (73ef81fa) each
    // judged what a body's `metadata` would do to an OPEN step. The
    // refusal above admits no body's metadata onto an open step, and the
    // evidence a conditional write carries was judged above by the merge
    // door's own rules (`metadata_patch_refusal`), where every one of
    // them stands.

    // AN ACTIVE STEP KEEPS ITS HOLDER (backlog 650ebd0c, the review of
    // car e341f7cd). A claim is the Ready→Active CAS; nothing else may
    // take the step off the actor who won it. The dispatcher nominates
    // with a bare `PUT {assignee_id}`: when a claim landed between its
    // read and its write the version compare refused it (STEP_CHANGED),
    // JetStream redelivered, and the redelivered PUT read the fresh
    // row — active, held by the claimant — passed the compare it had
    // just read for itself, and wrote the dispatcher's pick over the
    // claimant about a second after the claim. So the boundary is here,
    // for every caller, as the human-only one below is: a PUT naming a
    // DIFFERENT holder of an ACTIVE, held step is refused, naming the
    // holder, in the terminal freeze's shape (`step_status` +
    // `refused_fields`) so the dispatcher reads both refusals as
    // "nothing to hold".
    //
    // What still moves: a re-send of the stored holder is not a change;
    // a READY step's nomination is not a claim, so it can be moved; and
    // a RELEASE (`assignee_id: null`, the abandoned-step reclaim's
    // body) frees the step — freeing it and then claiming it through
    // the CAS is how an active step changes hands, two writes, each on
    // the record. Exact spelling: an alias of the holder is refused
    // too, which is harmless, since the claim door already rewrote the
    // holder to the registered id (d7fef617).
    //
    // AND A CLEAR IS A RELEASE ONLY WITH THE STATUS BESIDE IT (backlog
    // 0f42efa0, the review of car fb3e9424). A bare `{assignee_id:
    // null}` — or `""`, which this guard read as nobody — answered 204
    // and left the step Active with no holder, so the next PUT naming
    // anyone met no holder to keep and installed them: this refusal's
    // defect in two writes. A null/blank holder now passes only when the
    // same body moves the step out of Active. The rule and the refusal
    // body live in `crate::active_holder`, which the dispatcher's test
    // reads as well.
    if crate::active_holder::refuses(
        old.status,
        old.assignee_id.as_deref(),
        step.status,
        step.assignee_id.as_deref(),
    ) {
        return (
            StatusCode::CONFLICT,
            Json(crate::active_holder::refusal_body(
                &step_id.to_string(),
                old.assignee_id.as_deref().unwrap_or_default(),
            )),
        )
            .into_response();
    }

    // A HUMAN-ONLY STEP REFUSES A NON-HUMAN ASSIGNEE (c17871fe). Checked
    // when the assignee actually changes — an idempotent re-send of the
    // same assignee is not an assignment — against the employee
    // registry, because the actor model cannot tell a login from a
    // person and the roster can. The dispatcher no longer nominates
    // such a step at all; this is the boundary for every other caller.
    if crate::human_only::declared(&step.metadata)
        && let Some(assignee) = step.assignee_id.as_deref()
        && old.assignee_id.as_deref() != Some(assignee)
        && let Err(why) = crate::human_only::person_check(state.roster.as_deref(), assignee).await
    {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(crate::human_only::refusal_body(
                &step_id.to_string(),
                &step.title,
                step.metadata.get("authority_role").and_then(|v| v.as_str()),
                assignee,
                &why,
            )),
        )
            .into_response();
    }

    // A STEP ASKED OF A PERSON IS THEIRS TO ANSWER (backlog bf04cfca).
    // `boss step ask-human` lets an agent put a step in a person's queue
    // with an ask, and until this guard the same agent could then flip
    // it — or move it out of the person's queue and flip it, two writes.
    // So while the ask stands (`human_only::asked_person`, read off the
    // STORED row), leaving the open states and moving the holder are a
    // person's acts. The person's hand-back is the second: a person
    // clearing the holder ends the ask, and the step is its station's
    // again. Judged by the roster on the id that signed the write, as the
    // human-only completion is; the passkey stays the protocol's.
    if let Some(asked) = crate::human_only::asked_person(&old) {
        let mut moved: Vec<String> = Vec::new();
        if matches!(step.status, StepStatus::Completed | StepStatus::Skipped) {
            moved.push("status".to_string());
        }
        if step.assignee_id.as_deref().map(str::trim) != Some(asked) {
            moved.push("assignee_id".to_string());
        }
        if !moved.is_empty()
            && let Err(why) =
                crate::human_only::person_check(state.roster.as_deref(), &user.id).await
        {
            let door = if condition.is_some() {
                format!("POST /api/jobs/{job_id}/steps/{step_id}/complete-if")
            } else {
                format!("PUT /api/jobs/{job_id}/steps/{step_id}")
            };
            return (
                StatusCode::FORBIDDEN,
                Json(crate::human_only::asked_refusal_body(
                    &old, asked, &door, &user.id, &why, &moved,
                )),
            )
                .into_response();
        }
    }

    // A TERMINAL ROW IS FROZEN, AND SAYING SO IS THE POINT.
    //
    // Both adapters refuse to write `status`, `completed_on` and
    // `metadata` on a completed or skipped step — deliberately, so a
    // write merged against a stale pre-completion fetch cannot demote a
    // finished step. What they did NOT do was tell anyone: the row was
    // left untouched and the handler still answered 204, so a caller
    // could not distinguish a write that landed from one that vanished.
    //
    // That cost real work. Three cars' stale gate receipts were
    // "repaired", the API said 204 three times, nothing was written,
    // and the cars were reported fixed while staying unboardable
    // (09576fab). It bit again on 2026-08-27: an accepted correction
    // could not be applied to the sentence it corrected, because the
    // sentence lives in a completed step's metadata.
    //
    // SCOPED TO A REAL CHANGE, not to every write. The freeze exists to
    // make racing writers harmless — dispatcher assign retries and
    // JetStream redeliveries re-PUT content that is already stored, and
    // those are no-ops that must keep succeeding. Refusing them would
    // trade a silent bug for a noisy one. So the refusal fires only
    // when the write would actually alter a frozen field.
    //
    // Nothing on a terminal step is legitimately mutable through here:
    // the conductor's `boarded_head` stamp, the one path that visibly
    // works against finished cars, writes JOB metadata via
    // `merge_job_metadata`, never step metadata.
    //
    // `status` IS DELIBERATELY NOT CHECKED HERE. The demotion case
    // already has its own refusal further down, added for this same
    // defect (job 903e6b90), and it says something better than this
    // could: which status the step is, and which one the caller tried
    // to set. Repeating the check here would preempt that message with
    // a vaguer one. This block covers the fields the row freezes that
    // were still being dropped in silence.
    //
    // AND WHAT WAS COMPLETED: title, holder and notes (backlog
    // 42e7c6b9, the review of car 52ad60e6). None of the three was
    // checked here or frozen at the row, so after a ticketed completion
    // a bare `PUT {"title": ...}` answered 204 and the completed
    // presence step's stored title changed: the ops runner fails closed
    // on its stamp, but the record then shows a passkey approval of a
    // title no passkey saw. A correction to a finished step is `boss
    // correct` (the hint below), never a rewrite of what was signed.
    if is_terminal {
        let mut frozen: Vec<&str> = Vec::new();
        if step.completed_on != old.completed_on {
            frozen.push("completed_on");
        }
        if step.metadata != old.metadata {
            frozen.push("metadata");
        }
        if step.title != old.title {
            frozen.push("title");
        }
        if step.assignee_id != old.assignee_id {
            frozen.push("assignee_id");
        }
        if step.notes != old.notes {
            frozen.push("notes");
        }
        // The child link identifies work attached to this step when it
        // finished (backlog a5956b1a).
        if step.embedded_job != old.embedded_job {
            frozen.push("embedded_job");
        }
        if !frozen.is_empty() {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": "step is terminal — these fields are immutable",
                    "step_id": step_id.to_string(),
                    "step_status": status_word(old.status),
                    "refused_fields": frozen,
                    // Names the corrections door (design 4105b020):
                    // this hint was the only guidance a correcting
                    // author got, and pointing at free-form job
                    // metadata is where 25 invented key names came from.
                    "hint": crate::corrections::TERMINAL_STEP_HINT,
                })),
            )
                .into_response();
        }

        // AN UNCHANGED RE-SEND OF A TERMINAL STEP WRITES NOTHING (backlog
        // 29a7ea09). The freeze above lets it through so a racing writer
        // stays harmless — and it was not: it still rewrote the step row,
        // re-ran the re-evaluator and ran the all-steps-terminal catch-all
        // close below. Measured on car 6b23d135, 2026-09-24T22:18:10Z: a
        // direct PUT completed the `disproved` terminal and its close
        // stamped `outcome=disproved` (.556307); the dispatcher's
        // complete-marker-on-step-ready re-sent the completion (.576623, a
        // bare STEP_UPDATED — the step was already completed), and its
        // catch-all, having read the Job before that close committed,
        // wrote the whole row back closed with no outcome (.586476). A
        // write that changes nothing cannot have made a packet closable,
        // so it has nothing to close: answer 204 and touch nothing.
        // (A writer that DOES change a step can still race another
        // close; both step-driven closes go through `close_job_at`, which
        // merges only the keys a close owns into a row still open, and
        // the job PUT's hand close lands only on a row still in the
        // status it read — the rest of 29a7ea09.)
        //
        // BUT A PACKET STILL OPEN IS SETTLED (backlog 17bf6f3e). Writing
        // nothing to the STEP stays the rule; running nothing at all
        // made the re-send useless as a retry. The write it repeats may
        // have landed and its packet never been settled — the step
        // commits in its own transaction and the readiness pass and the
        // close follow it — and on 2026-10-09 four ops-requests were
        // left open that way, each needing exactly the pass a retry
        // would have run. So a re-send of a COMPLETED step on an OPEN
        // packet runs the settle again: readiness from the rows as they
        // stand, and the declared-terminal close if a terminal already
        // completed. Both are idempotent — the pass promotes only what
        // the stored rows entail and the close lands only on a row still
        // open, through the owned-keys door, naming the one outcome every
        // closer derives — so the 6b23d135 race above now ends with the
        // outcome recorded by whichever closer lands first. A closed
        // packet's re-send still writes and records nothing.
        //
        // EITHER FINISHED STATUS, NOT ONLY COMPLETED (backlog 657c9200,
        // landed-review fc7b75f6 of car f705c864). This branch is
        // reached only for a step stored completed or skipped (the
        // freeze above is `is_terminal`), and it settled only the first:
        // a skip whose settle failed was told to send the same request
        // again, and that retry answered 204 having run neither the pass
        // nor the all-steps-terminal catch-all close a skipped last step
        // owes its packet. Every step write that can fail its settle now
        // has a retry that runs it: a finished step's re-send here, and
        // an unfinished step's re-send, which never reaches this branch,
        // by being written and settled like any other write.
        if step == old {
            if let Some(job) = parent_job.as_ref().filter(|j| j.status == JobStatus::Open) {
                let actor = match executor {
                    Some(c) => match c.actor_id.parse() {
                        Ok(actor) => actor,
                        Err(never) => match never {},
                    },
                    None => user.ambient_actor().unwrap_or_else(|| {
                        boss_core::actor::ActorId::Automation("platform".into())
                    }),
                };
                let now = boss_clock_client::now_from(&state.clock).await;
                if let Err(refused) = settle_after_step_write(
                    &state,
                    &job_id,
                    Some(job),
                    Settling::Resent,
                    old.completed_on,
                    &actor,
                    now,
                )
                .await
                {
                    return refused;
                }
            }
            return StatusCode::NO_CONTENT.into_response();
        }
    }

    // A flip to `completed` is dated at the stamp below, beside
    // `completed_at` and from the same read (f3e78bdf).
    let is_flipping_to_done =
        old.status != StepStatus::Completed && step.status == StepStatus::Completed;

    // THE ASSURANCE GUARD, on the path that completes almost every step
    // in the system (backlog 148549c5). It used to live only in the
    // sign-off endpoint, which made the control OPT-IN — a step reaches
    // that door only when it also declares a required sign-off role.
    // Measured live on packet d5efbb3c: the first presence-assured step
    // was completed by a status flip, with `sign_offs: []` and no
    // ceremony, and the host then ran the verb it was gating.
    //
    // SCOPED TO LEAVING THE OPEN STATES, not to every write. A metadata
    // write to a step that stays ready needs no ceremony — the plan is
    // put onto an approve step that way before anyone signs it, and
    // refusing that would make a guarded step unusable rather than
    // guarded. A SKIP counts: `ready_when` predicates read
    // `steps.x.done`, which a skipped step satisfies, so skipping is
    // completing by another name.
    let is_leaving_open = !matches!(old.status, StepStatus::Completed | StepStatus::Skipped)
        && matches!(step.status, StepStatus::Completed | StepStatus::Skipped);
    // A HUMAN-ONLY STEP IS COMPLETED ON A PERSON'S PASSKEY (backlog
    // adac8fa4; David 2026-10-07). The assignment and claim checks above
    // guard who may HOLD the step; an unheld one could still be flipped
    // by any caller the policy lets write steps, and on the in-memory API
    // an agent's bare `{"status":"completed"}` answered 204 and stamped
    // the agent as `completed_by`. Every completion path in the estate —
    // the UI, the merge door followed by this PUT, `boss step complete`,
    // a dispatcher handler — lands here, so this is the one boundary.
    //
    // The roster check that stood here judged the id that SIGNED the
    // write — an id the machine door takes on the caller's word. It is
    // now one part of `judge_completion` below, beside the passkey that
    // proves the id: on the completer where the step names no sign-off
    // role, on each signer where it does. Read from `old.metadata`, the
    // protocol's materialised row, never from the body. The same scope
    // as the assurance guard: a skip satisfies `steps.x.done` exactly as
    // a completion does.
    // HOW THIS COMPLETION WAS ASSURED, for the record (design 1ce67f7e).
    // Nothing recorded it: a presence step completed on a ticket and one
    // completed on its stamps left the same row and the same events, so
    // "was a passkey proof on that request, or did it stand on the
    // stamps" could only be believed. It rides the `jobs.step.completed`
    // marker below, for a step that requires more than a session.
    let mut completion_assured: Option<serde_json::Value> = None;
    // A RELEASE STEP ENDS ONLY ON ITS RELEASE (backlog 74515a2c, review
    // 7837c8b1 A2, 2026-12-15). A held, stopped and reserved one went to
    // `completed` with no release by this PUT (204) and by complete-if
    // (200), so the next phase would have read a release nobody made.
    // Judged on the row as it is about to be written; the version guard
    // on the write refuses a hold that lands in between.
    if is_leaving_open
        && let Some(job) = parent_job
            .as_ref()
            .filter(|job| is_separate_car_release(&old, Some(job)))
    {
        // The refusal speaks of the row as it stands, not as this write
        // would leave it: who holds the step decides what comes next.
        let mut judged = step.clone();
        judged.status = old.status;
        judged.assignee_id = old.assignee_id.clone();
        let judge = |car: &serde_json::Value| {
            crate::car_release::ends_on_its_release(car, &car["steps"][0])
        };
        if let Err(why) =
            explain_release_refusal(judge(&car_of_one_step(job, &judged)), async || {
                judge(&car_around_step(&state, job, &judged).await)
            })
            .await
        {
            return (
                StatusCode::CONFLICT,
                format!("boss release: REFUSED — {why}"),
            )
                .into_response();
        }
    }
    if is_leaving_open {
        let floor = state
            .step_registry
            .get(&old.kind)
            .map(|t| t.assurance_floor)
            .unwrap_or_default();
        let claim = super::presence::claim(state.gateway_verifier.as_deref(), &headers).await;
        // The request's own ticket, then the one judgement of what the
        // completion stands on — that ticket, or the stamps the step
        // already holds (design 1ce67f7e; `judge_completion`).
        let ticket = judge_assurance(floor, &old, &step_id_str, &user.id, claim);
        let assured = match judge_completion(
            ticket,
            &old,
            &job_id,
            &state.clock,
            state.roster.as_deref(),
            &user.id,
        )
        .await
        {
            Ok(assured) => assured,
            Err(refusal) => return refusal,
        };
        // A stamp the packet's filer made carries no completion where the
        // protocol wants a second hand (`filer_never_signs`).
        if let Some(body) = crate::filer_never_signs::stamp_refusal(&old, parent_job.as_ref()) {
            return (StatusCode::FORBIDDEN, Json(body)).into_response();
        }
        completion_assured = assured.record.clone();
        // THE CONTENT JUDGED IS THE CONTENT COMPLETED (backlog c0b56fd9,
        // review of car 5b30ccf9). A ticket binds the step's shape hash,
        // and the judgement above reads `old` — so a PUT that changed
        // the title or metadata in the same write completed bytes no
        // passkey ever saw: measured 204, stored plan replaced, on a
        // presence step without sign-off roles. The PUT that leaves the
        // open states therefore changes nothing the hash covers; the
        // content goes through the merge door first, and the ceremony
        // is then run over it. The status-only completion the surfaces
        // send (car 5b30ccf9) changes nothing, and passes.
        //
        // AND IT IS NOT SKIPPED. A skip satisfies `steps.<slug>.done`
        // as a completion does, but the sign-off contract and the
        // required-at-done fields below are judged on `completed` only.
        // The ticket carries no verb, so no ticket can mean "skip"
        // rather than "approve" — the safe skip is none. Declining is
        // leaving the step open or cancelling the packet.
        //
        // After the judgement, so a caller carrying no presence still
        // gets the 422 that tells it to run the ceremony (the contract
        // an_assurance_holds_on_every_path pins); this refusal speaks
        // only to one that did.
        //
        // AND NOTHING BESIDE IT (backlog 42e7c6b9, the review of car
        // 52ad60e6). The hash covers title and metadata only, so the
        // completing PUT could still carry `notes` and `assignee_id`:
        // 204, and the step finished holding words and a holder no
        // passkey saw. Those two ride the same refusal, named in
        // `refused_fields`. (The date is the server's on every
        // completion — refused near the top, stamped at the flip.)
        //
        // AND ALL OF IT HOLDS FOR A COMPLETION THAT STANDS ON STAMPS
        // (design 1ce67f7e). The stamps bind the same hash a ticket did,
        // so the same write is refused for the same reason: the bytes
        // completed are the bytes every role signed. Keyed on what the
        // step REQUIRES, never on how this request was assured, so the
        // refusal cannot be walked round by choosing the other proof.
        if assured.required >= boss_core::job::Assurance::Presence {
            let judged = boss_core::job::step_shape_hash(&old.title, &old.metadata);
            let completing = boss_core::job::step_shape_hash(&step.title, &step.metadata);
            let mut moved: Vec<&str> = Vec::new();
            if judged != completing {
                if step.title != old.title {
                    moved.push("title");
                }
                if step.metadata != old.metadata || moved.is_empty() {
                    moved.push("metadata");
                }
            }
            if step.notes != old.notes {
                moved.push("notes");
            }
            if step.assignee_id != old.assignee_id {
                moved.push("assignee_id");
            }
            let skipping = step.status == StepStatus::Skipped;
            if !moved.is_empty() || skipping {
                return (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({
                        "error": if skipping {
                            "a presence-assured step is completed, never skipped"
                        } else {
                            "a presence-assured step completes the content its ceremony saw \
                             — this PUT also changes its title, metadata, notes or holder"
                        },
                        "refused_fields": moved,
                        "step_id": step_id.to_string(),
                        "merge_door": format!("/api/jobs/{job_id}/steps/{step_id}/metadata"),
                        "hint": PRESENCE_CONTENT_HINT,
                    })),
                )
                    .into_response();
            }
        }
    }

    // Both direct assignment and atomic nomination arrive here. Judge a
    // new holder on the stored protocol before the row-version write.
    // A holder already named, or a release to nobody, needs no new fact.
    if let Some(assignee) = step.assignee_id.as_deref()
        && old.assignee_id.as_deref() != Some(assignee)
        && let Err(refusal) =
            judge_review_nomination(&state, parent_job.as_ref(), &old, assignee).await
    {
        return refusal;
    }

    // A STAMP DIES WHEN THE SHAPE IT SIGNED LEAVES THE STEP (design
    // 87329a13, backlog c085256d). This write's content is final for the
    // hash from here on — the server keys stamped below it (the decision
    // record, `aborted_from`) come after, and are not edits — so if it
    // moves the shape, every stamp still alive dies now: on this copy,
    // which the write persists and the STEP_UPDATED below carries, and on
    // the record through the invalidation event listing them, recorded in
    // the same transaction. Before the sign-off contract, so a write that
    // both moves the content and completes is judged on the dead stamps.
    // Nothing is written if this PUT is refused, and a refused PUT moves
    // no shape either.
    let void_event_id = uuid::Uuid::new_v4();
    let voided = step.void_stamps_if_moved(
        &old.shape_hash(),
        boss_clock_client::wall_now(),
        void_event_id,
    );

    // Sign-off contract: a step completes only when every required role
    // holds a LIVE stamp — never voided, on the current shape
    // (`Step::live_stamps`, the one rule).
    if is_flipping_to_done && !step.sign_offs_satisfied() {
        let missing = step.roles_without_a_live_stamp();
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "sign-offs incomplete",
                "missing_or_stale_roles": missing,
            })),
        )
            .into_response();
    }

    if matches!(step.status, StepStatus::Completed | StepStatus::Skipped) {
        let Some(job) = parent_job.as_ref() else {
            return (StatusCode::CONFLICT, "completion parent unavailable").into_response();
        };
        if let Err(why) = crate::completion_contract::validate(
            state.kind_registry.as_ref(),
            &state.contracts_in_force(),
            state.jobs.as_ref(),
            job,
            &step,
            &user,
        )
        .await
        {
            return contract_refusal(job, &why);
        }
    }

    // Validate metadata only when the step is done (see add_step for
    // rationale). In-progress updates can still carry thin metadata.
    if step.status == StepStatus::Completed
        && let Err(errors) = state
            .step_registry
            .validate_metadata(&old.kind, &step.metadata)
            .and_then(|()| {
                // Inline authoring: the completion contract is
                // the union of the kind bundle's fields and the step's
                // own authored fields.
                crate::step_registry::StepRegistry::validate_authored_fields(
                    &old.fields,
                    &step.metadata,
                )
            })
    {
        let msg = errors
            .iter()
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
            .join("; ");
        return (
            StatusCode::BAD_REQUEST,
            format!("invalid step metadata: {msg}"),
        )
            .into_response();
    }

    if is_leaving_open
        && let Err(why) = judge_admission_duty(&state, parent_job.as_ref(), &step).await
    {
        return (StatusCode::CONFLICT, why).into_response();
    }

    // Blocker gate (invariant I-4 — preconditions enforced). When the
    // caller is flipping this step to `done`, every step in
    // `blocked_by` must already be in a terminal state. Otherwise the
    // machine is firing a transition whose upstream data dependencies
    // aren't satisfied.
    //
    // AND WHEN A WRITER OPENS A PENDING STEP BY HAND (backlog 36352452).
    // This comment used to say moving a step to `active` was fine with
    // open blockers — a tech starting prep work before a sign-off lands
    // — and the gate fired only at `done`. That stopped being safe when
    // the gate learned to trust a step stored Ready or Active as one the
    // ENGINE opened (below): a hand PUT of a Pending terminal to `ready`
    // or `active`, then a bare completion, walked past the gate, and the
    // review of car 9392b8b5 closed a packet `done` whose work was never
    // done. So the promotion out of Pending is judged by this same gate,
    // which makes a Ready or Active step one that was opened either by
    // the engine or past its blockers — both of which the trust below is
    // entitled to. The engine's own promotion never comes through here.
    //
    // Judged rather than refused outright, for `ready` only: a move to
    // `active` is refused before this, naming the claim door (backlog
    // 6ef4a36b — the web's Start and the step plugins that once opened
    // a Pending step to `active` by PUT no longer do). A step with
    // nothing blocking it may still be made Ready by hand; one with
    // open blockers is refused naming them.
    // (What this gate reads is the edge list, not the predicate; the
    // predicate is read by the gate after this one, 570e72bd, so a
    // Pending step whose blockers are resolved but whose `ready_when`
    // also waits on job metadata is refused there.)
    //
    // The terminal set is `Completed | Skipped`. A Skipped blocker
    // means that branch was provably not-taken (its ready_when is
    // false-forever) — for an OR-predicate dependent (`steps.a.done OR
    // steps.b.done`) where `a` completed and `b` skipped, the dependent
    // is legitimately Ready and must be completable, so a Skipped
    // blocker clears the gate. Only Pending/Ready/Active (work
    // genuinely still outstanding) or a missing blocker hold it. The
    // re-evaluator is the readiness authority and won't promote a
    // dependent whose predicate is unsatisfiable; a Skipped upstream is
    // a resolved branch, not a broken hand-off.
    let is_flipping_to_done =
        old.status != StepStatus::Completed && step.status == StepStatus::Completed;
    // Pending→Active never reaches here (the claim-door refusal above),
    // so opening by hand is Pending→Ready.
    let is_opening_by_hand = old.status == StepStatus::Pending && step.status == StepStatus::Ready;

    // AN ABORT COMPLETES FROM ANY OPEN STATE (fd0f92ae, 2026-09-15).
    //
    // The gate keeps steps in order, and order is the right thing to
    // enforce on every step whose meaning is "the work up to here is
    // done". It is the wrong thing to enforce on exactly one: a
    // terminal whose materialised `outcome_kind` is `aborted`, whose
    // meaning is "stop here, wherever here is". Abandonment is not
    // forward progress, and a blocker is a data dependency of the
    // forward path — an abort has none.
    //
    // Measured when this was written: all 37 aborted terminals in
    // infra/platform/workflows/*.toml carry a `ready_when` that
    // references an upstream step (`steps.scope.done AND
    // job.metadata.abandoned = "true"`), so every one of them is
    // Pending with a live blocker for most of its Job's life, and the
    // gate below answered 409 to the abort the accepted design
    // (c6f9fb3e) allows whenever the Job is open. The control was
    // enabled exactly where the server refused.
    //
    // Read from `old.metadata` — the protocol's materialised row —
    // and never from the merged body, so a caller cannot claim
    // `aborted` on the way in to slip past the gate. "Open" is the
    // same set `close_job_on_terminal` will act on, so an abort that
    // passes here is one the close can honour. Everything else about
    // the completion is unchanged: the required-at-done fields
    // (`reason`) were validated above, the actor cleared policy at
    // the top, the frozen-terminal refusals still apply, and the
    // completion is evented as any other. The terminal's `ready_when`
    // stays as data: it still describes the machine's own path to it.
    //
    // THE PACKET'S ABORT, NEVER A STATION FRAME'S (backlog 71bfc9f7). A
    // frame's aborted terminal stops nothing: it returns the packet to the
    // frame's parent with an outcome, so it waits for its `ready_when` as
    // every step of the frame does. Completed from pending, `red` was
    // written and its return refused, and the frame could never return.
    let aborts = is_flipping_to_done
        && old.metadata.get("outcome_kind").and_then(|v| v.as_str()) == Some("aborted")
        && parent_job.as_ref().is_some_and(|j| {
            !matches!(
                j.status,
                JobStatus::Closed | JobStatus::Cancelled | JobStatus::Draft
            )
        });
    let abort_from_any_state = aborts
        && match step_protocol(&state, parent_job.as_ref(), &old).await {
            Ok(protocol) => protocol.is_none_or(|protocol| protocol.frame.is_none()),
            Err(e) => return protocol_unread(&e),
        };
    if abort_from_any_state {
        tracing::info!(
            job_id = %job_id,
            step_id = %step_id,
            from = status_word(old.status),
            "abort-from-any-state: aborted terminal completing past its blockers",
        );
    } else if (is_flipping_to_done || is_opening_by_hand)
        && !old.blocked_by.is_empty()
        // A STEP THE ENGINE HAS ALREADY OPENED IS NOT BLOCKED.
        //
        // `blocked_by` is a predicate-derived denormalised edge list
        // FOR DAG RENDERING (CLAUDE.md §Steps), and it cannot express a
        // disjunction: it lists every step the predicate REFERENCES,
        // not the ones its truth actually required. So a `ready_when`
        // of the shape `A OR B` lists both, and completing the step
        // while only A holds was refused as "unresolved blockers".
        //
        // Measured 2026-09-22: the ops-request protocol gated `execute`
        // on `steps.filed.done AND (NOT job.metadata.requires_approval
        // OR steps.approve.done)`. With the flag absent the engine made
        // execute READY on the `NOT` arm, and this guard refused the
        // runner's completion over the pending approve step — 16
        // requests jammed on the forge, the oldest 68 minutes,
        // including a converge; `PUT failed … 409` once a minute for
        // over an hour, answered=0.
        //
        // TWO READINGS OF ONE EDGE, AND THE PREDICATE IS THE AUTHORITY.
        // The engine evaluates it; this list only draws it. Where they
        // disagreed the drawing was winning.
        //
        // THE GUARD KEEPS ITS REAL JOB, which is a step completed OUT
        // OF ORDER — one the engine has never opened. That is still
        // refused below, and `a_pending_step_with_an_unresolved_blocker
        // _is_still_refused` holds it.
        && !matches!(old.status, StepStatus::Ready | StepStatus::Active)
    {
        match state.jobs.resolve_blockers(&old.blocked_by).await {
            Ok(statuses) => {
                // Missing blockers (returned-length < asked-length) are
                // treated as unresolved — a step we can't find is
                // definitely not terminal.
                let resolved_by_id: std::collections::HashMap<_, _> =
                    statuses.into_iter().collect();
                let unresolved: Vec<String> = old
                    .blocked_by
                    .iter()
                    .filter_map(|id| match resolved_by_id.get(id) {
                        Some(StepStatus::Completed | StepStatus::Skipped) => None,
                        Some(s) => Some(format!("{id}={s:?}").to_lowercase()),
                        None => Some(format!("{id}=missing")),
                    })
                    .collect();
                if !unresolved.is_empty() {
                    return (
                        StatusCode::CONFLICT,
                        Json(serde_json::json!({
                            "error": "step has unresolved blockers",
                            "step_id": step.id.to_string(),
                            "unresolved_blockers": unresolved,
                        })),
                    )
                        .into_response();
                }
            }
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("blocker check failed: {e}"),
                )
                    .into_response();
            }
        }
    }

    // THE STEP'S OWN PREDICATE DECIDES, NOT ONLY ITS EDGE LIST (backlog
    // 570e72bd, road 4). The gate above reads `blocked_by`, which is
    // drawn FROM `ready_when` and cannot carry a `job.metadata` clause:
    // ship-a-change's `merged` terminal waits on `steps.review.done AND
    // job.metadata.merged = "true"`, and with review done a hand PUT
    // completed it — closing the packet `merged` — with no marker. So a
    // step the engine has not opened is opened or completed by hand
    // only where its own `ready_when`, read against the packet as
    // stored, holds: exactly the predicate the engine opens it by. A
    // step the engine opened (Ready / Active) keeps the trust the gate
    // above gives it, and the abort keeps its exemption.
    //
    // Every in-tree closer of a marker-gated terminal writes the marker
    // FIRST — the conductor's `merged`, `boss car retire` / `boss
    // disprove`, the sweep judge's `action_needed` — and both metadata
    // doors re-evaluate, so the terminal is Ready by the completion.
    let is_skipping_by_hand = !is_terminal && step.status == StepStatus::Skipped;
    let judged_by_its_predicate = (is_flipping_to_done || is_opening_by_hand)
        && old.status == StepStatus::Pending
        && !abort_from_any_state;
    if judged_by_its_predicate || is_skipping_by_hand {
        let reading = match protocol_reading(&state, parent_job.as_ref(), &old).await {
            Ok(reading) => reading,
            Err(e) => return protocol_unread(&e),
        };
        match reading {
            // A HAND SKIP OF A PROTOCOL STEP (road 1). Skipped reads as
            // resolved to the blocker gate, and a skip passes no gate of
            // its own — no blockers, no required-at-done fields — so
            // `PUT work {status: skipped}` and a completion of the
            // terminal behind it closed a packet `merged` with its
            // work, its review and its marker all absent (measured on
            // the in-memory router, 2026-09-25). Skipped is the
            // protocol's word: the engine writes it for a step whose
            // predicate can no longer hold, and the terminal close for
            // what is left. Callers measured before refusing: nothing
            // in the tree — CLI, dispatcher, conductor, web, step
            // plugins, sim — PUTs a step to skipped; the abort is a
            // COMPLETION of the aborted terminal, untouched here. A
            // step no protocol describes (a kind with none) still
            // skips by hand, as before.
            ProtocolReading::Holds { .. } | ProtocolReading::Waits { .. }
                if is_skipping_by_hand =>
            {
                return (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({
                        "error": "a protocol step is skipped by its protocol, not by hand",
                        "step_id": step_id.to_string(),
                        "step_status": status_word(old.status),
                        "hint": crate::job_outcome::HAND_SKIP_HINT,
                    })),
                )
                    .into_response();
            }
            ProtocolReading::Waits { ready_when } => {
                return (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({
                        "error": "step's ready_when does not hold",
                        "step_id": step_id.to_string(),
                        "ready_when": ready_when,
                        "hint": crate::job_outcome::READY_WHEN_HINT,
                    })),
                )
                    .into_response();
            }
            ProtocolReading::Holds { .. } | ProtocolReading::Unpaired => {}
        }
    }

    // HOW an answer-question was decided (c17871fe): at the flip the
    // server compares the answer to the packet's `proposed` text and
    // stamps `accepted_as_proposed`; off the flip the stored value
    // rides through and a body's own claim is dropped. After the
    // shape-hash reads above so the stamp neither stales a sign-off
    // nor counts as an edit; the required-at-done validation already
    // passed on the same metadata.
    if step.kind == crate::decision_record::KIND {
        let proposed = parent_job
            .as_ref()
            .and_then(|j| j.metadata.get("proposed"))
            .and_then(|v| v.as_str());
        crate::decision_record::stamp(
            &mut step.metadata,
            &old.metadata,
            is_flipping_to_done,
            proposed,
        );
    }

    // WHERE THE ABORT FIRED FROM (fd0f92ae). Closure says every Job
    // reaches a terminal; provenance says the record shows how. An
    // abort past open blockers is the one completion that skips
    // work, so the terminal names the steps that were still open when
    // it fired — the same set `close_job_on_terminal` is about to mark
    // Skipped, each with its own STEP_UPDATED. Nothing is skipped
    // silently: the step.done marker carries this list in `metadata`,
    // and the row keeps it. Slugs in sort order, so the same log
    // replays to the same list. After the shape-hash read for the
    // same reason the decision-record stamp is.
    if abort_from_any_state
        && let Ok(siblings) = state.jobs.list_steps(&job_id).await
        && let Some(obj) = step.metadata.as_object_mut()
    {
        let mut open: Vec<&Step> = siblings
            .iter()
            .filter(|s| {
                s.id != step_id
                    && matches!(
                        s.status,
                        StepStatus::Pending | StepStatus::Ready | StepStatus::Active
                    )
            })
            .collect();
        open.sort_by_key(|s| s.sort_order);
        let slugs: Vec<serde_json::Value> = open
            .into_iter()
            .map(|s| {
                serde_json::Value::String(s.spec_slug.clone().unwrap_or_else(|| s.title.clone()))
            })
            .collect();
        obj.insert("aborted_from".into(), serde_json::Value::Array(slugs));
    }

    // NO CALENDAR RESERVATION HERE (backlog e639899a (2)). The hold is
    // made when a step STARTS, and a PUT no longer starts one: the move
    // to Active from Ready or Pending is refused above
    // (`active_holder::opens_by_put`), so the `start_hold` this PUT
    // called could reserve nothing. Only the claim door reserves; the
    // pin `only_the_claim_door_starts_a_step_and_reserves` holds it.

    let now = boss_clock_client::now_from(&state.clock).await;

    // OUTBOX (phase 2): the state event + every marker this
    // transition produces record in the SAME transaction as the
    // step row. Actor stamping per the Level-B invariant: the actor
    // is the session user who PUT the step — typically a human (the
    // assignee or a manager signing off). Sim / dispatcher
    // back-channel paths set x-boss-user to a synthetic slug
    // (`brewery-sim`, `rule:<name>`) AND include a `completed_by`
    // field in the body that names the real Employee whose work the
    // step represents; we honor that override when the calling
    // identity is an automation slug so the audit_log row attributes
    // work to a person, not a process. Agent sessions
    // (`<mode>:<model>`) are excluded from that override on purpose —
    // see the note on the same flag in `create_step`: an agent is the
    // CPU, not a stand-in for one. Computed BEFORE the
    // workflow-publish dispatch below — the registry write records
    // its event under this same actor + now.
    let body_completed_by = body
        .get("completed_by")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let actor = match (executor, is_automation, body_completed_by.as_deref()) {
        (Some(c), _, _) => match c.actor_id.parse() {
            Ok(actor) => actor,
            Err(never) => match never {},
        },
        (None, true, Some(emp_id)) => boss_core::actor::ActorId::Human(emp_id.to_string()),
        _ => user
            .ambient_actor()
            .unwrap_or_else(|| boss_core::actor::ActorId::Automation("platform".into())),
    };

    // A COMPLETION NAMES ITS ACTOR (c17871fe). The step carries the
    // same actor the event is signed with, and the same instant — so
    // the row and the log agree, and a reader of the step does not
    // have to go to the log to learn who flipped it. Stamped at the
    // flip only; the carry-forward above keeps a finished step's
    // stamps through every later write, and the adapters freeze them
    // with the row.
    //
    // THE DAY IS THE INSTANT'S DAY (f3e78bdf). `completed_on` was read
    // from its own clock call ~400 lines above this one, so a flip that
    // straddled midnight recorded a day and an instant that disagreed,
    // and the packet's `closed_on` inherited the wrong one. One read,
    // `now`, dates both.
    if is_flipping_to_done {
        step.completed_by = Some(actor.clone());
        step.completed_at = Some(now);
        step.completed_on = Some(now.date_naive());
    }

    // In-process dispatch for the `workflow-publish` StepType. When a
    // step of this kind flips to Done, read `workflow_spec` from
    // metadata and call `WorkflowRegistry::publish_authored` so the
    // meta-Job's authoring closes by writing a real registry row.
    // `publish_authored` runs the viability gate itself — an unviable
    // spec comes back as 422 and the step does not flip.
    //
    // Registry-write-first: if publish_authored fails, `update_step_at`
    // is never called and no STEP_UPDATED accumulates in audit_log for
    // a step whose side effect couldn't fire — keeping audit_log
    // integrity on partial failure.
    if is_flipping_to_done && step.kind == "workflow-publish" {
        let insert_if_absent = match step.metadata.get("insert_if_absent") {
            None => false,
            Some(serde_json::Value::Bool(mode)) => *mode,
            Some(_) => {
                return (
                    StatusCode::BAD_REQUEST,
                    "workflow-publish insert_if_absent must be a boolean",
                )
                    .into_response();
            }
        };
        if insert_if_absent {
            if let Err(response) =
                super::kinds::policy_check(&state, &user, controls::PUBLISH_WORKFLOW).await
            {
                return response;
            }
            // Conditional publication is a protocol-bound authoring act,
            // never an ad-hoc Active step whose approval cannot be read.
            match protocol_reading(&state, parent_job.as_ref(), &old).await {
                Ok(ProtocolReading::Holds { .. }) => {}
                Ok(_) => return (
                    StatusCode::CONFLICT,
                    "conditional workflow publication requires a holding pinned authoring protocol",
                )
                    .into_response(),
                Err(error) => {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("reading conditional authoring protocol failed: {error}"),
                    )
                        .into_response();
                }
            }
        }
        let Some(reg) = &state.kind_registry else {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                "Workflow registry unavailable for workflow-publish dispatch",
            )
                .into_response();
        };
        let guard = super::kinds::passkey_guard(&state, &user, None);
        if let Err((status, msg)) = dispatch_workflow_publish(
            reg.as_ref(),
            &step,
            job_id,
            &actor,
            now,
            insert_if_absent,
            &guard,
        )
        .await
        {
            return (status, msg).into_response();
        }
    }

    let mut stamp = state.publisher.stamp_with_actor(actor.clone()).await;
    // Step events inherit the packet's admission-fixed flag — a real
    // operator completing a step on a simulated Job records a
    // simulated event, and a sim-chain write to a real Job stays
    // real.
    if let Some(j) = &parent_job {
        stamp = stamp.with_partition(j.partition);
    }
    if condition.is_some() {
        // One canonical instant at the precision both adapters retain.
        // A JSON nanosecond receipt beside a Pg microsecond event is not
        // equal provenance and must not be repaired by a fuzzy compare.
        let Some(timestamp) =
            chrono::DateTime::from_timestamp_micros(stamp.timestamp.timestamp_micros())
        else {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "completion event instant is not representable",
            )
                .into_response();
        };
        stamp.timestamp = timestamp;
    }
    let stamp = stamp;
    let mut state_event = stamp.event(events::STEP_UPDATED, events::step_state_payload(&step));
    let completion_receipt = if let Some(request) = &condition {
        state_event.id = request.event_id(&job_id, &step_id, &user.id);
        let receipt = crate::conditional_completion::CompletionReceipt {
            operation_id: request.operation_id,
            job_id,
            step_id,
            event_id: state_event.id,
            actor: actor.clone(),
            recorded_at: stamp.timestamp,
        };
        let record = crate::conditional_completion::RecordedCompletion {
            request: request.clone(),
            caller: user.id.clone(),
            receipt: receipt.clone(),
        };
        let value = match serde_json::to_value(&record) {
            Ok(value) => value,
            Err(_) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "completion receipt serialization failed",
                )
                    .into_response();
            }
        };
        let Some(payload) = state_event.payload.as_object_mut() else {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "completion event must be an object",
            )
                .into_response();
        };
        payload.insert(crate::conditional_completion::RECEIPT_KEY.into(), value);
        Some(receipt)
    } else {
        None
    };
    let mut step_events = vec![state_event];

    // The `workflow-publish` dispatch's WORKFLOW_PUBLISHED event —
    // the full published spec `rebuild_workflows` reads to
    // reconstruct the registry — used to be pushed into
    // `step_events` here. It moved into the registry adapter
    // (`publish_authored` records it atomically with the workflows
    // ROW), so the step path no longer duplicates it. The rebuild
    // reads the same kind either way.

    // Marker events for downstream consumers — informational
    // duplicates of state already in STEP_UPDATED. Rebuild ignores.
    // Built by the one builder every completer shares (backlog
    // 7a49a749); the parent job was read before the write, and the
    // step update doesn't touch the job row.
    if old.status != StepStatus::Completed && step.status == StepStatus::Completed {
        step_events.extend(events::step_completion_markers(
            &stamp,
            parent_job.as_ref(),
            &step,
            completion_assured.as_ref(),
        ));
    }

    // Assignment is a routable fact. The ready-path notification fires
    // only at the READY transition, so a step assigned AFTER it was
    // already ready told nobody (backlog 534a8dc8). Emitted only when
    // the assignee actually changed — a metadata PATCH re-sending the
    // same assignee is not an assignment. Payload mirrors
    // `step.ready.<kind>` so `messages.notify` consumes both without
    // forking; the handler's deterministic message id dedupes when the
    // ready path already told the same person.
    if step.assignee_id.is_some() && old.assignee_id != step.assignee_id && !step.kind.is_empty() {
        let (subject_kind, subject_id) = if let Some(job) = &parent_job {
            (
                boss_core::primitives::Subject::kind(&job.subject).to_string(),
                boss_core::primitives::Subject::id(&job.subject).to_string(),
            )
        } else {
            (String::new(), String::new())
        };
        step_events.push(stamp.event(
            &format!("step.assigned.{}", step.kind),
            serde_json::json!({
                "job_id": job_id.to_string(),
                "step_id": step_id.to_string(),
                "kind": step.kind,
                "subject_kind": subject_kind,
                "subject_id": subject_id,
                "assignee_id": step.assignee_id,
                "metadata": step.metadata,
            }),
        ));
    }

    // The stamps this write killed, recorded with it — after its
    // STEP_UPDATED, which already carries them dead, so a replay lands
    // the row and then applies the void to it (a no-op by then).
    if let Some(event) = events::stamps_invalidated(&stamp, void_event_id, &step, &voided) {
        step_events.push(event);
    }

    // Refuse, out loud, what the row would silently drop.
    //
    // `update_step_at`'s UPDATE freezes status, completed_on and
    // metadata on a terminal step — deliberately, so a write computed
    // against a pre-completion fetch (dispatcher assign retries,
    // JetStream redeliveries, any racing read-modify-write) cannot
    // demote it. That invariant is right and stays.
    //
    // What was wrong is that the caller was never told. The handler
    // returned 204 and the columns simply did not move, so an actor
    // that believed it had recorded something had not. Job 903e6b90
    // found it by probe; the same silence ate a correction to a car's
    // build step earlier the same day, and nobody noticed until the
    // record was read back.
    //
    // Idempotent re-sends still pass: this compares VALUES, so a
    // redelivery that re-completes an already-completed step with the
    // same status is unchanged and proceeds. Only a real conflict —
    // a different status against a terminal row — is refused.
    if matches!(old.status, StepStatus::Completed | StepStatus::Skipped)
        && step.status != old.status
    {
        return (
            StatusCode::CONFLICT,
            format!(
                "step is {} and does not move backwards: refusing to set it to {}. \
                 Terminal steps are immutable; add a new step or record the change elsewhere.",
                status_word(old.status),
                status_word(step.status)
            ),
        )
            .into_response();
    }

    // A HAND-OFF COMPLETES ONLY ON ITS STATION'S RETURN (074cb7c8). An
    // `at-station` step completed here would resume the parent with no
    // outcome and leave the station's frame open behind it; the frame's
    // return is its one completer (`return_station_frame_at`).
    if old.kind == crate::station_frames::AT_STATION
        && step.status == StepStatus::Completed
        && old.status != StepStatus::Completed
    {
        return (
            StatusCode::CONFLICT,
            "an at-station step completes only when its station's frame returns; hand it off \
             with POST /api/jobs/{id}/steps/{step}/admit and complete the station's own steps",
        )
            .into_response();
    }

    // THE WRITER'S JUDGEMENT, AT THE WRITE (review e296014b R2 on car
    // c18bf126, backlog 0c55e31d). A PUT decided on an earlier read sends
    // the step-metadata keys it judged, as the merge door's writers do,
    // and lands only on a row that still reads so. Judged on `old`, which
    // the version compare below freezes through the write, so a merge
    // that lands after this line is refused there: the judgement holds AT
    // the write, never at a read before it. The first writer is `boss
    // dispatch --started`'s hand-back, which puts a claim back READY only
    // while the claim's step records no worker binding.
    if let Some(judged) = &judged
        && !crate::step_metadata_write::metadata_still_reads(&old.metadata, judged)
    {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": crate::step_metadata_write::STEP_CHANGED_ERROR,
                "code": crate::step_metadata_write::STEP_CHANGED_CODE,
                "step_id": step_id.to_string(),
                "hint": "nothing was written; the step no longer reads as this write judged \
                         it — read it again and decide afresh",
            })),
        )
            .into_response();
    }

    // WRITTEN ONLY OVER THE ROW IT WAS COMPUTED FROM (backlog e381689d).
    // Everything above judged, and every event above describes, `old`
    // overlaid with the body — so if another writer moved the row's
    // metadata since `old` was read, writing this copy would erase that
    // write while both answered success. A status-only PUT is exactly
    // that shape: the dispatcher's assignment PUT erased a merged
    // `prompt_bytes` 2 ms after the merge door stored it (run 6b6fe011,
    // 2026-09-25). Refused by name instead; a re-send reads the row
    // afresh and lands. Reproduced live on run 9aa88562 at 11:26:01Z the
    // same day, same 2 ms gap: it is the ordinary timing of a dispatch,
    // whose merge lands while the dispatcher is assigning the new run's
    // ready step, not a one-off.
    //
    // Judged on the row's VERSION, not its metadata (backlog 6ec22d71):
    // a claim moves status and holder and no metadata, and this write
    // computed before it wrote `ready` and its own holder back over it.
    //
    // And, when the writer judged ANOTHER step open, only while that step
    // still is — under the same lock (backlog 130ecb26): the briefed
    // clock's abort of a run whose `briefed` completed since its read.
    let written = match (&retirement, &while_open, &packet_reads) {
        (Some(guard), _, _) => {
            state
                .jobs
                .retire_changes_alarm_step_at(
                    &step,
                    old_version,
                    guard,
                    stamp.timestamp,
                    &step_events,
                )
                .await
        }
        (None, Some(open), _) => {
            state
                .jobs
                .update_step_while_open_at(&step, old_version, open, stamp.timestamp, &step_events)
                .await
        }
        (None, None, Some(expect)) => {
            state
                .jobs
                .update_step_while_packet_reads_at(
                    &step,
                    old_version,
                    expect,
                    stamp.timestamp,
                    &step_events,
                )
                .await
        }
        (None, None, None) => {
            state
                .jobs
                .update_step_if_unchanged_at(&step, old_version, stamp.timestamp, &step_events)
                .await
        }
    };
    // Landed over the very row `old` was read as, so `step` is what is
    // stored. A skip of an Active step releases its hold only now, once
    // the skip has landed (558396ff); a refused write reserved nothing
    // here, so it has nothing to hand back.
    if written.is_ok() {
        crate::calendar_hook::after_step_written(state.calendar.as_ref(), &old, &step, &user.id)
            .await;
    }
    match written {
        Ok(()) => {}
        Err(crate::port::JobsError::StepChanged { .. }) => {
            if let Some(request) = &condition {
                // Another identical request may have committed while this
                // request waited at CAS. Observe its immutable receipt;
                // never retry the mutation against the newly held row.
                match state.jobs.get_step(&step_id).await {
                    Ok(Some(current))
                        if current.job_id == job_id
                            && step_writable(&user, &scope, parent_job.as_ref(), &current) =>
                    {
                        match recorded_completion(state.jobs.as_ref(), request, &current, &user.id)
                            .await
                        {
                            Ok(Some(receipt)) => {
                                return Json(CompletionOutcome::Replayed { receipt })
                                    .into_response();
                            }
                            Err(_) => {
                                return (
                                    StatusCode::SERVICE_UNAVAILABLE,
                                    "completion receipt unavailable",
                                )
                                    .into_response();
                            }
                            Ok(None) => {}
                        }
                    }
                    Err(_) => {
                        return (
                            StatusCode::SERVICE_UNAVAILABLE,
                            "completion state unavailable",
                        )
                            .into_response();
                    }
                    _ => {}
                }
                return (
                    StatusCode::CONFLICT,
                    Json(CompletionOutcome::PreconditionFailed { step_id }),
                )
                    .into_response();
            }
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": crate::step_metadata_write::STEP_CHANGED_ERROR,
                    "code": crate::step_metadata_write::STEP_CHANGED_CODE,
                    "step_id": step_id.to_string(),
                    "hint": "nothing was written; send the same request again — the \
                             handler reads the row afresh",
                })),
            )
                .into_response();
        }
        // The step the writer judged open was not, under the write's lock
        // (backlog 130ecb26): nothing was written, and a re-send would be
        // refused the same way — the packet moved on.
        Err(e @ crate::port::JobsError::RecoveryHold(_)) => {
            return (StatusCode::CONFLICT, e.to_string()).into_response();
        }
        Err(crate::port::JobsError::WatchedStepClosed { watched, status }) => {
            return (
                StatusCode::CONFLICT,
                Json(crate::while_open::refusal_body(
                    &step_id.to_string(),
                    &watched.to_string(),
                    &status,
                )),
            )
                .into_response();
        }
        // The packet no longer read as the writer judged it.
        Err(crate::port::JobsError::JobChanged { .. }) if packet_reads.is_some() => {
            return (
                StatusCode::CONFLICT,
                Json(crate::while_packet_reads::refusal_body(
                    &step_id.to_string(),
                )),
            )
                .into_response();
        }
        // A terminal row this handler read afresh, and a write that
        // would move a column it freezes past the checks above (the
        // authored `fields`, most plausibly): the row would keep its
        // value while the event recorded the write's, so the adapter
        // refuses and this says so rather than asking for a re-send
        // that would be refused the same way.
        Err(crate::port::JobsError::TerminalStep { status, .. }) => {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": format!(
                        "step is {status}: what a finished step recorded does not move"
                    ),
                    "step_id": step_id.to_string(),
                    "step_status": status,
                    "hint": crate::corrections::TERMINAL_STEP_HINT,
                })),
            )
                .into_response();
        }
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }

    let settling = Settling::Wrote {
        step: step_id,
        sort_order: old.sort_order,
        completed: old.status != StepStatus::Completed && step.status == StepStatus::Completed,
    };
    if let Err(refused) = settle_after_step_write(
        &state,
        &job_id,
        parent_job.as_ref(),
        settling,
        step.completed_on,
        &actor,
        now,
    )
    .await
    {
        return refused;
    }

    if let Some(receipt) = completion_receipt {
        Json(CompletionOutcome::Completed { receipt }).into_response()
    } else {
        StatusCode::NO_CONTENT.into_response()
    }
}

/// Which step write a packet is being settled after.
#[derive(Debug, Clone, Copy)]
enum Settling {
    /// A write that moved the step. `completed` when it is the flip to
    /// completed: a declared terminal's flip closes the packet with its
    /// outcome. The STORED `sort_order`, never the body's (b433bdf3): its
    /// place in the version the packet was read at, since a move may have
    /// shifted the row after the write (backlog 9eb842d1).
    Wrote {
        step: boss_core::job::StepId,
        sort_order: i32,
        completed: bool,
    },
    /// An unchanged re-send of a FINISHED step — completed or skipped
    /// (backlog 657c9200) — on a packet still open:
    /// nothing about the step moves, but the packet may never have been
    /// settled after the write it repeats (backlog 17bf6f3e) — so the
    /// readiness pass runs again, and any declared terminal already
    /// completed closes the packet with its outcome.
    Resent,
}

/// What a step write owes its packet once the row has landed: the
/// readiness pass, the declared-terminal close, and the all-steps-terminal
/// catch-all. `Err` is the answer to send instead of success — the step
/// row is already written, so every such answer says so.
///
/// ONE DEFINITION, TWO CALLERS (backlog 17bf6f3e). This ran only at the
/// foot of a write that moved the step, once, after the step's own
/// transaction had committed. When it did not finish, nothing ever ran
/// it again: four ops-requests stayed open on 2026-10-09, two with
/// `execute` completed and no readiness pass after it (e8dd5479,
/// b8873c2f), two with `answered` completed, the terminal close's skips
/// written and no close after them (4a5ac945, 85cd57f1) — and the probe
/// recheck read each as a request still being asked, so its car was
/// never probed again. The retry that would have finished the job — the
/// runner re-sends a write it got no answer to, the dispatcher retries a
/// 5xx — was a no-op by design since 29a7ea09: an unchanged re-send
/// answered 204 and ran none of this. It now runs it ([`Settling::Resent`])
/// while writing nothing to the step itself.
#[allow(clippy::too_many_arguments)]
async fn settle_after_step_write<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    job_id: &boss_core::job::JobId,
    parent_job: Option<&Job>,
    settling: Settling,
    closing_date: Option<chrono::NaiveDate>,
    actor: &boss_core::actor::ActorId,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(), Response> {
    // Re-evaluate readiness: the just-updated step's status change may
    // make a downstream step's `ready_when` predicate flip (Pending →
    // Ready) or rule a branch out (Pending → Skipped). The re-evaluator
    // is the single readiness engine, driven off the active
    // WorkflowSpec's predicates rather than denormalized edges.
    if let Some(reg) = &state.kind_registry
        && let Some(job) = parent_job
    {
        if let Err(e) = reevaluate_reported(state, job, actor).await {
            return Err(readiness_not_run(job_id, &e));
        }

        // If the step we just completed is a declared terminal,
        // close the Job with that outcome and skip every
        // still-non-terminal step. Pair the live Step back to its
        // StepSpec by index (== sort_order, the materializer's
        // contract). Resolve the pinned version — same rule as the
        // re-evaluator. On a re-send, the terminal is whichever
        // declared terminal the packet has already completed — the one
        // rule every closer derives it by (`completed_terminal_outcome`).
        //
        // A registry that could not answer is refused, never read as "no
        // terminal" (backlog 0887d2a9): this was `if let Ok(..)`, and a
        // failed read answered 204 with the declared terminal completed
        // and the packet open. Only NotFound — a kind with no protocol —
        // means there is no terminal to close on, as the readiness pass
        // above reads it.
        let pinned = match reg.get_version(&job.kind, job.workflow_version).await {
            Ok(spec) => Some(spec),
            Err(crate::registry::WorkflowError::NotFound(_)) => None,
            Err(e) => return Err(settle_not_read(job_id, &pinned_protocol(job), &e)),
        };
        // A frame that returned completed its hand-off step, so the
        // protocol's next steps may now be ready: readiness runs again.
        if return_station_frames(state, job_id, pinned.as_ref(), settling, actor).await?
            && let Err(e) = reevaluate_reported(state, job, actor).await
        {
            return Err(readiness_not_run(job_id, &e));
        }
        // The open frames' own readiness (backlog e922df39), AFTER any
        // return: a returned frame's steps are skipped, not promoted, and
        // a return that completed a hand-off inside an outer frame may
        // ready that frame's next step.
        if let Err(e) = reevaluate_station_frames(state, job, pinned.as_ref(), actor).await {
            return Err(readiness_not_run(job_id, &e));
        }
        if let Some(spec) = pinned {
            let resent_steps = match settling {
                Settling::Resent => Some(state.jobs.list_steps(job_id).await.map_err(|e| {
                    readiness_not_run(job_id, &format!("reading the steps failed: {e}"))
                })?),
                Settling::Wrote { .. } => None,
            };
            let outcome = match (settling, &resent_steps) {
                (
                    Settling::Wrote {
                        sort_order,
                        completed: true,
                        ..
                    },
                    _,
                ) => spec.terminal_outcome_at(sort_order),
                (Settling::Resent, Some(steps)) => spec.completed_terminal_outcome(
                    steps
                        .iter()
                        .map(|s| (s.sort_order, s.status == StepStatus::Completed)),
                ),
                _ => None,
            };
            if let Some(outcome) = outcome
                && let Err(e) = close_job_on_terminal(state, job_id, outcome, actor, now).await
            {
                return Err(close_not_written(job_id, &e));
            }
        }
    }

    // Auto-transition job status based on step states. Acts as the
    // catch-all close path: a Job whose every step reached a terminal
    // state (Completed / Skipped) closes here even when no *declared*
    // terminal step fired (the declared-terminal close above already
    // handled that case and left the Job Closed, so this no-ops then).
    //
    // A steps read the store could not answer is refused, never read as
    // "nothing to close" (backlog de9b48de): this was `if let Ok(..)`,
    // and a failed read answered 204 over a packet left open with every
    // step terminal. The 500 asks for the same request again, and that
    // re-send settles the packet ([`Settling::Resent`]).
    //
    // The packet read below is refused the same way (backlog 140e7984):
    // it was `if let Ok(Some(..))`, so a failed read was the same 204
    // over the same unclosed packet.
    let steps = state
        .jobs
        .list_steps(job_id)
        .await
        .map_err(|e| settle_not_read(job_id, "the steps", &e))?;
    let new_status = compute_job_status(&steps);
    let read = state
        .jobs
        .get_job(job_id)
        .await
        .map_err(|e| settle_not_read(job_id, "the row", &e))?;
    if let Some(mut job) = read
        && job.status != new_status
        && job.status != JobStatus::Cancelled
        && job.status != JobStatus::Draft
        // A Closed Job is terminal — never reopen / re-transition it
        // (the declared-terminal close above may have already closed
        // it, force-skipping a still-pending sign-off step).
        && job.status != JobStatus::Closed
    {
        let old_status = job.status;
        job.status = new_status;
        if new_status == JobStatus::Closed {
            // Keep a fresh close on the step write's clock read
            // (6872e458). A second read could cross midnight after
            // the step already recorded its completion day.
            job.closed_on = closing_date;
            stamp_close_instant(&mut job, &now);
            // A catch-all close that FOLLOWS a completed declared
            // terminal names that terminal's outcome. Two completers
            // of one marker (a verb's PUT and the dispatcher's
            // `complete-marker-on-step-ready`) race here: the second
            // reads the terminal completed and the rest skipped while
            // the first's close is not yet written, closes the Job
            // itself, and its whole-row write landed last — so car
            // 6b23d135 closed through `disproved` with no outcome
            // (228c9a7d). Deriving it here makes both writers say
            // the same thing, whichever lands last.
            //
            // A registry that could not answer is refused before the
            // close (backlog 0887d2a9): under `if let Ok(..)` a failed
            // read closed the packet with no outcome although its
            // terminal had completed. NotFound has no terminal to name.
            let pinned = match &state.kind_registry {
                None => None,
                Some(reg) => match reg.get_version(&job.kind, job.workflow_version).await {
                    Ok(spec) => Some(spec),
                    Err(crate::registry::WorkflowError::NotFound(_)) => None,
                    Err(e) => return Err(settle_not_read(job_id, &pinned_protocol(&job), &e)),
                },
            };
            if let Some(outcome) = pinned.as_ref().and_then(|spec| {
                spec.completed_terminal_outcome(
                    steps
                        .iter()
                        .map(|s| (s.sort_order, s.status == StepStatus::Completed)),
                )
            }) && let serde_json::Value::Object(map) = &mut job.metadata
            {
                map.insert("outcome".to_string(), outcome.into());
            }
        }
        // OUTBOX (phase 2): the state event (full row state for
        // the rebuild) + status markers record in the SAME
        // transaction as the auto-transition. The actor is
        // inherited from the step transition that triggered it:
        // the operator (or sim slug) who flipped the terminal
        // step is the responsible CPU for the resulting Job
        // state change too.
        let close_stamp = state
            .publisher
            .stamp_with_actor(actor.clone())
            .await
            .with_partition(job.partition);
        // `compute_job_status` answers only Open or Closed, and an
        // Open Job is the only one that reaches here, so this
        // transition is always a close — and it goes through the
        // close door, never a whole-row write (backlog 29a7ea09:
        // on car 6b23d135 this site wrote back a copy read before
        // the terminal close committed, and erased its outcome).
        // The adapter builds the state event from the post-close
        // row; these markers are built from that row too.
        let markers = |job: &Job| {
            vec![
                close_stamp.event(
                    events::JOB_STATUS_CHANGED,
                    serde_json::json!({
                        "id": job.id.to_string(),
                        "old_status": old_status,
                        "new_status": new_status,
                    }),
                ),
                close_stamp.event(
                    events::JOB_CLOSED,
                    serde_json::json!({
                        "id": job.id.to_string(),
                        "closed_on": job.closed_on,
                        // ALWAYS present, on all three emit sites,
                        // defaulting null — the dispatcher's expr
                        // binder makes an ABSENT identifier a
                        // PredicateFailed → Retry → dead-letter storm
                        // rather than a quiet false, so a rule gating
                        // on `kind` / `outcome` needs the keys on every
                        // close, not just the ones that have an answer.
                        // (The `notify_on_done` field on step.done,
                        // migration 106, is the same contract.) A
                        // catch-all close carries no declared outcome,
                        // so `outcome` is null here unless a terminal
                        // already stamped one.
                        "kind": job.kind,
                        "outcome": job.metadata.get("outcome"),
                        // What closed, in words. A rule that SPAWNS off
                        // a close has to title the new packet, and the
                        // only titles available to it are a literal or
                        // an identifier from this payload — the arg
                        // language has no concatenation. Without this
                        // key, `title = "title"` binds nothing and the
                        // whole event dead-letters (see below); with a
                        // literal instead, every spawned packet is
                        // named identically and the board cannot tell
                        // them apart.
                        "title": job.title,
                        // WHAT the closed packet was about. A recurring
                        // sweep names its target here
                        // (`stale-build-caches`), and that is the only
                        // stable identity a spawning rule can dedupe
                        // on: the sweep's `id` differs every firing and
                        // its `title` is templated per target, so two
                        // days of the same finding are indistinguishable
                        // without this. Present on all three sites for
                        // the same reason `kind` and `title` are.
                        "subject_id": boss_core::primitives::Subject::id(&job.subject),
                        // D7: same delegate-subjob back-link as the
                        // terminal-close path, so a child Job that
                        // closes via the all-steps-terminal catch-all
                        // (no declared `outcome` step) still triggers
                        // the parent resolve. Null when absent.
                        "parent_step_id": job.metadata.get("parent_step_id"),
                    }),
                ),
            ]
        };
        // A close that loses the compare-and-set (another closer
        // got there first) writes nothing and is not a failure; a
        // close the store REFUSED is, and it is answered, never
        // dropped: this site discarded it with `let _ =` and said
        // 204 over a packet left open with every step terminal.
        let closed_on = job.closed_on.unwrap_or_else(|| now.date_naive());
        if let Err(e) = state
            .jobs
            .close_job_at(
                job_id,
                closed_on,
                &close_owned_fields(&job),
                &close_stamp,
                &markers,
            )
            .await
        {
            return Err(close_not_written(job_id, &e));
        }
    }
    Ok(())
}

/// The close a packet with every step finished is owed, for a caller that
/// wrote no step of its own: the readiness sweep (backlog 7d75ba8f). A
/// skip it recovers can be the packet's last open step, and the writer
/// that died before the pass ran neither that nor the close — nor can a
/// later sweep find it by its pending steps, because there are none. The
/// same settle a re-send runs ([`Settling::Resent`]).
pub(super) async fn settle_finished<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    job: &Job,
    actor: &boss_core::actor::ActorId,
) -> Result<(), String> {
    let now = boss_clock_client::now_from(&state.clock).await;
    let refused = match settle_after_step_write(
        state,
        &job.id,
        Some(job),
        Settling::Resent,
        Some(now.date_naive()),
        actor,
        now,
    )
    .await
    {
        Ok(()) => return Ok(()),
        Err(refused) => refused,
    };
    let status = refused.status();
    let body = axum::body::to_bytes(refused.into_body(), 64 * 1024)
        .await
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    Err(format!("closing the finished packet: {status}: {body}"))
}

/// The answer to a step write whose packet's readiness pass did not
/// complete: a 500 naming the packet, saying the step itself was
/// written, and naming the repair — the same request again, which is a
/// re-send that runs the pass ([`Settling::Resent`]; backlog 17bf6f3e).
/// It used to be a 204 over a packet whose next step never opened.
fn readiness_not_run(job_id: &boss_core::job::JobId, why: &str) -> Response {
    tracing::error!(job_id = %job_id, error = %why, "step written, but its packet's readiness pass did not complete");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        format!(
            "the step was written, but the readiness pass over job {job_id} did not complete \
             ({why}); send the same request again — a re-send re-runs it"
        ),
    )
        .into_response()
}

/// The answer to a step write whose settle could not read what the
/// all-steps-terminal close judges — the packet's steps (backlog
/// de9b48de) or its row (backlog 140e7984): a 500 naming the packet and
/// the read, saying the step itself was written, and naming the repair
/// — the same request again, a re-send that settles the packet once the
/// read answers. Each used to be a 204. The pinned protocol's read, by
/// the declared-terminal close and by the catch-all's outcome, is
/// refused here too (backlog 0887d2a9).
fn settle_not_read(
    job_id: &boss_core::job::JobId,
    what: &str,
    e: &dyn std::fmt::Display,
) -> Response {
    tracing::error!(job_id = %job_id, read = what, error = %e, "step written, but its packet could not be read to settle it");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        format!(
            "the step was written, but reading {what} of job {job_id} to settle it failed \
             ({e}); send the same request again — a re-send settles it"
        ),
    )
        .into_response()
}

/// The read [`settle_not_read`] names when the packet's pinned protocol
/// could not be read: which protocol, at which version.
fn pinned_protocol(job: &Job) -> String {
    format!("its pinned protocol {} v{}", job.kind, job.workflow_version)
}

/// The answer to a completion its contract did not admit. A contract that
/// was read and refused is the 409 it always was. One whose pinned protocol
/// (or, at a close, steps) could not be read judged nothing: a 500 naming
/// the packet and the read, saying nothing was written, and naming the
/// repair — the same request again (review 5e15da5b F1; review 8c30cbc7 N2).
/// Both completion doors and the whole-job close answer through here.
pub(super) fn contract_refusal(job: &Job, why: &anyhow::Error) -> Response {
    let Some(unread) = crate::completion_contract::unread(why) else {
        return (StatusCode::CONFLICT, format!("completion contract: {why}")).into_response();
    };
    let what = match unread {
        crate::completion_contract::Unread::Protocol(_) => pinned_protocol(job),
        crate::completion_contract::Unread::Frame(_) => "the step's station frame".to_owned(),
        crate::completion_contract::Unread::Steps(_) => "its steps".to_owned(),
        crate::completion_contract::Unread::Linked(_) => "the cars that answer it".to_owned(),
        crate::completion_contract::Unread::Service(_) => {
            "another service's answer to a completion".to_owned()
        }
    };
    tracing::error!(job_id = %job.id, read = %what, error = %unread, "completion contract could not read the packet");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        format!(
            "nothing was written: reading {what} of job {} to judge its completion contract \
             failed ({unread}); send the same request again",
            job.id
        ),
    )
        .into_response()
}

/// A STATION FRAME RETURNS ON ITS TERMINAL (backlog 074cb7c8, design
/// ac03ddee D4). A frame's steps are appended after the packet's own
/// protocol, so the packet's terminal lookup never sees them and their
/// completion closed nothing and returned nothing: the frame stayed open
/// with its other terminal pending. A completed step past the packet's
/// own protocol now asks the repository to return its frame, which
/// answers `None` for a step that is no frame's terminal. It is asked by
/// the step's id: a move that landed after the write shifted the frame's
/// rows, so the step is no longer at the place it was written at (backlog
/// 9eb842d1). A re-send asks
/// again for every such step, innermost first, so a return a failed
/// answer left owed is finished by the same request. Steps of the
/// packet's own protocol pay nothing.
async fn return_station_frames<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    job_id: &boss_core::job::JobId,
    pinned: Option<&crate::registry::WorkflowSpec>,
    settling: Settling,
    actor: &boss_core::actor::ActorId,
) -> Result<bool, Response> {
    let own_steps = pinned.map_or(0, |spec| spec.steps.len());
    let past_own = |sort_order: i32| usize::try_from(sort_order).is_ok_and(|at| at >= own_steps);
    let steps = match settling {
        Settling::Wrote {
            step,
            sort_order,
            completed: true,
        } if past_own(sort_order) => vec![step],
        Settling::Wrote { .. } => return Ok(false),
        Settling::Resent => {
            let mut steps = state.jobs.list_steps(job_id).await.map_err(|e| {
                readiness_not_run(
                    job_id,
                    &format!("reading the steps to return a station frame failed: {e}"),
                )
            })?;
            steps.retain(|step| step.status == StepStatus::Completed && past_own(step.sort_order));
            steps.sort_by_key(|step| std::cmp::Reverse(step.sort_order));
            steps.iter().map(|step| step.id).collect()
        }
    };
    if steps.is_empty() {
        return Ok(false);
    }
    let stamp = state.publisher.stamp_with_actor(actor.clone()).await;
    let mut returned = Vec::new();
    for step in steps {
        if let Some(popped) = state
            .jobs
            .return_station_frame_at(job_id, step, &stamp)
            .await
            .map_err(|e| frame_not_returned(job_id, step, &e))?
        {
            returned.push(popped.frame_id);
        }
    }
    release_returned_frames_holds(state, job_id, &returned, actor).await;
    Ok(!returned.is_empty())
}

/// The calendar half of the returns above (backlog debd5560): the steps
/// each returned frame skipped hand their holds back
/// ([`crate::calendar_hook::after_frame_returned`]). Run on a first
/// return and on every retry that reads a recorded one, so a release the
/// calendar refused is settled by the next re-send. Best-effort, as every
/// release is: the frames have returned, so a read that fails here is
/// logged and left for that retry.
async fn release_returned_frames_holds<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    job_id: &boss_core::job::JobId,
    returned: &[uuid::Uuid],
    actor: &boss_core::actor::ActorId,
) {
    if returned.is_empty() || state.calendar.is_none() {
        return;
    }
    let read = match state.jobs.station_frames(job_id).await {
        Ok(frames) => state
            .jobs
            .list_steps(job_id)
            .await
            .map(|steps| (frames, steps)),
        Err(e) => Err(e),
    };
    let (frames, steps) = match read {
        Ok(read) => read,
        Err(e) => {
            tracing::warn!(job_id = %job_id, error = %e, "a returned frame's skipped steps could not be read; their calendar holds are left for a retry");
            return;
        }
    };
    // A `return` route returns the frames above in the same transaction,
    // which stamps every pop with one instant (aae79d4d).
    let instants: Vec<_> = frames
        .iter()
        .filter(|frame| returned.contains(&frame.id))
        .filter_map(|frame| frame.returned.as_ref().map(|pop| pop.at))
        .collect();
    let in_returned: std::collections::HashSet<_> = frames
        .iter()
        .filter(|frame| {
            frame
                .returned
                .as_ref()
                .is_some_and(|pop| instants.contains(&pop.at))
        })
        .flat_map(|frame| frame.admitted.step_ids.iter().copied())
        .collect();
    let frame_steps: Vec<Step> = steps
        .into_iter()
        .filter(|step| in_returned.contains(&step.id))
        .collect();
    crate::calendar_hook::after_frame_returned(
        state.calendar.as_ref(),
        &frame_steps,
        &actor.to_string(),
    )
    .await;
}

fn frame_not_returned(
    job_id: &boss_core::job::JobId,
    step: boss_core::job::StepId,
    e: &crate::port::JobsError,
) -> Response {
    tracing::error!(job_id = %job_id, step_id = %step, error = %e, "step written, but its station frame was not returned");
    let status = match e {
        crate::port::JobsError::SelectionConflict(_) | crate::port::JobsError::FeedRefused(_) => {
            StatusCode::CONFLICT
        }
        crate::port::JobsError::OverBudget(_) => StatusCode::PAYLOAD_TOO_LARGE,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (
        status,
        format!(
            "the step was written, but its station frame on job {job_id} was not returned \
             through step {step}: {e}"
        ),
    )
        .into_response()
}

/// The answer to a step write whose packet could not be closed: the step
/// is recorded, and what would close the packet, said once. The caller
/// must not read it as "nothing happened" — nor, as the 204 it replaced
/// let them, as "the packet closed" (backlog 29a7ea09).
///
/// The re-send is asked for only where a re-send can settle it (backlog
/// 0637287a). Every refusal but the 413 used to be a 500 carrying that
/// advice, and a recovery hold or an immutable record judges the same row
/// the same way each time, so a caller that retries a 5xx retried an
/// answer that could not change. Those are a 409 naming what would change
/// it, as the job door answers them (`persist_error_response`).
fn close_not_written(job_id: &boss_core::job::JobId, e: &crate::port::JobsError) -> Response {
    use crate::port::JobsError;
    tracing::error!(job_id = %job_id, error = %e, "step written, but its job close failed");
    let (status, next) = match e {
        // A close the event bound refused (backlog 4f8783fb) is a packet
        // too large to close. The 413 response names the reviewed
        // migration needed to externalise existing values.
        JobsError::OverBudget(_) => (StatusCode::PAYLOAD_TOO_LARGE, ""),
        JobsError::RecoveryHold(_) => (
            StatusCode::CONFLICT,
            "; a re-send is refused the same way until the hold lifts — its window ends, or \
             the packet's recovered_at and held_days are corrected — and closes the packet then",
        ),
        JobsError::ImmutableMetadata(_) => (
            StatusCode::CONFLICT,
            "; a re-send is refused the same way until the packet's metadata, or the protocol \
             version it is pinned to, admits the close",
        ),
        JobsError::Storage(_) | JobsError::JobChanged { .. } => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "; send the same request again — a re-send settles it",
        ),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, ""),
    };
    (
        status,
        format!("the step is recorded, but closing job {job_id} failed: {e}{next}"),
    )
        .into_response()
}

/// The one check both step doors run for a key its protocol reserves to
/// one declared writer (design f623e425; backlog 6c9183de): the 409 when
/// this write changes such a key and `caller` — the server-resolved
/// credential, never the self-asserted id — is not that writer for this
/// packet's host. `None` lets the write proceed. `asked_by` is reported
/// in the refusal, never believed.
fn refuse_undeclared_writer(
    old: &Step,
    new_metadata: &serde_json::Value,
    job: Option<&Job>,
    caller: Option<&crate::field_writer::CredentialedCaller>,
    asked_by: &str,
    door: &str,
) -> Option<Response> {
    use crate::field_writer;
    let reserved = field_writer::reserved_keys_changed(&old.fields, &old.metadata, new_metadata);
    if reserved.is_empty() {
        return None;
    }
    let job_host = job
        .and_then(|j| j.metadata.get(field_writer::HOST_KEY))
        .and_then(|v| v.as_str());
    let refused = field_writer::refused(&reserved, caller, job_host);
    if refused.is_empty() {
        return None;
    }
    Some(
        (
            StatusCode::CONFLICT,
            Json(field_writer::refusal_body(
                &old.id.to_string(),
                &old.title,
                door,
                asked_by,
                caller,
                &refused,
            )),
        )
            .into_response(),
    )
}

fn is_separate_car_release(step: &Step, job: Option<&Job>) -> bool {
    step.spec_slug.as_deref() == Some(crate::eligibility::RELEASE_STEP)
        && job.is_some_and(|job| job.kind == "ship-a-change")
}

/// A wider read can explain a refusal, but only the first judgement can
/// authorize the write (backlog 0c35b081).
async fn explain_release_refusal<T>(
    judged: Result<T, String>,
    reread: impl AsyncFnOnce() -> Result<T, String>,
) -> Result<T, String> {
    match judged {
        Err(why) => Err(reread().await.err().unwrap_or(why)),
        accepted => accepted,
    }
}

/// Metadata merges and conditional completion evidence keep a car's
/// release behind its own door (backlog 74515a2c): what they ask of the
/// exact phase row they target is judged by
/// [`crate::car_release::judge_ordinary_write`]. Their adapters fence the
/// raw expectation or the row version under the actual write lock.
async fn review_reservation_expectation<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    user: &User,
    old: &Step,
    job: Option<&boss_core::job::Job>,
    patch: &serde_json::Map<String, serde_json::Value>,
) -> Result<Option<serde_json::Map<String, serde_json::Value>>, Response> {
    use crate::car_release::OrdinaryWrite;
    let Some(job) = job.filter(|job| carries_release_authority(old, job)) else {
        return Ok(None);
    };
    if patch.contains_key(crate::car_release::transfer_write::RECEIPT) {
        return Err((
            StatusCode::CONFLICT,
            "a Review transfer receipt is written only by the station's transfer door",
        )
            .into_response());
    }
    // A correction's record is what spends its approval, so no other
    // write may plant, change or remove one (c3e83668).
    let correction = crate::car::RELEASER_CORRECTION;
    if let Some(sent) = patch.get(correction)
        && old.metadata.get(correction) != Some(sent)
    {
        return Err((
            StatusCode::CONFLICT,
            format!("{correction} is written only by the door that corrects a reservation"),
        )
            .into_response());
    }
    let car = car_of_one_step(job, old);
    let step = &car["steps"][0];
    let judge = |car: &serde_json::Value| {
        crate::car_release::judge_ordinary_write(car, &car["steps"][0], patch)
    };
    let refused = |why: String| {
        (
            StatusCode::CONFLICT,
            format!("boss release: REFUSED — {why}"),
        )
            .into_response()
    };
    // A separate Release refusal reads sibling steps for its wording.
    // An allowed head move also needs the sibling steps and branch gates.
    let judged = if is_separate_car_release(old, Some(job)) {
        explain_release_refusal(judge(&car), async || {
            judge(&car_around_step(state, job, old).await)
        })
        .await
    } else {
        judge(&car)
    };
    let judged = judged.map_err(refused)?;
    match judged {
        OrdinaryWrite::Unrelated => return Ok(None),
        OrdinaryWrite::Fenced => {}
        OrdinaryWrite::MovesHead => {
            let greens = greens_of_its_branch(state, job).await.map_err(|e| {
                refused(format!(
                    "the gates of its branch could not be read ({e}), so its newest green head \
                     is unknown. Nothing was written."
                ))
            })?;
            let head = patch
                .get(crate::car::HOLD_SHA)
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            let around = car_around_step(state, job, old).await;
            crate::car_release::moves_to_newest_green(&around, &around["steps"][0], head, &greens)
                .map_err(refused)?;
        }
        OrdinaryWrite::AsReleaser => {
            let reader = super::release::StoreReader {
                state,
                history_scope: None,
            };
            let by = super::release::release_actor(user);
            crate::car_release::may_release_as_on_step(&reader, &car, step, &by)
                .await
                .map_err(refused)?;
        }
    }
    // Only a NEW reservation is asked who it names (c3e83668). A clear, an
    // unrelated write and an old alias sent back unchanged are not, so a
    // registry that is down strands none of them.
    if let Some(value) = patch.get(crate::car::RELEASER)
        && !value.is_null()
        && old.metadata.get(crate::car::RELEASER) != Some(value)
    {
        super::reservation::admit_new(state, value).await?;
    }
    // Absence and identical markers need this fence too: a competing
    // reservation must not be overwritten by a previously read patch.
    let mut expect = crate::car_release::step_release_expectation(Some(step));
    // A head moves only under the hold it was judged on, never under a
    // release that landed since.
    if patch.contains_key(crate::car::RELEASE) || judged == OrdinaryWrite::MovesHead {
        expect.insert(
            crate::car::RELEASE.into(),
            old.metadata
                .get(crate::car::RELEASE)
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        );
    }
    Ok(Some(expect))
}

/// [`crate::detached_verdict`] at the step merge door. The run whose verdict
/// is judged is read here, unscoped like the release judge's own reads: it
/// decides a refusal, and one that cannot be read refuses the write. The
/// answer is the fence ([`crate::detached_verdict::fence`]), read off `old`,
/// the row as it stood before the run was read: the write lands only while
/// the step still names the run that was judged, holds the hold that was
/// judged and carries the verdict mark it carried then. The run's id alone
/// did not move when that run's verdict landed mid-flight, so a RELEASE
/// published inside the window came off in silence (review b10a6b8c F1).
async fn detaches_a_verdict<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    user: &User,
    old: &Step,
    job: Option<&Job>,
    patch: &mut serde_json::Map<String, serde_json::Value>,
) -> Result<Option<serde_json::Map<String, serde_json::Value>>, Response> {
    use crate::detached_verdict::{self, KEY};
    let Some(job) = job.filter(|job| job.kind == "ship-a-change") else {
        return Ok(None);
    };
    if !patch.contains_key(KEY) && !patch.contains_key(crate::step_release::KEY) {
        return Ok(None);
    }
    let unread = |why: String| {
        let why = format!("{why}, so its step release is not judged. Nothing was written.");
        (StatusCode::INTERNAL_SERVER_ERROR, why).into_response()
    };
    let car = super::release::packet_value(state, job.clone())
        .await
        .map_err(unread)?;
    // This step alone: a release of any other step of the car takes no run
    // off its review.
    let on_review = crate::car_release::review_step(&car)
        .is_some_and(|review| review["id"] == serde_json::json!(old.id));
    if !on_review {
        return Ok(None);
    }
    // Held or not: a hold placed while this write is in flight is caught by
    // the fence, so the run is read for every step release that clears it.
    let named = detached_verdict::run_cleared(&car, patch).map(str::to_string);
    let run = match named.as_deref().and_then(parse_job_id) {
        None => None,
        Some(id) => match state.jobs.get_job(&id).await {
            Ok(Some(run)) => Some(
                super::release::packet_value(state, run)
                    .await
                    .map_err(unread)?,
            ),
            Ok(None) => None,
            Err(e) => return Err(unread(format!("reading review run {id}: {e}"))),
        },
    };
    let by = super::release::release_actor(user);
    let at = crate::car::stamp(boss_clock_client::wall_now());
    let record = detached_verdict::judge(&car, run.as_ref(), patch, &by, &at)
        .map_err(|why| (StatusCode::CONFLICT, why).into_response())?;
    patch.remove(KEY);
    if let Some(record) = record {
        patch.insert(KEY.into(), record);
    }
    Ok(named.map(|run| detached_verdict::fence(&old.metadata, &run)))
}

/// The two steps a car's hold and release live on: its review, and the
/// `release` step of a protocol that declares one.
fn carries_release_authority(step: &Step, job: &Job) -> bool {
    job.kind == "ship-a-change"
        && (is_separate_car_release(step, Some(job))
            || step.spec_slug.as_deref() == Some(crate::car::REVIEW_SLUG)
            || step.title == crate::car::REVIEW)
}

/// `job` as the car judge reads one, carrying only the step in question.
fn car_of_one_step(job: &Job, step: &Step) -> serde_json::Value {
    serde_json::json!({"id": job.id, "metadata": job.metadata, "steps": [step]})
}

/// `job` as the release judge reads one, `step` first and the steps beside
/// it after: what a refusal on a Release step says next depends on the
/// car's review. Beside steps that could not be read are left out, and the
/// refusal says the review could not be read.
async fn car_around_step<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    job: &Job,
    step: &Step,
) -> serde_json::Value {
    let mut steps = vec![step.clone()];
    match state.jobs.list_steps(&job.id).await {
        Ok(beside) => steps.extend(beside.into_iter().filter(|other| other.id != step.id)),
        Err(e) => tracing::warn!(job = %job.id, error = %e, "steps beside a release step unread"),
    }
    serde_json::json!({"id": job.id, "kind": job.kind, "metadata": job.metadata, "steps": steps})
}

/// Every green recorded by a gate-run of the branch `job` rides, in its
/// own partition ([`crate::car_release::moves_to_newest_green`] judges
/// them). A car that names no branch has none.
async fn greens_of_its_branch<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    job: &Job,
) -> Result<Vec<crate::car_release::RecordedGreen>, crate::port::JobsError> {
    let branch = job.metadata["branch"].as_str().unwrap_or_default().trim();
    if branch.is_empty() {
        return Ok(Vec::new());
    }
    let filter = crate::port::JobFilter {
        kind: Some("gate-run".into()),
        metadata_contains: Some(serde_json::json!({"branch": branch})),
        partition: Some(job.partition),
        ..Default::default()
    };
    let runs = crate::list_every::list_every(state.jobs.as_ref(), &filter, MAX_LIMIT).await?;
    let ids: Vec<_> = runs.iter().map(|run| run.id).collect();
    let steps = state.jobs.list_steps_for_jobs(&ids).await?;
    Ok(crate::car_release::RecordedGreen::of_runs(&runs, &steps))
}

/// The answer to a write carrying a value its field may never hold
/// ([`crate::step_registry::StepRegistry::refused_values`], backlog
/// e9e1bdcb), or `None` when there is nothing to refuse. One answer for
/// every door that asks, naming fields and shapes and never the text.
pub(super) fn refuse_values(
    errors: Vec<crate::step_registry::ValidationError>,
) -> Option<Response> {
    if errors.is_empty() {
        return None;
    }
    let said: Vec<String> = errors.iter().map(ToString::to_string).collect();
    Some(
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("invalid step metadata: {}", said.join("; ")),
        )
            .into_response(),
    )
}

async fn metadata_patch_refusal<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    user: &User,
    old: &Step,
    caller: Option<&crate::field_writer::CredentialedCaller>,
    patch: &mut serde_json::Map<String, serde_json::Value>,
    allow_noop: bool,
) -> Option<Response> {
    let job_id = old.job_id;
    let step_id = old.id;
    // `authority_role` is immutable across writes: the persisted value wins, so a body can neither raise nor
    // lower the required sign-off authority — nor shed it with null.
    patch.remove("authority_role");

    // THE STANDING REFUSALS, AS THE WRITE LANDS (design 26a89f11,
    // exhibits). A repeated anchor, a value over the field's inline
    // bound, or a binding to an anchor the step does not carry is what a
    // record may never say, so it is refused here, where the writer is on
    // the line — not at done, where it would land on the reviewer. Judged
    // against the row AS IT WOULD STAND (the patch overlaid, null
    // removing), and only for the fields this write touches or that bind
    // one it touches. A step whose fields declare none of these answers
    // exactly as before.
    let merged_view = {
        let mut md = old.metadata.as_object().cloned().unwrap_or_default();
        for (k, v) in patch.iter() {
            if v.is_null() {
                md.remove(k);
            } else {
                md.insert(k.clone(), v.clone());
            }
        }
        serde_json::Value::Object(md)
    };
    // A VALUE THE KIND SAYS ITS FIELD NEVER HOLDS (backlog e9e1bdcb), first
    // of these, so no other refusal answers over a pasted credential.
    if let Some(refusal) = refuse_values(state.step_registry.refused_values(
        &old.kind,
        &merged_view,
        |k| patch.contains_key(k),
    )) {
        return Some(refusal);
    }
    // `human_only` is the protocol's (adac8fa4): deleting it here with `null`, or flipping it, and then PUTting the
    // status alone was the second road round the completion check.
    if crate::human_only::declaration_changed(&old.metadata, &merged_view) {
        return Some(
            (
                StatusCode::FORBIDDEN,
                Json(crate::human_only::change_refusal_body(
                    &step_id.to_string(),
                    &old.title,
                    &old.metadata,
                )),
            )
                .into_response(),
        );
    }
    // THE PERSON'S RECORD (backlog 50f012ed). Completions write their
    // fields here and then PUT the status (e39a9d2a), and the PUT's
    // completion check refuses only the flip — so an agent completing a
    // person's step landed its fields and was refused the status, and
    // the record kept a write the step reserves for a person. The
    // person check, on the actor that SIGNED this write, over
    // every key it would change that is not context for the person
    // (`human_only::record_keys_changed` holds the rule and its why).
    // Open steps only: a terminal row is the adapter's refusal below.
    // A step ASKED of a person at runtime is the person's record too
    // (backlog bf04cfca): an agent may ask and add context, never write
    // the answer — and the ask itself (`human_presentation`,
    // `nomination_requested`) is not context, so deleting it to end the
    // ask without the person is refused here like the answer.
    if !matches!(old.status, StepStatus::Completed | StepStatus::Skipped)
        && crate::human_only::reserved_for_a_person(old)
    {
        // Validate the same declared-writer guard before treating any
        // of its fields as context. Fetch failure is never no host.
        let job =
            if old.fields.iter().any(|field| field.writer.is_some()) {
                match state.jobs.get_job(&job_id).await {
                    Ok(job) => job,
                    Err(e) => return Some(
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            format!(
                                "reading packet {job_id} failed, so its step is not written: {e}"
                            ),
                        )
                            .into_response(),
                    ),
                }
            } else {
                None
            };
        if let Some(refusal) = refuse_undeclared_writer(
            old,
            &merged_view,
            job.as_ref(),
            caller,
            &user.id,
            &format!("PATCH /api/jobs/{job_id}/steps/{step_id}/metadata"),
        ) {
            return Some(refusal);
        }
        let refused = crate::human_only::record_keys_changed_by_writer(
            old,
            &merged_view,
            caller,
            job.as_ref()
                .and_then(|job| job.metadata.get(crate::field_writer::HOST_KEY))
                .and_then(|value| value.as_str()),
        );
        if !refused.is_empty()
            && let Err(why) =
                crate::human_only::person_check(state.roster.as_deref(), &user.id).await
        {
            return Some(
                (
                    StatusCode::FORBIDDEN,
                    Json(crate::human_only::reserved_write_refusal_body(
                        old,
                        &format!("PATCH /api/jobs/{job_id}/steps/{step_id}/metadata"),
                        &user.id,
                        &why,
                        &refused,
                    )),
                )
                    .into_response(),
            );
        }
    }
    // `outcome_kind` too (b433bdf3): the PUT's abort exemption reads the
    // stored value, so a merge of `aborted` onto an ordinary terminal
    // followed by a bare completing PUT walked past the blocker gate.
    // Refused rather than stripped like `authority_role`, as
    // `human_only` is, so the caller is told; an unchanged re-send is
    // not a change and lands. On a terminal row the adapter's refusal
    // below speaks instead, as it does for every other key.
    let protocol_keys =
        crate::step_metadata_write::protocol_keys_changed(&old.metadata, &merged_view);
    if !protocol_keys.is_empty()
        && !matches!(old.status, StepStatus::Completed | StepStatus::Skipped)
    {
        return Some(
            (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": "metadata patch changes a key the protocol owns",
                    "step_id": step_id.to_string(),
                    "refused_keys": protocol_keys,
                    "hint": crate::step_metadata_write::PROTOCOL_KEYS_HINT,
                })),
            )
                .into_response(),
        );
    }
    // A verdict's mark that got here is sent back as it was read. It is
    // judged against `old` and applied to the row as it stands, so it could
    // undo the mark of a verdict that landed since: it is dropped, as an
    // unchanged reserved key is below (review 943bf29a F4).
    if !matches!(old.status, StepStatus::Completed | StepStatus::Skipped)
        && patch.remove(crate::detached_verdict::MARK).is_some()
        && patch.is_empty()
        && allow_noop
    {
        return Some(StatusCode::NO_CONTENT.into_response());
    }
    // A RECORD OF HOW THE WORK WAS STARTED (backlog e6b05dd6, review
    // fd7f1030 F2): a key the step declares `records_before_claim` is the
    // first-record door's alone. A merge could otherwise stand a value in
    // for the record, or squat on the key so the launcher's real record is
    // refused as a conflict. An unchanged re-send is not a change.
    let started = crate::records_before_claim::changed(&old.metadata, &merged_view);
    if !started.is_empty() && !matches!(old.status, StepStatus::Completed | StepStatus::Skipped) {
        return Some(
            (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": "metadata patch writes a record of how the step's work was started",
                    "step_id": step_id.to_string(),
                    "refused_keys": started,
                    "hint": "these keys are written once, through POST \
                             /api/jobs/{id}/steps/{step_id}/metadata/records, before the step \
                             is claimed (records_before_claim)",
                })),
            )
                .into_response(),
        );
    }
    // A RECORD ONE MACHINE ACTOR WRITES (backlog aa816dd4). ops-request's
    // `nothing-to-do` record closes a request with nobody asked, and any
    // caller with Update could write it; a step declaring `written_by`
    // refuses its fields from every OTHER automation or agent session,
    // and never from a person (`written_by` holds the rule and its why).
    // Open steps only: a terminal row is the adapter's refusal below.
    if !matches!(old.status, StepStatus::Completed | StepStatus::Skipped)
        && let Some(writer) = crate::written_by::declared(&old.metadata)
    {
        let refused =
            crate::written_by::refused_keys(&old.metadata, &merged_view, &old.fields, &user.id);
        if !refused.is_empty() {
            return Some(
                (
                    StatusCode::FORBIDDEN,
                    Json(crate::written_by::refusal_body(
                        &step_id.to_string(),
                        &old.title,
                        &format!("PATCH /api/jobs/{job_id}/steps/{step_id}/metadata"),
                        &user.id,
                        writer,
                        &refused,
                    )),
                )
                    .into_response(),
            );
        }
    }
    // A KEY WITH ONE DECLARED WRITER (design f623e425; backlog
    // 6c9183de). The approve step's runner keys were writable here by
    // anyone with Update on the step, so a passkey could be asked to sign
    // a plan the runner never rendered. The packet is read only for a
    // step that declares a writer, since only the host binding needs it;
    // a read that fails is refused, not read as "no packet".
    if !matches!(old.status, StepStatus::Completed | StepStatus::Skipped)
        && old.fields.iter().any(|f| f.writer.is_some())
    {
        let job = match state.jobs.get_job(&job_id).await {
            Ok(job) => job,
            Err(e) => {
                return Some(
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("reading packet {job_id} failed, so its step is not written: {e}"),
                    )
                        .into_response(),
                );
            }
        };
        if let Some(refusal) = refuse_undeclared_writer(
            old,
            &merged_view,
            job.as_ref(),
            caller,
            &user.id,
            &format!("PATCH /api/jobs/{job_id}/steps/{step_id}/metadata"),
        ) {
            return Some(refusal);
        }
        // Judged against `old`, applied to the row as it stands: an
        // unchanged re-send of a reserved key could put back a value the
        // writer replaced in between (review S3). It changes nothing by
        // this door's own judgement, so it is dropped, and a patch that
        // was nothing else is the no-op it is — unless the caller IS the
        // key's writer, whose own write is the record and lands as sent
        // (follow-up a of the review of car f3365343).
        let job_host = job
            .as_ref()
            .and_then(|j| j.metadata.get(crate::field_writer::HOST_KEY))
            .and_then(|v| v.as_str());
        if crate::field_writer::strip_unchanged_reserved(
            &old.fields,
            &old.metadata,
            patch,
            caller,
            job_host,
        ) && patch.is_empty()
            && allow_noop
        {
            return Some(StatusCode::NO_CONTENT.into_response());
        }
    }
    let refusals =
        crate::step_registry::StepRegistry::standing_refusals(&old.fields, &merged_view, |k| {
            patch.contains_key(k)
        });
    if !refusals.is_empty() {
        let msg = refusals
            .iter()
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
            .join("; ");
        return Some(
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("invalid step metadata: {msg}"),
            )
                .into_response(),
        );
    }

    unopened_stamp_refusal(state, old, patch).await
}

/// Record first evidence without replacing its immutable receipt.
pub(super) async fn record_step_metadata<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path((id, step_id_str)): Path<(String, String)>,
    CurrentUser(user): CurrentUser,
    caller: Option<axum::Extension<crate::field_writer::CredentialedCaller>>,
    headers: axum::http::HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> Response {
    use crate::first_record::FirstRecordResult;
    let (first_scope, ordinary_refusal) =
        match super::signer::policy_first(&state, &user, &headers).await {
            Ok(scope) => scope,
            Err(refusal) => return refusal,
        };
    let job_id = match super::jobs::resolve_path_job_id(&state, &id).await {
        Ok(job_id) => job_id,
        Err(refusal) => return refusal,
    };
    let Some(step_id) = parse_step_id(&step_id_str) else {
        return (StatusCode::BAD_REQUEST, "invalid step id").into_response();
    };
    let Some(object) = body.as_object() else {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            "record body must be an object",
        )
            .into_response();
    };
    let Some(key) = object.get("key").and_then(|v| v.as_str()) else {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            "record key must be a string",
        )
            .into_response();
    };
    let Some(value) = object.get("value") else {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            "record value is required; null is a value",
        )
            .into_response();
    };
    if !crate::first_record::valid_key(key)
        || object.get("expected_absence") != Some(&serde_json::Value::Bool(true))
        || object.len() != 3
    {
        return (StatusCode::UNPROCESSABLE_ENTITY, "record requires a nonblank bounded key, value and expected_absence:true, with no other fields").into_response();
    }
    let (old, version) = match state.jobs.get_step_versioned(&step_id).await {
        Ok(Some(row)) => row,
        Ok(None) => return step_not_found(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    if old.job_id != job_id {
        return step_not_found();
    }
    let changed = old.metadata.get(key) != Some(value);
    let signer = match super::signer::resolve(
        &state,
        &old,
        [key].into_iter().filter(|_| changed),
        &headers,
        caller.as_ref().map(|axum::Extension(c)| c),
        &user.id,
        &format!("POST /api/jobs/{job_id}/steps/{step_id}/metadata/records"),
    )
    .await
    {
        Ok(signer) => signer,
        Err(refusal) => return refusal,
    };
    if signer.is_none()
        && let Some(refusal) = ordinary_refusal
    {
        return refusal;
    }
    let user = signer
        .as_ref()
        .map(|signer| signer.user.clone())
        .unwrap_or(user);
    let scope = if signer.is_none() {
        first_scope
    } else {
        match state.policy.ask(&user, controls::UPDATE_STEP).await {
            Ok(Decision::Allow { scope }) => scope,
            Ok(Decision::Deny { reason }) => {
                return (StatusCode::FORBIDDEN, reason).into_response();
            }
            Err(e) => return e.into_response(),
        }
    };
    let job = match state.jobs.get_job(&job_id).await {
        Ok(Some(job)) if step_writable(&user, &scope, Some(&job), &old) => job,
        Ok(_) => return step_not_found(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    if carries_release_authority(&old, &job) && key == crate::car_release::transfer_write::RECEIPT {
        return (
            StatusCode::CONFLICT,
            "a Review transfer receipt is written only by the station's transfer door",
        )
            .into_response();
    }
    // A first record is immutable, so one planted here would refuse the
    // merge door's own record of a later detachment (backlog d13c6642).
    if key == crate::detached_verdict::KEY {
        return (
            StatusCode::CONFLICT,
            format!("{key} is written only by a step release that detaches a verdict"),
        )
            .into_response();
    }
    // The release writer must be able to clear the hold and operator stop
    // with its evidence under the same lock. A first record is immutable,
    // on today's review step as on a separate one.
    if carries_release_authority(&old, &job)
        && matches!(
            key,
            crate::car::RELEASE
                | crate::car::RELEASER
                | crate::car::RELEASER_CORRECTION
                | crate::car::HOLD_SHA
                | crate::car::OPERATOR_STOP
                | "hold"
        )
    {
        return (StatusCode::CONFLICT, {
            let car = if is_separate_car_release(&old, Some(&job)) {
                car_around_step(&state, &job, &old).await
            } else {
                car_of_one_step(&job, &old)
            };
            crate::car_release::immutable_authority(&car, &car["steps"][0], key)
        })
            .into_response();
    }
    // A RECORD OF HOW THE WORK WAS STARTED (backlog e6b05dd6, review
    // fd7f1030 F1): a key the step declares `records_before_claim` is
    // written only while no one holds the step, because the launcher and
    // the run it started sign as the same agent and WHEN is the one thing
    // that tells them apart. Judged here, on the server, so the honest
    // launcher's own check is no longer the only one. A replay of the
    // stored record changes nothing and goes on to be answered as one;
    // the version guard below refuses a claim that lands in between.
    if changed
        && let Some(why) = crate::records_before_claim::refusal(&old.metadata, old.status, key)
    {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": why,
                "step_id": step_id.to_string(),
                "refused_key": key,
            })),
        )
            .into_response();
    }
    let caller = match signer.as_ref() {
        Some(signer) => match signer.caller(&state, &old, &job).await {
            Ok(caller) => Some(axum::Extension(caller)),
            Err(refusal) => return refusal,
        },
        None => caller,
    };
    let mut metadata = old.metadata.as_object().cloned().unwrap_or_default();
    metadata.insert(key.into(), value.clone());
    let proposed = serde_json::Value::Object(metadata);
    if let Some(refusal) = refuse_values(state.step_registry.refused_values(
        &old.kind,
        &proposed,
        |name| name == key,
    )) {
        return refusal;
    }
    let route = format!("POST /api/jobs/{job_id}/steps/{step_id}/metadata/records");
    if key == "authority_role"
        || key == crate::human_only::KEY
        || crate::human_only::declaration_changed(&old.metadata, &proposed)
    {
        return (
            StatusCode::FORBIDDEN,
            "a record cannot change protocol authority or human admission",
        )
            .into_response();
    }
    let protocol_keys = crate::step_metadata_write::protocol_keys_changed(&old.metadata, &proposed);
    if !protocol_keys.is_empty() {
        return (StatusCode::CONFLICT, Json(serde_json::json!({"error":"record changes protocol-owned keys", "refused_keys":protocol_keys}))).into_response();
    }
    // A person's record, by protocol or by a runtime ask (bf04cfca).
    if crate::human_only::reserved_for_a_person(&old) {
        if let Some(refusal) = refuse_undeclared_writer(
            &old,
            &proposed,
            Some(&job),
            caller.as_ref().map(|axum::Extension(c)| c),
            &user.id,
            &route,
        ) {
            return refusal;
        }
        let refused = crate::human_only::record_keys_changed_by_writer(
            &old,
            &proposed,
            caller.as_ref().map(|axum::Extension(c)| c),
            job.metadata
                .get(crate::field_writer::HOST_KEY)
                .and_then(|value| value.as_str()),
        );
        if !refused.is_empty()
            && let Err(why) =
                crate::human_only::person_check(state.roster.as_deref(), &user.id).await
        {
            return (
                StatusCode::FORBIDDEN,
                Json(crate::human_only::reserved_write_refusal_body(
                    &old, &route, &user.id, &why, &refused,
                )),
            )
                .into_response();
        }
    }
    if let Some(writer) = crate::written_by::declared(&old.metadata) {
        let refused =
            crate::written_by::refused_keys(&old.metadata, &proposed, &old.fields, &user.id);
        if !refused.is_empty() {
            return (
                StatusCode::FORBIDDEN,
                Json(crate::written_by::refusal_body(
                    &step_id.to_string(),
                    &old.title,
                    &route,
                    &user.id,
                    writer,
                    &refused,
                )),
            )
                .into_response();
        }
    }
    if let Some(refusal) = refuse_undeclared_writer(
        &old,
        &proposed,
        Some(&job),
        caller.as_ref().map(|axum::Extension(c)| c),
        &user.id,
        &route,
    ) {
        return refusal;
    }
    let fields: Vec<_> = old
        .fields
        .iter()
        .filter(|field| field.name == key)
        .cloned()
        .map(|mut field| {
            field.required = false;
            field
        })
        .collect();
    if let Err(errors) =
        crate::step_registry::StepRegistry::validate_authored_fields(&fields, &proposed)
    {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; "),
        )
            .into_response();
    }
    let errors =
        crate::step_registry::StepRegistry::standing_refusals(&old.fields, &proposed, |name| {
            name == key
        });
    if !errors.is_empty() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; "),
        )
            .into_response();
    }
    let recorded = serde_json::Map::from_iter([(key.to_string(), value.clone())]);
    if let Some(refusal) = unopened_stamp_refusal(&state, &old, &recorded).await {
        return refusal;
    }
    let Some(actor) = user.ambient_actor() else {
        return (
            StatusCode::FORBIDDEN,
            "a first record requires an authenticated actor",
        )
            .into_response();
    };
    let stamp = state
        .publisher
        .stamp_with_actor(actor.clone())
        .await
        .with_partition(job.partition);
    if let Some(signer) = &signer
        && let Err(refusal) = signer.before_write()
    {
        return (StatusCode::CONFLICT, refusal.to_string()).into_response();
    }
    let guard = match signer
        .as_ref()
        .map(|signer| signer.write_guard(version, &job))
        .transpose()
    {
        Ok(guard) => guard,
        Err(refusal) => return (StatusCode::CONFLICT, refusal.to_string()).into_response(),
    };
    match state
        .jobs
        .record_step_metadata_guarded_at(
            &step_id,
            key,
            value,
            Some(version),
            &stamp,
            guard.as_ref(),
        )
        .await
    {
        Ok(result @ FirstRecordResult::Recorded(_)) => {
            if job.status == JobStatus::Open {
                reevaluate_and_persist(&state, &job, &actor).await;
            }
            (StatusCode::CREATED, Json(result)).into_response()
        }
        Ok(result @ FirstRecordResult::Replayed(_)) => {
            (StatusCode::OK, Json(result)).into_response()
        }
        Ok(result @ (FirstRecordResult::Conflict { .. } | FirstRecordResult::Terminal)) => {
            (StatusCode::CONFLICT, Json(result)).into_response()
        }
        Ok(FirstRecordResult::NotFound) => step_not_found(),
        Err(crate::port::JobsError::StepChanged { .. }) => (
            StatusCode::CONFLICT,
            "step changed since record authority was judged; retry after reading it",
        )
            .into_response(),
        Err(crate::port::JobsError::SignerWriteRefused { reason }) => {
            (StatusCode::CONFLICT, reason).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// `PATCH /api/jobs/{id}/steps/{step_id}/metadata` — merge top-level
/// metadata keys into the Step, atomically, server-side. The step-side
/// twin of `PATCH /api/jobs/{id}/metadata`, and the same contract: the
/// body is a JSON object of top-level keys, a `null` value REMOVES the
/// key, every other value replaces that key wholesale. Status,
/// assignee, and every other step field are untouchable through this
/// route — a `status` key in the body is just a metadata key named
/// "status", exactly as it is on the job merge.
///
/// WHY IT EXISTS: the same lost-update race the job merge retired.
/// With only the overlay PUT, every caller that wanted to set one
/// metadata key ran GET → spread → PUT client-side, and PUT metadata
/// is replaced wholesale — so a concurrent writer's keys were erased
/// by whichever write landed second. The merge now happens inside one
/// adapter transaction against the row as it stands.
///
/// A terminal step is refused with the PUT's own 409 shape (job
/// 903e6b90: the caller is TOLD, never 204'd into believing a frozen
/// write landed), and the hint names the doors that work, because a
/// completed step is a record of what happened: the corrections door
/// for a correction, the job metadata merge for an annotation. A patch
/// that CHANGES NOTHING is the one exception, answered 204 like the
/// PUT's idempotent re-send: this door said "nothing redelivers through
/// this route" until e39a9d2a moved the gate verdict, auto-park, boss
/// park, prove and design onto it, each of which re-sends on a retry
/// ([`crate::step_metadata_write::patch_is_noop`]).
///
/// THE WRITER'S JUDGEMENT (backlog cd1f68c6). A writer that decided its
/// patch on a read sends the keys it read, as it read them (`null` =
/// absent), as a JSON object in the
/// [`crate::step_metadata_write::EXPECT_HEADER`] header. The merge
/// lands only while the row, under the write's own lock, still reads
/// that way, and is otherwise the step race — 409 `step_changed`,
/// nothing written — which the writer answers by reading again. Without
/// the header the merge is judged exactly as it always was. An
/// unreadable header is 400: a writer that asked to be judged is never
/// written unjudged.
///
/// Policy: the same coarse `(Update, step)` gate as the step PUT.
pub(super) async fn patch_step_metadata<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path((id, step_id_str)): Path<(String, String)>,
    CurrentUser(user): CurrentUser,
    // The caller as a server-side credential door resolved it — the only
    // identity a declared field writer believes (design f623e425).
    caller: Option<axum::Extension<crate::field_writer::CredentialedCaller>>,
    headers: axum::http::HeaderMap,
    Json(patch): Json<serde_json::Value>,
) -> Response {
    patch_step_metadata_expecting(
        State(state),
        Path((id, step_id_str)),
        CurrentUser(user),
        caller,
        headers,
        Json(patch),
        StepMetadataExpectation::default(),
    )
    .await
}

/// A server-side write comparison. The separate Release writer carries
/// the authenticated actor and row version from its exact phase judgment.
#[derive(Default)]
pub(super) struct StepMetadataExpectation {
    pub metadata: Option<serde_json::Map<String, serde_json::Value>>,
    pub release_version: Option<(crate::port::StepVersion, String)>,
}

/// [`patch_step_metadata`], with a precondition the adapter judges
/// under the write's own row lock: the merge lands only while the step's
/// metadata still reads as `expect` on every key it names, and is refused
/// as the step race (409 `step_changed`) otherwise. `expect` is the
/// DOOR's precondition, never on the wire — the release door calls it
/// with the hold it judged (review 792b871a N1), so every check this
/// door makes still stands in front of that write. The WRITER's
/// judgement arrives in [`crate::step_metadata_write::EXPECT_HEADER`]
/// and is joined to it ([`crate::step_metadata_write::join_expectations`]):
/// it can narrow the rows the write lands on, never replace the door's.
pub(super) async fn patch_step_metadata_expecting<
    R: JobsRepository + 'static,
    B: EventBus + 'static,
>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path((id, step_id_str)): Path<(String, String)>,
    CurrentUser(user): CurrentUser,
    caller: Option<axum::Extension<crate::field_writer::CredentialedCaller>>,
    headers: axum::http::HeaderMap,
    Json(patch): Json<serde_json::Value>,
    expectation: StepMetadataExpectation,
) -> Response {
    let StepMetadataExpectation {
        metadata: expect,
        release_version,
    } = expectation;
    // Row 27765 (backlog 97f98011): David's ratify, PATCH
    // /api/jobs/06170f1c/steps/544e70e3-…/metadata, answered 400 here
    // before its body was judged. The job segment resolves a short id.
    let job_id = match super::jobs::resolve_path_job_id(&state, &id).await {
        Ok(job_id) => job_id,
        Err(refusal) => return refusal,
    };
    let step_id = match parse_step_id(&step_id_str) {
        Some(id) => id,
        None => return (StatusCode::BAD_REQUEST, "invalid step id").into_response(),
    };
    let serde_json::Value::Object(mut patch) = patch else {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            "metadata patch must be a JSON object of top-level keys",
        )
            .into_response();
    };

    // A gate submission is a bound gate-run envelope, never step
    // metadata. Refuse both poisoning and its later removal through
    // this door before any merge (7c5487ae B1, 5746).
    if patch.contains_key(crate::gate_reservation::SUBMISSION) {
        return (
            StatusCode::CONFLICT,
            "gate_submission is not step metadata and cannot be written through this door",
        )
            .into_response();
    }

    // The keys the writer judged its patch on (backlog cd1f68c6), read
    // before anything else is: one that cannot be read is refused, never
    // dropped into the unjudged write it asked not to be.
    let judged = match headers.get(crate::step_metadata_write::EXPECT_HEADER) {
        None => None,
        Some(raw) => match crate::step_metadata_write::expectation_from_header(raw.as_bytes()) {
            Ok(judged) => Some(judged),
            Err(why) => return (StatusCode::BAD_REQUEST, why).into_response(),
        },
    };

    let (first_scope, ordinary_refusal) =
        match super::signer::policy_first(&state, &user, &headers).await {
            Ok(scope) => scope,
            Err(refusal) => return refusal,
        };

    let (old, version) = match state.jobs.get_step_versioned(&step_id).await {
        Ok(Some(s)) => s,
        Ok(None) => return (StatusCode::NOT_FOUND, "step not found").into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    // Same containment rule as the claim route: a step addressed
    // through a job it does not belong to is not found THERE.
    if old.job_id != job_id {
        return (StatusCode::NOT_FOUND, "step not on this job").into_response();
    }
    let changed_keys = patch
        .iter()
        .filter(|(key, value)| {
            if value.is_null() {
                old.metadata.get(*key).is_some()
            } else {
                old.metadata.get(*key) != Some(*value)
            }
        })
        .map(|(key, _)| key);
    let signer = match super::signer::resolve(
        &state,
        &old,
        changed_keys,
        &headers,
        caller.as_ref().map(|axum::Extension(c)| c),
        &user.id,
        &format!("PATCH /api/jobs/{job_id}/steps/{step_id}/metadata"),
    )
    .await
    {
        Ok(signer) => signer,
        Err(refusal) => return refusal,
    };
    if signer.is_none()
        && let Some(refusal) = ordinary_refusal
    {
        return refusal;
    }
    let user = signer
        .as_ref()
        .map(|signer| signer.user.clone())
        .unwrap_or(user);
    let scope = if signer.is_none() {
        first_scope
    } else {
        match state.policy.ask(&user, controls::UPDATE_STEP).await {
            Ok(Decision::Deny { reason }) => {
                return (StatusCode::FORBIDDEN, reason).into_response();
            }
            Ok(Decision::Allow { scope }) => scope,
            Err(e) => return e.into_response(),
        }
    };
    // The PUT's scope rule, at the door that writes the same record
    // (backlog 0a8a2463): the packet in the caller's scope, or the step
    // already theirs. A read that fails is refused, not read as "no
    // packet" (5186c5e1).
    let signer_job = match state.jobs.get_job(&job_id).await {
        Ok(job) if step_writable_reported(&state, &user, &scope, job.as_ref(), &old) => job,
        Ok(_) => return step_not_found(),
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("reading packet {job_id} failed, so its step is not written: {e}"),
            )
                .into_response();
        }
    };
    let release_row = is_separate_car_release(&old, signer_job.as_ref());
    let release_write_version = match release_version {
        Some((read, actor)) if release_row && super::release::release_actor(&user) == actor => {
            Some(read)
        }
        Some(_) => {
            return (
                StatusCode::CONFLICT,
                "the judged release writer or step changed before the write",
            )
                .into_response();
        }
        None => None,
    };
    let caller = match signer.as_ref() {
        Some(signer) => match signer_job.as_ref() {
            Some(job) => match signer.caller(&state, &old, job).await {
                Ok(caller) => Some(axum::Extension(caller)),
                Err(refusal) => return refusal,
            },
            None => return step_not_found(),
        },
        None => caller,
    };

    // A step release that would take a standing verdict off a held car's
    // review step is refused, or records what it detaches (backlog d13c6642).
    let detach_guard =
        match detaches_a_verdict(&state, &user, &old, signer_job.as_ref(), &mut patch).await {
            Ok(guard) => guard,
            Err(refusal) => return refusal,
        };

    // The authenticated separate release already judged the exact row.
    // An unrelated internal expectation cannot substitute for that judge.
    let authority_guard = if expect.is_none() || (release_row && release_write_version.is_none()) {
        match review_reservation_expectation(&state, &user, &old, signer_job.as_ref(), &patch).await
        {
            Ok(expect) => expect,
            Err(refusal) => return refusal,
        }
    } else {
        None
    };
    // The writer's judgement joins the door's fence. Two values for one
    // key name a row that cannot exist: the row has moved since the
    // writer read it, which is the race the adapter would refuse.
    let start_key = crate::agent_budget::WORKER_START_EXPECTATION;
    let mut start_guard = None;
    if old.spec_slug.as_deref() == Some("building")
        && signer_job
            .as_ref()
            .is_some_and(|job| job.kind == crate::agent_budget::RUN_KIND)
        && let Some(sent) = patch.get(start_key)
    {
        let stored = old.metadata.get(start_key);
        if stored
            .is_some_and(|expected| expected["schema"] == crate::execution_inputs::START_SCHEMA)
            && stored != Some(sent)
        {
            return (
                StatusCode::CONFLICT,
                crate::execution_inputs::EXPECTATION_REFUSAL,
            )
                .into_response();
        }
        if sent["schema"] == crate::execution_inputs::START_SCHEMA
            && !crate::execution_inputs::start_expectation_valid(sent)
        {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                "worker_start_expectation requires a complete schema-3 binding",
            )
                .into_response();
        }
        start_guard = Some(serde_json::Map::from_iter([(
            start_key.to_owned(),
            stored.cloned().unwrap_or_default(),
        )]));
    }
    let expect = match crate::step_metadata_write::join_expectations(expect, authority_guard)
        .and_then(|expect| crate::step_metadata_write::join_expectations(expect, judged))
        .and_then(|expect| crate::step_metadata_write::join_expectations(expect, start_guard))
        .and_then(|expect| crate::step_metadata_write::join_expectations(expect, detach_guard))
    {
        Ok(expect) => expect,
        Err(_moved) => {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": crate::step_metadata_write::STEP_CHANGED_ERROR,
                    "code": crate::step_metadata_write::STEP_CHANGED_CODE,
                })),
            )
                .into_response();
        }
    };

    if let Some(refusal) = metadata_patch_refusal(
        &state,
        &user,
        &old,
        caller.as_ref().map(|axum::Extension(c)| c),
        &mut patch,
        true,
    )
    .await
    {
        return refusal;
    }

    // A manual nomination records intent here before its holder PUT.
    // Check the new target before this record can stand on its own.
    let judged_nomination = if !matches!(old.status, StepStatus::Completed | StepStatus::Skipped)
        && let Some(sent) = patch.get(NOMINATION_REQUESTED)
        && old.metadata.get(NOMINATION_REQUESTED) != Some(sent)
        && let Some(target) = sent.get("assignee_id").and_then(serde_json::Value::as_str)
        && !target.trim().is_empty()
    {
        match judge_review_nomination(&state, signer_job.as_ref(), &old, target).await {
            Ok(judged) => judged,
            Err(refusal) => return refusal,
        }
    } else {
        false
    };

    // The parent packet: the event stamp inherits its admission-fixed
    // partition, and the re-evaluator runs against it.
    let parent_job = state.jobs.get_job(&job_id).await.ok().flatten();

    let actor = user
        .ambient_actor()
        .unwrap_or_else(|| boss_core::actor::ActorId::Automation("platform".into()));
    let mut stamp = state.publisher.stamp_with_actor(actor.clone()).await;
    if let Some(j) = &parent_job {
        stamp = stamp.with_partition(j.partition);
    }
    let stamp = stamp;
    if let Some(signer) = &signer
        && let Err(refusal) = signer.before_write()
    {
        return (StatusCode::CONFLICT, refusal.to_string()).into_response();
    }
    let guard = match (signer.as_ref(), signer_job.as_ref()) {
        (Some(signer), Some(job)) => match signer.write_guard(version, job) {
            Ok(guard) => Some(guard),
            Err(refusal) => return (StatusCode::CONFLICT, refusal.to_string()).into_response(),
        },
        (Some(_), None) => return step_not_found(),
        (None, _) => None,
    };

    // A merge that moves the shape voids the stamps it leaves behind
    // INSIDE the adapter's transaction, judged against the row under its
    // lock, and records the invalidation event with the row (design
    // 87329a13). It was judged here, against `old` — a read taken before
    // the write — and recorded best-effort in a transaction of its own:
    // a void the log could lose, which the rebuild now depends on.
    // Only the admitted credential-bound context exception carries a
    // whole-row version for context writes. A judged review nomination
    // also carries that version so a concurrent step write wins before
    // its intent can land. Other merges keep their existing expectations.
    let context_version = release_write_version.or((judged_nomination
        || crate::human_only::credential_context_supplied(
            &old,
            &patch,
            caller.as_ref().map(|axum::Extension(c)| c),
            signer_job
                .as_ref()
                .and_then(|job| job.metadata.get(crate::field_writer::HOST_KEY))
                .and_then(|value| value.as_str()),
        ))
    .then_some(version));
    let written = match state
        .jobs
        .merge_step_metadata_checked_at(
            &step_id,
            &patch,
            &stamp,
            guard.as_ref(),
            expect.as_ref(),
            context_version,
        )
        .await
    {
        Ok(step) => step,
        // The packet budget or the event bound refused it (backlog
        // 4f8783fb): nothing was written, and the text names the size,
        // the budget, the bound and the reviewed recovery dependency.
        Err(crate::port::JobsError::OverBudget(refusal)) => {
            return (StatusCode::PAYLOAD_TOO_LARGE, refusal.to_string()).into_response();
        }
        Err(crate::port::JobsError::FirstRecordImmutable { id, key }) => {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": "first-record evidence is immutable",
                    "step_id": id.to_string(),
                    "key": key,
                })),
            )
                .into_response();
        }
        // The adapter's row-riding check wins over our `old` fetch —
        // it saw the step at write time — so both the pre-known and
        // the raced terminal case land here, in the PUT's 409 shape.
        Err(crate::port::JobsError::TerminalStep { status, .. }) => {
            // THE IDEMPOTENT RE-SEND (e39a9d2a). A patch that would
            // leave the terminal row exactly as it is changes nothing,
            // and is answered as the no-op it is — the PUT's freeze has
            // the same carve-out, and the writers moved from that PUT
            // onto this door (the gate verdict, auto-park, boss park,
            // prove, design) re-send on a redelivery or a retry. Judged
            // against a FRESH read, not `old`: in the raced case the
            // step went terminal after `old` was taken, and what the
            // patch must match is the row as it now stands.
            if let Ok(Some(now)) = state.jobs.get_step(&step_id).await
                && crate::step_metadata_write::patch_is_noop(&now.metadata, &patch)
            {
                return StatusCode::NO_CONTENT.into_response();
            }
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": "step is terminal — these fields are immutable",
                    "step_id": step_id.to_string(),
                    "step_status": status,
                    "refused_fields": ["metadata"],
                    "hint": crate::corrections::TERMINAL_STEP_HINT,
                })),
            )
                .into_response();
        }
        Err(crate::port::JobsError::StepNotFound(_)) => {
            return (StatusCode::NOT_FOUND, "step not found").into_response();
        }
        Err(crate::port::JobsError::StepChanged { .. }) => {
            let mut body = serde_json::json!({
                "error":crate::step_metadata_write::STEP_CHANGED_ERROR,"code":crate::step_metadata_write::STEP_CHANGED_CODE
            });
            if let Some(read) = context_version {
                body["expected_step_version"] =
                    serde_json::Value::String(read.scoped_token(&job_id, &step_id));
            }
            return (StatusCode::CONFLICT, Json(body)).into_response();
        }
        Err(crate::port::JobsError::SignerWriteRefused { reason }) => {
            return (StatusCode::CONFLICT, reason).into_response();
        }
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };

    // Same wake as the job metadata patch: a step-metadata write can
    // flip a metadata-gated `ready_when` (`steps.<slug>.metadata.<field>`
    // is in the predicate language — the backlog-item disposition
    // terminals are built on it). Without this, a fact recorded
    // through the merge would sit invisible to readiness until some
    // unrelated status write happened by. Closed/cancelled Jobs stay
    // untouched.
    if let Some(job) = &parent_job
        && job.status == JobStatus::Open
    {
        reevaluate_and_persist(&state, job, &actor).await;
    }

    let staged = stamp.event(
        events::STEP_UPDATED,
        crate::events::step_state_payload(&written),
    );
    super::jobs::with_size_warning(StatusCode::NO_CONTENT.into_response(), &staged)
}

/// `POST /api/jobs/{id}/steps/{step_id}/corrections` — append a
/// correction beside a completed or skipped step (design 4105b020,
/// backlog 56727f95). The ONLY writer of the job's reserved
/// `corrections` list; the rules are `crate::corrections`'.
///
/// Body: `{field, reads, should_read, why}`, or `{withdraws, why}` to
/// withdraw an earlier entry of this step by appending. 201 with
/// `{index, correction}`. Refuses: an open step (409 — it is still
/// editable), and with 422 a missing key, a `field` the step does not
/// hold, a `reads` excerpt not in that field's stored text, and a
/// withdrawal that names no live entry of this step; and with 403 a
/// correction of a field the step's `written_by` reserves, from any
/// other automation or agent session (backlog 8839d18e). The step itself
/// and every event it produced are untouched; the entry is signed with
/// the caller and stamped with the write's time.
///
/// Policy: the job metadata merge's gate — `(Update, job)` plus the
/// scope check — because the write lands in the job's metadata.
pub(super) async fn post_step_correction<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path((id, step_id_str)): Path<(String, String)>,
    CurrentUser(user): CurrentUser,
    Json(req): Json<crate::corrections::CorrectionRequest>,
) -> Response {
    let job_id = match super::jobs::resolve_path_job_id(&state, &id).await {
        Ok(job_id) => job_id,
        Err(refusal) => return refusal,
    };
    let step_id = match parse_step_id(&step_id_str) {
        Some(id) => id,
        None => return (StatusCode::BAD_REQUEST, "invalid step id").into_response(),
    };
    let job = match state.jobs.get_job(&job_id).await {
        Ok(Some(j)) => j,
        Ok(None) => return (StatusCode::NOT_FOUND, "job not found").into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let scope = match state.policy.ask(&user, controls::UPDATE_JOB).await {
        Ok(Decision::Deny { reason }) => return (StatusCode::FORBIDDEN, reason).into_response(),
        Ok(Decision::Allow { scope }) => scope,
        Err(e) => {
            return e.into_response();
        }
    };
    if !scope_matches(&user, &scope, &job) {
        return (StatusCode::FORBIDDEN, "job is outside your scope").into_response();
    }
    let step = match state.jobs.get_step(&step_id).await {
        Ok(Some(s)) => s,
        Ok(None) => return (StatusCode::NOT_FOUND, "step not found").into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    // Same containment rule as the claim and merge routes.
    if step.job_id != job_id {
        return (StatusCode::NOT_FOUND, "step not on this job").into_response();
    }
    // A CORRECTION IS A SECOND COPY OF WHAT IT QUOTES (backlog e9e1bdcb):
    // for a field that never holds a credential value, none is appended
    // that carries one, or beside a value already there.
    if let Some(field) = req.field.as_deref() {
        let texts: Vec<&str> = [&req.reads, &req.should_read, &req.why]
            .into_iter()
            .filter_map(|text| text.as_deref())
            .collect();
        let refused =
            state
                .step_registry
                .refused_correction(&step.kind, field, &step.metadata, &texts);
        if let Some(refusal) = refuse_values(refused.into_iter().collect()) {
            return refusal;
        }
    }
    // THE RESERVATION OUTLIVES THE STEP'S CLOSE (backlog 8839d18e). The
    // merge door refuses a declared field from another automation or
    // agent session only while the step is open, and this door opens
    // only once it is closed, so a field reserved to the broker's rule
    // (the deposit-key `public_key`) took a second, unreserved voice
    // beside it. The same signer and the same rule as the merge door; a
    // withdrawal is judged by the field of the entry it withdraws, and an
    // index naming no entry falls through to `entry_for`'s own 422.
    // `field_writer` declarations are not consulted here: that guard
    // believes only a server-resolved credential, which this route is
    // not handed.
    if let Some(writer) = crate::written_by::declared(&step.metadata) {
        let field = match req.withdraws {
            Some(index) => crate::corrections::list(&job.metadata)
                .get(index)
                .and_then(|entry| entry.get("field"))
                .and_then(serde_json::Value::as_str),
            None => req.field.as_deref(),
        };
        let refused =
            crate::written_by::refused_correction(&step.metadata, &step.fields, field, &user.id);
        if !refused.is_empty() {
            return (
                StatusCode::FORBIDDEN,
                Json(crate::written_by::refusal_body(
                    &step_id.to_string(),
                    &step.title,
                    &format!("POST /api/jobs/{job_id}/steps/{step_id}/corrections"),
                    &user.id,
                    writer,
                    &refused,
                )),
            )
                .into_response();
        }
    }

    let actor = user
        .ambient_actor()
        .unwrap_or_else(|| boss_core::actor::ActorId::Automation("platform".into()));
    let stamp = state
        .publisher
        .stamp_with_actor(actor.clone())
        .await
        .with_partition(job.partition);
    let step_id_text = step_id.to_string();
    let entry = match crate::corrections::entry_for(
        crate::corrections::Target {
            step_id: &step_id_text,
            terminal: matches!(step.status, StepStatus::Completed | StepStatus::Skipped),
            status: status_word(step.status),
            metadata: &step.metadata,
        },
        crate::corrections::list(&job.metadata),
        &req,
        &actor.to_string(),
        &stamp.timestamp.to_rfc3339(),
    ) {
        Ok(entry) => entry,
        Err(refusal) => {
            let code = if refusal.is_conflict() {
                StatusCode::CONFLICT
            } else {
                StatusCode::UNPROCESSABLE_ENTITY
            };
            return (
                code,
                Json(serde_json::json!({
                    "error": refusal.message(),
                    "step_id": step_id_text,
                    "step_status": status_word(step.status),
                })),
            )
                .into_response();
        }
    };

    match state
        .jobs
        .append_step_correction_at(&job_id, &entry, &stamp)
        .await
    {
        Ok((_, index)) => (
            StatusCode::CREATED,
            Json(serde_json::json!({ "index": index, "correction": entry })),
        )
            .into_response(),
        Err(crate::port::JobsError::NotFound(_)) => {
            (StatusCode::NOT_FOUND, "job not found").into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

#[derive(Deserialize)]
pub(super) struct SignOffBody {
    /// Which required role this stamp satisfies.
    role: String,
}

/// POST /api/jobs/{id}/steps/{step_id}/sign-offs — stamp a step in
/// its current shape. Policy decides who may sign via
/// the role-scoped resource `step-signoff:<role>`.
/// Idempotent per (role, current shape): re-stamping unchanged
/// content returns the step unchanged.
/// `POST /api/jobs/{id}/steps/{step_id}/claim` — the claim hop
/// (queue-visibility Q2, in the decision record). Ready→Active as a compare-and-set owned by
/// the adapter: exactly one claimant wins; the loser gets 409 with
/// the holder. Idempotent for the holder. The generic PUT keeps its
/// PATCH semantics and never adjudicates claims.
#[derive(Deserialize, Default)]
pub(super) struct ClaimQuery {
    /// The station the claimant is pulling FROM. A packet has no
    /// single derivable station — membership is a predicate, and
    /// several stations can hold the same packet — so the capability
    /// gate (station registry Q3, docs/architecture-decisions.md: enforced at the claim CAS) applies to
    /// the station the claim names, not to some inferred one. Claims
    /// without a station keep today's behavior: the CAS plus the
    /// policy check above, no station capability consulted.
    station: Option<String>,
    /// The holder a claim installs when it is not the caller (design
    /// 611fbffd, Q1 answered 2026-09-26). Only the executor the step's
    /// own audience names, or a holder of the `step-assign` authority,
    /// may name someone else; the event is signed by the caller and the
    /// assignment marker records both. Absent, blank, or the caller's
    /// own id: an ordinary claim for oneself.
    claimed_for: Option<String>,
    /// An explicit recovery choice on a named claim (design 11c82c25).
    /// Omission leaves existing clients on the legacy route during rollout.
    recovery_intent: Option<String>,
}

impl ClaimQuery {
    pub(super) fn from_station(station: String) -> Self {
        Self {
            station: Some(station),
            claimed_for: None,
            recovery_intent: None,
        }
    }
}

pub(super) async fn claim_step<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: State<Arc<JobsApiState<R, B>>>,
    path: Path<(String, String)>,
    user: CurrentUser,
    caller: Option<axum::Extension<crate::field_writer::CredentialedCaller>>,
    query: axum::extract::Query<ClaimQuery>,
) -> Response {
    claim_step_with_selection(state, path, user, caller, query, None).await
}

/// An authenticated self-claim with a deliberate resume choice (11c82c25).
/// The route binds the choice before the existing claim door judges policy,
/// the recovery window, and the transaction. No query can change the choice
/// or name a different claimant.
pub(super) async fn claim_step_resuming_recovery<
    R: JobsRepository + 'static,
    B: EventBus + 'static,
>(
    state: State<Arc<JobsApiState<R, B>>>,
    path: Path<(String, String)>,
    user: CurrentUser,
    caller: Option<axum::Extension<crate::field_writer::CredentialedCaller>>,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
) -> Response {
    if query.is_some() {
        return (
            StatusCode::BAD_REQUEST,
            "explicit recovery resumption takes no query parameters",
        )
            .into_response();
    }
    let query = ClaimQuery {
        recovery_intent: Some(crate::recovery_hold::RESUME_RECOVERY_WIRE.to_owned()),
        ..ClaimQuery::default()
    };
    claim_step_with_selection(state, path, user, caller, axum::extract::Query(query), None).await
}

/// The tree station `step`'s claim stands at, for the claim fact to
/// record: [`crate::station_tree::claim_station`] over the authored rows
/// (the projected ones stand outside the tree), the step resolved as the
/// queue reads it, and the protocol version the packet is pinned to (D1
/// of design 305cf4ce, backlog 5662d4b6). It replaced the generated
/// station the step was queued at (backlog 2682c418), which recorded
/// `a.<role>.<model>` and `q.<role>.<kind>` names the tree retires.
///
/// `Ok(None)` is a registry that holds no tree (no single root): there is
/// no station to stand at and no line to misplace a claim on, and the
/// adapters judge it on its pools' capacity alone. An `Err` says why no
/// station was resolved, with the status a refusal answers: 503 for a
/// registry that is not wired or could not be read, 409 for a tree that
/// holds no station for this step. The door decides what that costs
/// (review 87c07f9c B1, item bf2310ed): a step with no resource bill is
/// claimed recording no station — which the claims console names
/// `not-recorded` — while a billed one is REFUSED, because the adapters
/// judge its admission on the recorded station's line, and a claim
/// recording none was judged at the root and placed off its line.
pub(super) async fn tree_station<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    job: Option<&Job>,
    step: &Step,
    active: Option<&crate::registry::WorkflowSpec>,
    pinned: Option<&crate::registry::WorkflowSpec>,
) -> Result<Option<serde_json::Value>, (StatusCode, String)> {
    let Some(registry) = &state.stations else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "the station registry is not configured".into(),
        ));
    };
    let Some(job) = job else {
        return Err((
            StatusCode::CONFLICT,
            "the step's packet could not be read".into(),
        ));
    };
    let stations = registry.list_active().await.map_err(|e| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("the station registry could not be read: {e}"),
        )
    })?;
    if crate::station_tree::line_of(&stations, None).is_empty() {
        return Ok(None);
    }
    let resolution = crate::station_tree::resolve_claim_station(
        &stations,
        pinned,
        job,
        &crate::agent_spec::resolved(step, active),
    )
    .ok_or_else(|| {
        (
            StatusCode::CONFLICT,
            "no station of the tree holds this step: its `at` names none, or its protocol's \
             owner queues it at none"
                .to_string(),
        )
    })?;
    let mut fact = serde_json::json!({
        events::CLAIM_STATION_KEY: resolution.station.name,
        events::CLAIM_STATION_ID_KEY: resolution.station.id,
        events::STATION_RESOLUTION_KEY: resolution.method,
    });
    if let Some(reason) = resolution.reason {
        fact[events::STATION_RESOLUTION_REASON_KEY] = serde_json::json!(reason);
    }
    Ok(Some(fact))
}

/// The refusal of a billed claim whose claim station was not resolved
/// (review 87c07f9c B1): its resources have no line to be judged on, and
/// the root is not a stand-in for one.
fn unresolved_claim_station(
    step_id: &boss_core::job::StepId,
    status: StatusCode,
    why: &str,
) -> Response {
    (
        status,
        format!(
            "the claim station of step {step_id} could not be resolved, so its resources have no \
             line to be judged on and it is not claimed: {why}"
        ),
    )
        .into_response()
}

/// One attributed claim fact, not a writable metadata shortcut. The adapter
/// compares the original acquisition/generation and current holder atomically.
pub(super) async fn bind_step_resource_identity<
    R: JobsRepository + 'static,
    B: EventBus + 'static,
>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path((id, step_id)): Path<(String, String)>,
    CurrentUser(mut user): CurrentUser,
    caller: Option<axum::Extension<crate::field_writer::CredentialedCaller>>,
    Json(binding): Json<crate::resource_leases::IdentityBinding>,
) -> Response {
    let Some(step_id) = parse_step_id(&step_id) else {
        return (StatusCode::BAD_REQUEST, "invalid packet/step identity").into_response();
    };
    let job_id = match super::jobs::resolve_path_job_id(&state, &id).await {
        Ok(job_id) => job_id,
        Err(refusal) => return refusal,
    };
    let scope = match state.policy.ask(&user, controls::UPDATE_STEP).await {
        Ok(Decision::Allow { scope }) => scope,
        Ok(Decision::Deny { reason }) => return (StatusCode::FORBIDDEN, reason).into_response(),
        Err(e) => return e.into_response(),
    };
    let job = match state.jobs.get_job(&job_id).await {
        Ok(Some(j)) => j,
        Ok(None) => return step_not_found(),
        Err(e) => return (StatusCode::SERVICE_UNAVAILABLE, e.to_string()).into_response(),
    };
    let step = match state.jobs.get_step(&step_id).await {
        Ok(Some(s)) if s.job_id == job_id => s,
        Ok(_) => return step_not_found(),
        Err(e) => return (StatusCode::SERVICE_UNAVAILABLE, e.to_string()).into_response(),
    };
    if !step_writable_reported(&state, &user, &scope, Some(&job), &step) {
        return step_not_found();
    }
    match crate::credential_executor::judge(
        &step.metadata,
        caller.as_ref().map(|axum::Extension(c)| c),
        job.metadata
            .get(crate::field_writer::HOST_KEY)
            .and_then(|v| v.as_str()),
    ) {
        Ok(Some(executor)) => user.id = executor.actor_id.clone(),
        Ok(None) => (),
        Err(why) => {
            return (
                StatusCode::CONFLICT,
                Json(crate::credential_executor::refusal(
                    &step.metadata,
                    &user.id,
                    &why,
                )),
            )
                .into_response();
        }
    }
    let Some(actor) = user.ambient_actor() else {
        return (StatusCode::FORBIDDEN, "authenticated actor required").into_response();
    };
    let stamp = state
        .publisher
        .stamp_with_actor(actor)
        .await
        .with_partition(job.partition);
    match state
        .jobs
        .bind_resource_identity_at(&step_id, &user.id, &binding, &stamp)
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(crate::port::JobsError::ResourceRefused(reason)) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error":reason.reason})),
        )
            .into_response(),
        Err(e) => (StatusCode::SERVICE_UNAVAILABLE, e.to_string()).into_response(),
    }
}

/// Read the reviewer from the verdict, with the return note as its edge.
/// The note can outlive its car or held head: historical returns cannot
/// prevent a fresh piece of the same backlog item from being claimed.
pub(super) async fn changes_repair_reviewers<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    item: &Job,
    step: &Step,
) -> anyhow::Result<Vec<String>> {
    use crate::{car, car_release, changes_alarm_retirement};
    use anyhow::Context as _;

    let Some(note) = step
        .metadata
        .get(crate::station_queue::RETURNED_FOR_CHANGES)
        .filter(|note| !note.is_null())
        .filter(|_| {
            item.kind == "backlog-item" && step.spec_slug.as_deref() == Some(car::BUILD_SLUG)
        })
    else {
        return Ok(Vec::new());
    };
    let car_id = note["car"]
        .as_str()
        .and_then(parse_job_id)
        .context("the return names no car id")?;
    let car_job = state
        .jobs
        .get_job(&car_id)
        .await?
        .context("the return's car was not found")?;
    let item_id = item.id.to_string();
    let named_item = [car::BACKLOG_ITEM, car::PARTIAL_ITEM]
        .into_iter()
        .filter_map(|key| car_job.metadata[key].as_str())
        .find(|id| !id.is_empty());
    anyhow::ensure!(
        car_job.kind == crate::regions::CAR_KIND && named_item == Some(item_id.as_str()),
        "the return's car does not answer this item"
    );
    if car_job.status != boss_core::job::JobStatus::Open {
        return Ok(Vec::new());
    }
    let car = super::release::packet_value(state, car_job)
        .await
        .map_err(anyhow::Error::msg)?;
    let head = note["head"]
        .as_str()
        .filter(|head| !head.is_empty())
        .context("the return names no reviewed head")?;
    if car::is_landed(&car)
        || car::released_review(&car).is_some()
        || matches!(car::repair_head(&car), car::RepairHead::Held(current) if current != head)
    {
        return Ok(Vec::new());
    }
    let run_id = note["review"]
        .as_str()
        .and_then(parse_job_id)
        .context("the return names no review run id")?;
    let run = state
        .jobs
        .get_job(&run_id)
        .await?
        .context("the return's review run was not found")?;
    let run = serde_json::to_value(run)?;
    let changes = changes_alarm_retirement::changes_of(&run)
        .context("the review run records no CHANGES verdict")?;
    anyhow::ensure!(
        changes.car == car_id.to_string() && changes.head == head,
        "the verdict did not judge the return's car and head"
    );
    let reviewers = car_release::review_run_actors(&run);
    anyhow::ensure!(!reviewers.is_empty(), "the verdict names no reviewer");
    Ok(reviewers.into_iter().map(str::to_owned).collect())
}

pub(super) async fn claim_step_with_selection<
    R: JobsRepository + 'static,
    B: EventBus + 'static,
>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path((id, step_id_str)): Path<(String, String)>,
    CurrentUser(user): CurrentUser,
    caller: Option<axum::Extension<crate::field_writer::CredentialedCaller>>,
    axum::extract::Query(q): axum::extract::Query<ClaimQuery>,
    mut selection: Option<crate::station_claim::SelectionContext>,
) -> Response {
    let job_id = match super::jobs::resolve_path_job_id(&state, &id).await {
        Ok(job_id) => job_id,
        Err(refusal) => return refusal,
    };
    let step_id = match parse_step_id(&step_id_str) {
        Some(id) => id,
        None => return (StatusCode::BAD_REQUEST, "invalid step id").into_response(),
    };
    let mut native = selection
        .as_ref()
        .and_then(|context| context.native_authority.clone());
    let admitted_ingress = native
        .as_ref()
        .map(|observation| observation.ingress.clone());
    let preparation = admitted_ingress.as_ref();
    use super::stations::prepare_selection;
    let update = match native.as_ref() {
        Some(observation) => Ok(observation.policy_decision(
            controls::UPDATE_STEP.action(),
            &controls::UPDATE_STEP.resource(),
        )),
        None => state.policy.ask(&user, controls::UPDATE_STEP).await,
    };
    let scope = match update {
        Ok(Decision::Deny { reason }) => {
            return (StatusCode::FORBIDDEN, reason).into_response();
        }
        Ok(Decision::Allow { scope }) => scope,
        Err(e) => {
            return e.into_response();
        }
    };
    if let Some(context) = selection.as_mut()
        && context.native_authority.is_none()
        && let (Some(workflows), Some(stations)) = (&state.kind_registry, &state.stations)
    {
        context.definition_fence = Some(std::sync::Arc::new(
            crate::station_claim::RegistrySelectionFence {
                workflows: workflows.clone(),
                stations: stations.clone(),
                policy: match context.prepared_policy.as_ref() {
                    Some(observation)
                        if observation.matches_preflight(
                            &state.policy,
                            &user,
                            &Decision::Allow {
                                scope: scope.clone(),
                            },
                            context.request_id,
                        ) =>
                    {
                        observation.clone()
                    }
                    _ => {
                        return (
                            StatusCode::CONFLICT,
                            "prepared native policy owner or decision unavailable",
                        )
                            .into_response();
                    }
                },
            },
        ));
    }
    let old = match prepare_selection!(preparation, state.jobs.get_step(&step_id)) {
        Ok(Some(s)) => s,
        Ok(None) => return (StatusCode::NOT_FOUND, "step not found").into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    if old.job_id != job_id {
        return (StatusCode::NOT_FOUND, "step not on this job").into_response();
    }

    // WHO WILL HOLD IT (design 611fbffd, Q1 answered 2026-09-26). The
    // claimant, unless the claim names someone else — which only the
    // executor the step's own audience declares (the automation a
    // Workflow row names, e.g. `automation:boss-step`) or a holder of
    // the `step-assign` authority (platform-admin today) may do. The
    // step PUT still installs a holder on a Ready step; this door is
    // where that act is judged and recorded, so it is the one the
    // surfaces' Start is moving to.
    //
    // The parent packet is read here, before the rule: the executor is
    // the one its PINNED protocol declares. It also gives the claim's
    // events their admission-fixed partition and the assignment marker
    // its Subject identity.
    //
    // AND IT DECIDES WHETHER THE CLAIM MAY BE MADE AT ALL (backlog
    // 0a8a2463): the packet is inside the scope the `(Update, step)`
    // grant carries, or the step is already the caller's own work — the
    // PUT's rule. A claim is the write that makes a step the caller's,
    // and a step that is the caller's opens its packet, so without this a
    // `self`-scoped caller read any packet whose ids it knew. So a read
    // that fails is refused (5186c5e1), no longer read as "no packet".
    let parent_job = match prepare_selection!(preparation, state.jobs.get_job(&job_id)) {
        Ok(job) => job,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("reading packet {job_id} failed, so its step is not claimed: {e}"),
            )
                .into_response();
        }
    };
    if !step_writable_reported(&state, &user, &scope, parent_job.as_ref(), &old) {
        return step_not_found();
    }
    let executor = match crate::credential_executor::judge(
        &old.metadata,
        caller.as_ref().map(|axum::Extension(c)| c),
        parent_job
            .as_ref()
            .and_then(|j| j.metadata.get(crate::field_writer::HOST_KEY))
            .and_then(|h| h.as_str()),
    ) {
        Ok(c) => c,
        Err(why) => {
            return (
                StatusCode::CONFLICT,
                Json(crate::credential_executor::refusal(
                    &old.metadata,
                    &user.id,
                    &why,
                )),
            )
                .into_response();
        }
    };
    let mut user = user;
    if let Some(c) = executor {
        if q.claimed_for
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty() && s != c.actor_id)
        {
            return (
                StatusCode::CONFLICT,
                Json(crate::credential_executor::refusal(
                    &old.metadata,
                    &user.id,
                    "a claim cannot substitute another actor for the authenticated executor",
                )),
            )
                .into_response();
        }
        user.id = c.actor_id.clone();
    }
    // THE PINNED PROTOCOL, READ ONCE PER CLAIM (T2c, backlog 4839d6a1):
    // the Workflow row at the version the packet is pinned to, or the one
    // its station frame is, for a step the frame admitted (71bfc9f7). Two
    // rules below read it — who may claim for someone else, and the kind of
    // executor the step names — and they read the same row. `None` is a
    // stack with no registry wired, or no packet: no protocol to read.
    let pinned = match (&state.kind_registry, &parent_job) {
        (Some(reg), Some(job)) => Some(
            prepare_selection!(
                preparation,
                crate::step_protocol::of_step(state.jobs.as_ref(), reg.as_ref(), job, &old)
            )
            .map(|protocol| protocol.spec)
            .map_err(crate::registry::WorkflowError::from),
        ),
        _ => None,
    };
    let mut nominee: Option<String> = None;
    // The holders an authorised claim for someone else may take a READY
    // step from (backlog 5d1c0b7a): materialisation hands every
    // `individual`-audience step to its declared executor, so without
    // this the executor's claim-for met its own hold and 409'd on every
    // real step. Empty for a claim for oneself.
    let mut displaceable: Vec<String> = Vec::new();
    // The one holder in `displaceable`, when the claim takes the step
    // from someone: what the claim-for marker names (backlog ce8b7d66).
    let mut displaced: Option<String> = None;
    // RESOLVED BEFORE IT IS JUDGED (backlog 5d1c0b7a): `nominee` sees
    // only the raw spelling, so a caller naming its own login was judged
    // a claim for someone else. The resolution's refusal is held until
    // the rule has admitted the caller, so a caller the rule refuses is
    // told 403 and learns nothing about who the registries know.
    let resolved = match crate::active_holder::nominee(q.claimed_for.as_deref(), &user.id) {
        Some(named) => Some((
            named,
            prepare_selection!(preparation, resolve_nominee(&state, named)),
        )),
        None => None,
    };
    if let Some((named, resolved)) =
        resolved.filter(|(_, r)| !matches!(r, Ok(id) if *id == user.id))
    {
        // A claim for someone else MAY name its station (D1 of design
        // 305cf4ce, backlog 5662d4b6): the station gate below judges the
        // NOMINEE there — its queue, its roles — not the caller. It was
        // refused 422 here until then, so no such claim could say where
        // its work was taken from.
        //
        // THE PROTOCOL DECLARES THE EXECUTOR, NOT THE STEP'S METADATA
        // (the adversarial review of this car, 2026-09-26): the Workflow
        // row at the version the packet is pinned to, the step by its
        // `spec_slug`. A registry, packet or version that cannot answer
        // declares no one, and the rule falls to `step-assign` — no
        // evidence is not a pass.
        let declared = pinned
            .as_ref()
            .and_then(|read| read.as_ref().ok())
            .and_then(|row| crate::active_holder::declared_executor(row, old.spec_slug.as_deref()));
        let is_executor = declared.as_deref() == Some(user.id.as_str());
        if !is_executor {
            match state.policy.ask(&user, controls::UPDATE_STEP_ASSIGN).await {
                Ok(Decision::Deny { .. }) => {
                    return (
                        StatusCode::FORBIDDEN,
                        Json(crate::active_holder::claim_for_refusal_body(
                            &step_id.to_string(),
                            &user.id,
                            named,
                        )),
                    )
                        .into_response();
                }
                Ok(_) => {}
                Err(e) => return e.into_response(),
            }
        }
        // ONE SPELLING, AND SOMEONE REAL (the review of this car, S2):
        // the nominee is resolved to the id the registries know BEFORE
        // anything is reserved or recorded, so the hold, the event and
        // the marker name the holder the CAS stores. An agent's login
        // named here was stored as the login while the PG CAS rewrites a
        // stored alias to the registered id only for its own claimant.
        match resolved {
            Ok(id) => nominee = Some(id),
            Err(refused) => return refused,
        }
        // Authorised: the step's declared executor and the caller are
        // the holders this claim may take a Ready step from — no one
        // else's hold is displaced, and no active step is.
        //
        // THE CALLER IN EVERY SPELLING (backlog ce8b7d66, S4 of the
        // review of car 5d1c0b7a): a step nominated before the lane
        // resolved aliases holds the caller's LOGIN, and both CASes
        // compare this list by exact spelling, so the caller's own hold
        // was refused as "held by someone else". The agents registry
        // names its logins. A registry that cannot answer lists the id
        // alone — the claim is then judged as it was before this line,
        // never wider.
        //
        // AND THE CALLER'S REGISTERED ID WHEN IT SIGNS AS A LOGIN (backlog
        // 5487223c, part 3): the row was found by id alone, so a
        // coordinator signing as `claude@algedonic.dev` got no row, and a
        // step nominated to `agent-claude` — the id a nomination stores —
        // was refused as held by someone else when the launch claimed it
        // for the harness. The row the login names is the caller's own,
        // in its other spelling.
        let caller_logins = match state.agent_budget.as_ref() {
            Some(door) => match prepare_selection!(preparation, door.caller_row(&user.id)) {
                Ok(row) => row
                    .map(|r| std::iter::once(r.id).chain(r.aliases).collect())
                    .unwrap_or_default(),
                Err(e) => {
                    tracing::warn!(
                        actor = %user.id,
                        "agents registry could not name the caller's logins; the claim may \
                         displace its id alone: {e}"
                    );
                    Vec::new()
                }
            },
            None => Vec::new(),
        };
        let authorised: Vec<String> = declared
            .into_iter()
            .chain([user.id.clone()])
            .chain(caller_logins)
            .collect();
        // THE ONE HOLDER IT TAKES, NAMED (S3 of that review): the list
        // the CAS may displace is narrowed to the holder this claim READ,
        // when that holder is one it may take the step from — so the CAS
        // can end no other hold than the one the marker below names.
        displaced = old
            .assignee_id
            .clone()
            .filter(|h| authorised.contains(h) && nominee.as_deref() != Some(h.as_str()));
        displaceable = displaced.iter().cloned().collect();
    }
    let nominee = nominee.as_deref();
    let holder: String = nominee.unwrap_or(user.id.as_str()).to_string();

    // A HUMAN-ONLY STEP REFUSES A NON-HUMAN HOLDER (c17871fe) — the
    // same rule the PUT enforces, at the other door an actor takes a
    // step through. Judged on who will HOLD the step: the claimant, or
    // the one it is claimed for. Before the station gate and the CAS: a
    // claim that is not allowed must not enter the race.
    if crate::human_only::declared(&old.metadata)
        && let Err(why) = prepare_selection!(
            preparation,
            crate::human_only::person_check(state.roster.as_deref(), &holder)
        )
    {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(crate::human_only::refusal_body(
                &step_id.to_string(),
                &old.title,
                old.metadata.get("authority_role").and_then(|v| v.as_str()),
                &holder,
                &why,
            )),
        )
            .into_response();
    }

    let actor = user
        .ambient_actor()
        .unwrap_or_else(|| boss_core::actor::ActorId::Automation("platform".into()));

    // The step's agent block as every gate below reads it: the packet's
    // own projection, else its kind's ACTIVE row (backlog 51aef4dd) —
    // the resolution the station queue made, so the door an agent
    // claims through agrees with the queue it read. Read only when the
    // step carries no projection; best-effort, since a registry that
    // cannot answer leaves the step as recorded, which is how every
    // claim was judged before. `old` itself stays as recorded: it is
    // what the CAS writes back, and the resolution is never written.
    let active_row = match (&state.kind_registry, &parent_job) {
        (Some(reg), Some(job)) if crate::agent_spec::projected(&old.metadata).is_none() => {
            prepare_selection!(preparation, reg.get_active(&job.kind)).ok()
        }
        _ => None,
    };
    let resolved = crate::agent_spec::resolved(&old, active_row.as_ref());

    // The holder's agents row, read once for the two gates below: the
    // station's model capability and the budget reservation. The holder
    // is the claimant unless the claim names someone else — whose run
    // it then is, and whose budget and concurrency it spends. `None` is
    // a person or an unregistered login — neither gate applies — and a
    // registry that cannot answer is a 500, not a silent pass (no
    // evidence is not a pass).
    //
    // BY ID OR ALIAS, AS THE NATIVE ARM ALREADY READ IT (backlog
    // 43ca3b3a). The ordinary arm read by id alone, trusting the
    // binary's login door to have rewritten an alias in the header
    // first — so a router served without that layer held a robot's
    // login as "a person", and the claim fact recorded `person` for it.
    // A holder is the claimant (a caller's spelling) or a nominee
    // already resolved to its registered id, so the caller's lookup is
    // the right one for both; still one read of the registry.
    let agent_row = if let Some(observation) = &native {
        observation
            .agents
            .iter()
            .find(|row| row.id == holder || row.aliases.iter().any(|alias| alias == &holder))
            .cloned()
    } else {
        match state.agent_budget.as_ref() {
            Some(door) => match prepare_selection!(preparation, door.caller_row(&holder)) {
                Ok(row) => row,
                Err(e) => {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("agents registry could not answer for {holder}: {e}"),
                    )
                        .into_response();
                }
            },
            None => None,
        }
    };

    if let (Some(context), Some(door)) = (selection.as_mut(), state.agent_budget.as_ref()) {
        context.actor_observation = Some(crate::station_claim::ActorSelectionObservation {
            owner: door.agents.clone(),
            holder: holder.clone(),
            row: agent_row.clone(),
            requested_user: match serde_json::to_value(&user) {
                Ok(value) => value,
                Err(_) => {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "selection actor observation serialization failed",
                    )
                        .into_response();
                }
            },
        });
    }

    // Station capability gate (station registry Q3, docs/architecture-decisions.md): when the claim names
    // the station it pulls from, the packet must actually be a
    // member of that station's queue, and the station's capability
    // (Class-registry role vocabulary) must admit the claimant — or,
    // for a claim made for someone else, the NOMINEE, who is the one
    // that will hold the step (D1 of design 305cf4ce, backlog 5662d4b6).
    // Checked BEFORE the CAS so a gated claim never decides the
    // race it wasn't allowed to enter.
    if let Some(station_name) = q.station.as_deref() {
        let Some(reg) = &state.stations else {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                "station registry not configured",
            )
                .into_response();
        };
        // Authored row first, then the projection — the SAME resolver
        // the queue read uses (923b6571). A derived station was 404
        // here and a queue there, so every `(role, model)` agent inbox
        // rendered and could not be claimed from.
        let row = match prepare_selection!(
            preparation,
            super::stations::station_by_name(&state, reg, station_name)
        ) {
            Ok(s) => s,
            Err(r) => return r,
        };
        // Same binding as the queue read: "is this packet at MY
        // station" is the question a per-actor station asks, and an
        // unbindable placeholder means the claimant has no queue here
        // — so the packet is not at it. For a claim made for someone
        // else, the station is asked of the nominee: its queue, not the
        // caller's.
        let bound = row.bind_self(nominee.or(self_id(&user)));
        if selection.as_ref().is_some_and(|context| {
            !bound.as_ref().is_some_and(|station| {
                crate::station_claim::same_definition(station, &context.station)
            })
        }) {
            return (
                StatusCode::CONFLICT,
                "station changed during claim validation",
            )
                .into_response();
        }
        let Some(job) = &parent_job else {
            return (StatusCode::NOT_FOUND, "job not found").into_response();
        };
        // The station's subtree, as the queue read draws it: a tree
        // station also holds the work ADDRESSED to it, which its
        // predicate need not match (backlog 1e7f5372).
        let inside =
            match prepare_selection!(preparation, super::stations::tree_addresses(reg, &row)) {
                Ok(inside) => inside,
                Err(r) => return r,
            };
        let needs_steps =
            inside.is_some() || bound.as_ref().is_some_and(|s| s.predicate.needs_steps());
        // A failed steps read is a 500 naming the packet, not an empty
        // list: empty cannot match a step clause, so the claim was
        // refused 409 "packet is not at this station" — a confident
        // wrong answer to a question the door never read (f6c97006).
        let steps = if needs_steps {
            let steps = match prepare_selection!(preparation, state.jobs.list_steps(&job_id)) {
                Ok(steps) => steps,
                Err(e) => return steps_unreadable(&job_id, &e),
            };
            crate::agent_spec::resolved_steps(&steps, active_row.as_ref())
        } else {
            Vec::new()
        };
        // THE QUEUE'S OWN MEMBERSHIP QUESTION, through the one function
        // the queue read asks (backlog 1e7f5372). Judged by the
        // predicate alone, a station refused a claim on a packet its
        // own queue listed — and the root, whose predicate matches
        // nothing, refused every claim that named it.
        let at = match &bound {
            Some(station) => {
                let mut placing = super::stations::Placing::default();
                match prepare_selection!(
                    preparation,
                    super::stations::at_station(
                        &state,
                        station,
                        inside.as_ref(),
                        job,
                        &steps,
                        &mut placing,
                    )
                ) {
                    Ok(at) => at,
                    Err(r) => return r,
                }
            }
            None => false,
        };
        if !at {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": "packet is not at this station",
                    "station": station_name,
                })),
            )
                .into_response();
        }
        // THE ROLE HALF, OVER BOTH VOCABULARIES (backlog 4b103f0f).
        // A station's `capability.roles` is whatever the step's role
        // selector spelled, and that is two vocabularies: a PLATFORM
        // role (`platform-admin`, which every named CLI caller asserts
        // about itself) or a Class code under `(employee, role)`
        // (`engineering-agent`, which the agents registry holds and
        // the dispatcher's roster nominates on). Judging only
        // `user.role` read one of them, so an agent routed here by the
        // role it HOLDS was refused by the role it ASSERTS — and the
        // registry's `role` was read by nothing at the claim although
        // the migration that added it says a role audience resolves to
        // its holders, agents included (20260918022311). Both
        // spellings, in the order they are decided: the request's
        // first, the row's second.
        //
        // A NOMINEE'S, NOT THE CALLER'S (D1 of design 305cf4ce): a claim
        // made for someone else is judged on the roles the registries
        // hold for the nominee, and the caller's asserted role plays no
        // part — so `held_roles` is the nominee's alone.
        let nominated: Option<Vec<String>> = match (nominee, &row.capability) {
            (Some(nominee), Some(capability)) => Some(
                match prepare_selection!(
                    preparation,
                    nominee_roles(&state, capability, nominee, agent_row.as_ref())
                ) {
                    Ok(roles) => roles,
                    Err(refused) => return refused,
                },
            ),
            _ => None,
        };
        let held_roles: Vec<&str> = match &nominated {
            Some(roles) => roles.iter().map(String::as_str).collect(),
            None => std::iter::once(user.role.as_str())
                .chain(agent_row.as_ref().and_then(|a| a.role.as_deref()))
                .collect(),
        };
        let role_admitted = row.capability.as_ref().is_none_or(|capability| {
            let original = capability.admits_roles(&held_roles);
            // The role-guard reporter compares the CALLER's role
            // spellings; a nominee's verdict is no reading of those.
            if nominated.is_some() {
                return original;
            }
            state.role_guards.as_ref().map_or(original, |reporter| {
                reporter.observe_captured(
                    "station-claim-capability",
                    "admission",
                    &user,
                    original,
                    |candidate| {
                        let candidate_roles: Vec<&str> = std::iter::once(candidate.role.as_str())
                            .chain(agent_row.as_ref().and_then(|agent| agent.role.as_deref()))
                            .collect();
                        Some(capability.admits_roles(&candidate_roles))
                    },
                )
            })
        });
        if let Some(capability) = &row.capability
            && !role_admitted
        {
            let mut body = serde_json::json!({
                "error": "role not admitted by station capability",
                "station": station_name,
                "role": user.role,
                // Every spelling the door compared, not only the
                // asserted one: a verdict an operator has to go
                // re-derive is not a verdict.
                "actor_roles": held_roles,
                "allowed_roles": capability.roles,
            });
            // And whose roles they were, when not the caller's.
            if let (Some(nominee), Some(obj)) = (nominee, body.as_object_mut()) {
                obj.insert("claimed_for".into(), serde_json::json!(nominee));
            }
            return (StatusCode::FORBIDDEN, Json(body)).into_response();
        }
        // The MODEL half of the capability (c87fb59b car 3): a
        // `(role, model)` station admits an agent that runs one of its
        // models; a person runs none and is gated by the roles above.
        if let Some(capability) = &row.capability
            && !capability.models.is_empty()
        {
            let models: Vec<String> = agent_row.iter().map(|a| a.default_model.clone()).collect();
            if !capability.allows_model(&models) {
                return (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({
                        "error": "model not admitted by station capability",
                        "station": station_name,
                        // The holder whose models were read: the claimant,
                        // or the one it is claimed for.
                        "actor": holder,
                        "models": models,
                        "allowed_models": capability.models,
                    })),
                )
                    .into_response();
            }
        }
    }

    // THE STEP NAMES ITS EXECUTOR'S KIND (factory taxonomy T2c, backlog
    // 4839d6a1; item 0a78f8f8 decided 2026-11-03, "The eligibility
    // predicate"). A pinned spec whose `executor` is `role:`, `model:` or
    // `equipment:` admits only a HOLDER of that kind with that
    // capability; a step naming no kind — none, or a credential principal
    // the door above already judged — is untouched. Judged on the holder
    // (the claimant, or the one it is claimed for), by its CANONICAL id:
    // the agents row read above, by id or alias (43ca3b3a), so a robot
    // signing as its login is a robot here. After the station gate, so a
    // claim naming a station hears that station's verdict first; before
    // the authority check and the CAS, so an ineligible holder never
    // enters the race. A pinned row that cannot be read is refused, not
    // read as "names no kind" — no evidence is not a pass — while a
    // version the registry answers it does not hold declares nothing.
    let demand = match &pinned {
        None | Some(Err(crate::registry::WorkflowError::NotFound(_))) => None,
        Some(Ok(row)) => match crate::step_executor::demanded_by(row, old.spec_slug.as_deref()) {
            Ok(demand) => demand,
            Err(why) => {
                return (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({
                        "error": "the step's executor declaration is malformed, so it admits \
                                  no one",
                        "step_id": step_id.to_string(),
                        "reason": why,
                    })),
                )
                    .into_response();
            }
        },
        Some(Err(e)) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                format!(
                    "the protocol this packet is pinned to could not be read, so whether its \
                     step names an executor is unknown and the step is not claimed: {e}"
                ),
            )
                .into_response();
        }
    };
    if let Some(demand) = demand {
        let canonical = agent_row
            .as_ref()
            .map_or(holder.as_str(), |row| row.id.as_str());
        // The one predicate the release arm and the matchmaker ask too
        // (c17dec0f): the kind first, the capability read only for a
        // holder the kind admits.
        let verdict = match crate::step_executor::judge_holder(&demand, canonical) {
            Err(refused) => Err(refused),
            Ok(admitted) => {
                let found = match prepare_selection!(
                    preparation,
                    executor_capability(&state, &demand, canonical, agent_row.as_ref(), &step_id)
                ) {
                    Ok(found) => found,
                    Err(refused) => return refused,
                };
                admitted.judge(&found)
            }
        };
        if let Err(refused) = verdict {
            return (
                StatusCode::FORBIDDEN,
                Json(refused.refusal_body(&step_id.to_string(), &demand.declared(), canonical)),
            )
                .into_response();
        }
    }

    // THE BUILDER DOES NOT TAKE ITS OWN CAR'S REVIEW (backlog 2b927025,
    // design d32b58b7 step 3). Distinctness is judged HERE, at the one
    // door every claim passes, not by nominating someone else: measured
    // 2026-11-17, about 20 reviews were nominated by hand to keep a car's
    // builder off its review, and the station pull's filter that already
    // skipped such a step was never asked by a claim made outside it.
    // Judged on the HOLDER — the claimant, or the one it is claimed for —
    // in every spelling its agents row names, because `built_by` records
    // the login the builder signed with and a claim may carry the
    // registered id. The predicate is the pull's own
    // (`eligibility::review_refusal`), so the queue and the door cannot
    // disagree.
    //
    // THE LATEST EDITOR, NOT THE FIRST (backlog 74515a2c, design efb0e44d
    // car 1; David's decision 197882a9). The door reads the run the car's
    // `agent_run` names, the run of its last green: after a repair that is
    // the repairer, who is refused, while the original builder may review.
    // A car that records no editor at all fails closed. A run read that
    // fails refuses the claim rather than judge without it.
    if let Some(job) = &parent_job {
        let spellings: Vec<&str> = std::iter::once(holder.as_str())
            .chain(agent_row.iter().flat_map(|row| {
                std::iter::once(row.id.as_str()).chain(row.aliases.iter().map(String::as_str))
            }))
            .collect();
        // The recorded CHANGES return is a repair owed by someone other
        // than its reviewer (efe5454e). Use the actual claim holder, even
        // for claims placed for another actor, as for a car's release.
        let reviewers =
            match prepare_selection!(preparation, changes_repair_reviewers(&state, job, &old)) {
                Ok(reviewers) => reviewers,
                Err(error) => {
                    return (
                        StatusCode::CONFLICT,
                        format!("the CHANGES repair reviewer could not be verified: {error}"),
                    )
                        .into_response();
                }
            };
        if crate::eligibility::asked_for_this_repair(&reviewers, spellings.iter().copied()) {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({
                    "error": "the reviewer cannot take their own CHANGES repair",
                    "step_id": step_id.to_string(),
                    "holder": holder,
                })),
            )
                .into_response();
        }
        let run_agent = if crate::eligibility::is_review(&resolved) {
            match crate::eligibility::car_run(job).and_then(|id| uuid::Uuid::parse_str(id).ok()) {
                Some(run) => match prepare_selection!(
                    preparation,
                    state.jobs.get_job(&boss_core::job::JobId::from_uuid(run))
                ) {
                    Ok(found) => found.and_then(|run| {
                        run.metadata
                            .get("agent")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_owned)
                    }),
                    Err(e) => {
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            format!(
                                "reading run {run}, the car's latest green, failed, so its \
                                 review is not claimed: {e}"
                            ),
                        )
                            .into_response();
                    }
                },
                None => None,
            }
        } else {
            None
        };
        let refused = crate::eligibility::review_refusal(
            job,
            &resolved,
            crate::eligibility::RunFact::Read(run_agent.as_deref()),
            |id| spellings.contains(&id),
        );
        let built_by = job.metadata.get(crate::car::BUILT_BY).cloned();
        let body = match refused {
            None => None,
            Some(crate::eligibility::NotOffered::IsLatestEditor(editor)) => {
                Some(serde_json::json!({
                    "error": "the actor that built this car or last repaired it cannot claim \
                              its review",
                    "step_id": step_id.to_string(),
                    "holder": holder,
                    "built_by": built_by,
                    "latest_editor": editor.actor,
                    "latest_editor_from": editor.source.as_str(),
                    "rule": "a review needs a judgement independent of the car's latest \
                             editor (decision 197882a9); its earlier editors and any other \
                             seat the step admits may claim it",
                }))
            }
            Some(crate::eligibility::NotOffered::NoEditorRecorded) => Some(serde_json::json!({
                "error": "this car records no editor (no built_by and no readable run), so no \
                          seat may claim its review",
                "step_id": step_id.to_string(),
                "holder": holder,
                "rule": "a review is refused to every seat while the car's latest editor is \
                         unknown (design efb0e44d D2): record the car's builder first",
            })),
        };
        if let Some(body) = body {
            return (StatusCode::FORBIDDEN, Json(body)).into_response();
        }

        // NOT THE REVIEWER (backlog 74515a2c, design efb0e44d D2/D4): a
        // release step excludes every seat that judged RELEASE at the
        // held head. A failed or incomplete read cannot authorize a claim.
        if crate::eligibility::declares(&resolved, crate::eligibility::Predicate::NotTheReviewer) {
            let reviewers = match prepare_selection!(
                preparation,
                super::release::reviewers_for_release(&state, job)
            ) {
                Ok(reviewers) => reviewers,
                Err(e) => {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!(
                            "reading the car's release review history failed, so its release is \
                             not claimed: {e}"
                        ),
                    )
                        .into_response();
                }
            };
            if let Some(refused) =
                crate::eligibility::reviewer_refusal(&resolved, &reviewers, |id| {
                    spellings
                        .iter()
                        .any(|spelling| spelling.eq_ignore_ascii_case(id))
                })
            {
                let body = super::stations::reviewer_refusal_body(refused, &resolved, &holder);
                return (StatusCode::FORBIDDEN, Json(body)).into_response();
            }
        }
    }

    // A CLAIM FOR ONESELF NEEDS THE STEP'S AUTHORITY (backlog 0a8a2463).
    // The step's `authority_role` was read only into the human-only
    // refusal's words, never asked of the claimant, so anyone the
    // packet's scope admitted took any step on it — another team's work
    // included. A claim for someone else was already judged above (the
    // declared executor, or `step-assign`). After the station gate, so a
    // claim naming a station is told what that station's capability
    // says first — the more specific of the two refusals.
    if nominee.is_none()
        && let Err(refused) = prepare_selection!(
            preparation,
            claimant_holds_authority_with_native(
                &state,
                &user,
                agent_row.as_ref(),
                &old,
                native.as_deref()
            )
        )
    {
        return refused;
    }

    let requested_recovery_intent = q.recovery_intent.map(serde_json::Value::String);
    let recovery_intent =
        match crate::recovery_hold::claim_intent(requested_recovery_intent.as_ref()) {
            Ok(intent) => intent,
            Err(error) => return (StatusCode::BAD_REQUEST, error.to_string()).into_response(),
        };

    // THE BUDGET GATE (design c87fb59b car 3, backlog cb78818d). A step
    // with an agent block names what one run of it may spend
    // (`agent_budget_usd`, car 1's projection); an agent claiming it
    // reserves that much of its hour — the priced spend of its runs
    // finished in the last hour plus this budget must fit under the
    // row's `hourly_budget_usd_micros` — or is refused with the
    // numbers, BEFORE the CAS, so a claim the budget does not admit
    // never enters the race. A person, an unregistered login, and a
    // row with no cap reserve nothing (see `agent_budget`).
    //
    // A READING, NOT A REFUSAL, since backlog e6b2066f. Once a run is
    // priced from what it consumed — about five times the figure this
    // gate was calibrated against — the $40 hour would have refused
    // claims all day, and David's direction (2026-09-23) is that
    // budgets give protocols a cost signal and do not limit building.
    // So an over-cap reservation admits the claim and puts the reading
    // on the log beside it (`agents.claim.over_budget`, committed with
    // the claim), and a failed read of the hour is logged and admits
    // too: a gate that no longer refuses must not refuse on a hiccup.
    let mut over_budget: Option<serde_json::Value> = None;
    if let (Some(door), Some(row), Some(budget_usd)) = (
        state.agent_budget.as_ref(),
        agent_row.as_ref(),
        resolved
            .metadata
            .get(crate::agent_spec::BUDGET_KEY)
            .and_then(|v| v.as_f64()),
    ) {
        let now = prepare_selection!(preparation, boss_clock_client::now_from(&state.clock));
        let measured =
            prepare_selection!(preparation, door.reserve_with_inputs(row, budget_usd, now));
        let observation = match measured {
            Ok((reading, inputs)) => {
                if !reading.decision.is_allowed() {
                    over_budget = Some(reading.reading_body());
                }
                serde_json::json!({"status": "measured", "observed_at": now,
                    "query": {"actor_id": row.id, "since": crate::agent_runs::ADMISSION_WINDOW.cutoff(now)},
                    "actor_inputs": row, "inputs": inputs, "reading": reading,
                    "qualification": "historical advisory priced-subset reading; unpriced inputs remain unpriced; not transactional authorization"})
            }
            Err(error) => {
                tracing::warn!(actor = %row.id, "budget reading unavailable, claim admitted: {error}");
                serde_json::json!({"status": "unknown", "observed_at": now,
                    "query": {"actor_id": row.id, "since": crate::agent_runs::ADMISSION_WINDOW.cutoff(now)},
                    "actor_inputs": row, "inputs": null, "error": error.to_string(),
                    "qualification": "advisory query unavailable; unknown is not zero and does not grant authority"})
            }
        };
        if let Some(native) = native.as_mut() {
            std::sync::Arc::make_mut(native).budget_hour = Some(observation);
        }
    }
    if let (Some(context), Some(native)) = (selection.as_mut(), native.as_ref()) {
        context.native_authority = Some(native.clone());
    }

    // NO SECOND BOUND ON A ROBOT (backlog 3e927996; David, design
    // a3c5e58a Q3). The concurrency gate that stood here counted the
    // actor's open `agent-run` packets against its agents row's
    // `max_concurrent_runs` (57c108c2). The station tree superseded it:
    // a run's `building` claim reserves a slot of its `robots:<model>`
    // pool (agent-run.toml's bill; `flow_resources::resolve_bill` refuses
    // a class with no pool by name), so that pool is the one bound.

    if selection.is_some() && state.agent_budget.is_none() {
        return (
            StatusCode::CONFLICT,
            "fresh station selection requires a native agent owner fence",
        )
            .into_response();
    }

    let mut stamp = prepare_selection!(preparation, state.publisher.stamp_with_actor(actor));
    if let Some(j) = &parent_job {
        stamp = stamp.with_partition(j.partition);
    }
    let stamp = stamp;

    // Optimistic post-state for the events; the CAS makes it the
    // real post-state on success, and on conflict nothing records.
    let mut claimed = old.clone();
    claimed.assignee_id = Some(holder.clone());
    claimed.status = StepStatus::Active;
    // The CAS drops the previous run's edge when the holder changes
    // (9562f6df); the event says so too, or the log would go on naming
    // a run the row no longer names. The holder's aliases come from
    // its agents row — the same holder the CAS reads as `me`.
    let aliases = agent_row
        .as_ref()
        .map(|r| r.aliases.as_slice())
        .unwrap_or_default();
    if crate::agent_runs::claim_changes_holder(old.assignee_id.as_deref(), &holder, aliases) {
        claimed.metadata = crate::agent_runs::without_edge(&claimed.metadata);
    }
    // The station request this claim is made under, or none for a claim
    // by name (design 928cb553 D1), as both adapters write it.
    claimed.metadata = crate::agent_runs::claim_request::claimed_under(
        &old,
        &claimed.metadata,
        selection.as_ref().map(|context| context.request_id),
    );
    // A claimed step is no longer held for resources (44e1e770 C3).
    claimed.metadata = crate::held_for_resources::without(&claimed.metadata);
    // Nor passed over by station pulls (review 487bd417 B2), as the CAS.
    claimed.metadata = crate::step_release::without_pull_refusal(&claimed.metadata);
    // A step declaring before-claim records is closed to them from its
    // first claim on (re-review 211cbae4 B1): both adapters write the
    // same mark in the CAS, and the event carries it so the log does.
    claimed.metadata = crate::records_before_claim::closed_by_claim(
        &claimed.metadata,
        &serde_json::to_value(stamp.timestamp).unwrap_or_default(),
    );

    // THE CLAIM RECORDS ITS EXECUTOR'S KIND (factory taxonomy M1, backlog
    // 3ff2ef60): the holder's, through the one mapping `ActorId` owns, on
    // the claim's own fact — so "who ran this, a person, a robot or an
    // automaton" is read off the log, never re-derived by a reader's own
    // prefix test. Claims recorded before this line are given the same
    // answer by the claims fold (`derived-from-id`).
    //
    // OF THE HOLDER'S CANONICAL ID, NOT ITS SPELLING (backlog 43ca3b3a):
    // a registered robot claiming for itself under its login is held as
    // that login, and an address parses as a person — so the raw holder
    // recorded `person` for `claude@algedonic.dev` and `robot` for
    // `agent-claude`, one executor, two kinds. The agents row the gates
    // above read for this holder (by id or alias) names the id; a holder
    // with no row is its own canonical id.
    let canonical = agent_row
        .as_ref()
        .map_or(holder.as_str(), |row| row.id.as_str());
    let executor_kind = match canonical.parse::<boss_core::actor::ActorId>() {
        Ok(actor) => actor.executor_kind(),
        Err(never) => match never {},
    };
    let claim_payload = match events::claim_fact_payload(&claimed, recovery_intent) {
        Ok(payload) => payload,
        Err(error) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
        }
    };
    let mut claim_fact = stamp.event(events::STEP_UPDATED, claim_payload);
    if let Some(body) = claim_fact.payload.as_object_mut() {
        body.insert(
            events::EXECUTOR_KIND_KEY.into(),
            serde_json::json!(executor_kind),
        );
        // A run's own building step has no dispatched child run edge.
        // Name the run the claim is actually starting so the claims
        // console does not treat this activation as runless (70192032).
        if let Some(run) = parent_job.as_ref()
            && run.kind == crate::agent_budget::RUN_KIND
            && run.status == JobStatus::Open
            && claimed.spec_slug.as_deref() == Some(crate::car_release::BUILDING_SLUG)
        {
            body.insert(
                events::BUILDING_CLAIM_RUN_KEY.into(),
                serde_json::json!(run.id),
            );
        }
    }
    // THE CLAIM RECORDS THE TREE STATION IT STANDS AT (D1 of design
    // 305cf4ce, backlog 5662d4b6; first a station at all, 2682c418): the
    // step's `at`, else the deepest tree station whose queue holds the
    // packet on this step's account — on the claim's own fact, beside its
    // executor kind, so the claims console reads a robot's claim the way
    // it reads a `claim-next` receipt instead of `not-recorded`. Never a
    // generated `a.`/`q.` name, and not the station the claim NAMED: the
    // gate above judged the claim there, but where a claim stands is a
    // function of the tree (D7), not of the door it came in by, and the
    // name a claimant sends today is usually a generated one. `claim-next`
    // writes its own receipt, which names its station, so it writes no
    // second one here.
    //
    // THE RECORDED STATION DECIDES ADMISSION (backlog 30c1efe8): the
    // adapters judge a billed claim on that station's line. So a billed
    // claim whose station could not be resolved — a registry not wired or
    // not read, a tree that holds no station for the step, a selection
    // outside the tree — is REFUSED here, by name, before anything is
    // written (review 87c07f9c B1): it used to record none and be judged
    // at the root, its vCPU placed on a box no station of its line
    // reserves, answering 200. An unbilled step needs no line, and is
    // claimed recording no station, as before.
    let pinned_row = pinned.as_ref().and_then(|read| read.as_ref().ok());
    // Refuse known slice uncertainty before named claims reserve external
    // calendar work. The repository re-reads this judgment under its write
    // boundary; this preflight cannot authorize a claim on its own.
    if let Some(job) = parent_job.as_ref()
        && let Err(error) = crate::qualified_slice::admit(job, &old, pinned_row)
    {
        return (StatusCode::CONFLICT, error.to_string()).into_response();
    }
    // Avoid reserving calendar time for a known named-claim refusal,
    // including a request that omitted intent. The typed transaction
    // judges the stored parent again under its locks. Station selection
    // has its own recovery checks and its existing explicit check here.
    if (selection.is_none() || requested_recovery_intent.is_some())
        && let Some(job) = parent_job.as_ref()
        && let Err(error) =
            crate::recovery_hold::admit_claim(&job.metadata, stamp.timestamp, recovery_intent)
    {
        return (StatusCode::CONFLICT, error.to_string()).into_response();
    }
    if let Some(job) = parent_job.as_ref()
        && let Err(error) = crate::block::admit_claim(job)
    {
        return (StatusCode::CONFLICT, error.to_string()).into_response();
    }
    let billed = pinned_row
        .is_some_and(|row| crate::flow_resources::bills_resources(row, old.spec_slug.as_deref()));
    let claim_station = match &selection {
        Some(context) => {
            if billed && context.claim_station_id().is_none() {
                // Refused only where a tree exists to misplace it on.
                let has_tree = |rows: &[crate::stations::StationSpec]| {
                    !crate::station_tree::line_of(rows, None).is_empty()
                };
                let tree = match (&context.tree_selection, &state.stations) {
                    (Some(tree), _) => Ok(has_tree(&tree.inputs.stations)),
                    (None, Some(registry)) => registry
                        .list_active()
                        .await
                        .map(|rows| has_tree(&rows))
                        .map_err(|e| {
                            (
                                StatusCode::SERVICE_UNAVAILABLE,
                                format!("the station registry could not be read: {e}"),
                            )
                        }),
                    (None, None) => Err((
                        StatusCode::SERVICE_UNAVAILABLE,
                        "the station registry is not configured".to_string(),
                    )),
                };
                match tree {
                    Ok(false) => {}
                    Ok(true) => {
                        return unresolved_claim_station(
                            &step_id,
                            StatusCode::CONFLICT,
                            "no station of the tree holds it where it was selected",
                        );
                    }
                    Err((status, why)) => {
                        return unresolved_claim_station(&step_id, status, &why);
                    }
                }
            }
            None
        }
        None => match tree_station(
            &state,
            parent_job.as_ref(),
            &old,
            active_row.as_ref(),
            pinned_row,
        )
        .await
        {
            Ok(station) => station,
            Err((status, why)) if billed => {
                return unresolved_claim_station(&step_id, status, &why);
            }
            Err((status, why)) => {
                if status == StatusCode::SERVICE_UNAVAILABLE {
                    tracing::warn!(step = %old.id, "claim records no station: {why}");
                }
                None
            }
        },
    };
    if let (Some(station), Some(body)) = (claim_station, claim_fact.payload.as_object_mut())
        && let Some(evidence) = station.as_object()
    {
        body.extend(evidence.clone());
    }
    let mut claim_events = vec![claim_fact];
    // The over-budget reading, on the log in the same commit as the
    // claim it describes (backlog e6b2066f): which step, which actor,
    // and every number the old refusal carried.
    if let Some(mut reading) = over_budget {
        if let Some(obj) = reading.as_object_mut() {
            obj.insert("job_id".into(), serde_json::json!(job_id.to_string()));
            obj.insert("step_id".into(), serde_json::json!(step_id.to_string()));
        }
        claim_events.push(stamp.event(crate::agent_budget::CLAIM_OVER_BUDGET, reading));
    }
    // An assignment marker only when the executor genuinely changed —
    // the same alias-aware answer the run edge took above, so a re-claim
    // and a respelled holder announce nothing (735ddc03). Payload
    // mirrors step.ready for messages.notify.
    //
    // AND ALWAYS FOR A CLAIM ON SOMEONE ELSE'S BEHALF (design 611fbffd):
    // the record names both — the event is signed by the caller, and
    // this marker carries `claimed_by` and `claimed_for` — even when the
    // nominee was already the step's nominated holder, because starting
    // someone's clock is an act of its own.
    if nominee.is_some()
        || crate::agent_runs::assignment_marker_due(
            old.assignee_id.as_deref(),
            &holder,
            aliases,
            &claimed.kind,
        )
    {
        let (subject_kind, subject_id) = if let Some(job) = &parent_job {
            (
                boss_core::primitives::Subject::kind(&job.subject).to_string(),
                boss_core::primitives::Subject::id(&job.subject).to_string(),
            )
        } else {
            (String::new(), String::new())
        };
        let mut marker = serde_json::json!({
            "job_id": job_id.to_string(),
            "step_id": step_id.to_string(),
            "kind": claimed.kind,
            "subject_kind": subject_kind,
            "subject_id": subject_id,
            "assignee_id": claimed.assignee_id,
            "metadata": claimed.metadata,
        });
        if let (Some(nominee), Some(obj)) = (nominee, marker.as_object_mut()) {
            obj.insert("claimed_by".into(), serde_json::json!(user.id));
            obj.insert("claimed_for".into(), serde_json::json!(nominee));
            // Whose hold this claim ended (backlog ce8b7d66, S3): the
            // holder it read, and the only one the CAS may displace. Left
            // out when the step was free or already the nominee's.
            if let Some(from) = displaced.as_deref() {
                obj.insert("displaced".into(), serde_json::json!(from));
            }
        }
        claim_events.push(stamp.event(&format!("step.assigned.{}", claimed.kind), marker));
    }

    // THE CLAIM DOOR RESERVES (design 611fbffd): the same start the step
    // PUT makes, through the same function, before the CAS — so moving a
    // Start here does not silently stop holding the holder's time. A
    // calendar conflict refuses the claim with nothing stored; a claim
    // the CAS then refuses hands its reservation back.
    if selection.as_ref().is_some_and(|context| {
        context.validated_step != old || parent_job.as_ref() != Some(&context.validated_job)
    }) {
        return (
            StatusCode::CONFLICT,
            "selection candidate changed during claim validation",
        )
            .into_response();
    }
    let native_join = selection
        .as_ref()
        .is_some_and(|context| context.native_authority.is_some());
    let hold = if native_join {
        StartHold::default()
    } else {
        match start_hold(&state, &stamp, &old, &claimed, &user.id).await {
            Ok(hold) => hold,
            Err(refused) => return refused,
        }
    };

    // The CAS judges status and holder, not the row: a schedule merged
    // since `old` was read lands under it, so the calendar settles on
    // the row as STORED, not the one the hold was computed from (the
    // review of car 611fbffd).
    if let Some(context) = selection {
        use crate::selection_phases::PullEnd;
        use crate::station_claim::SelectionResult;
        let selected = state
            .jobs
            .claim_station_head_at(&context, &holder, &displaceable, &stamp, &claim_events)
            .await;
        let selected = match preparation {
            Some(ingress) => selected.map_err(|error| ingress.name_phases(error)),
            None => selected,
        };
        let stored = match &selected {
            Ok(SelectionResult::Claimed { step, .. }) => Some(step.as_ref()),
            _ => None,
        };
        if !native_join {
            settle_start_hold(&state, &stamp, hold, &old, &claimed, stored, &user.id).await;
        }
        return match selected {
            // A capacity refusal answers where the step now waits, beside
            // the receipt it always returned (backlog 587f395a). The
            // stored receipt is unchanged — the position is a reading of
            // the line now, not a fact of the selection.
            Ok(SelectionResult::Refused { receipt }) => {
                let refusal = receipt.value().get("refusal");
                let pool = refusal
                    .and_then(|r| r.get("pool"))
                    .and_then(serde_json::Value::as_str);
                match (
                    pool,
                    refusal.and_then(|r| r.get("reason")) == Some(&serde_json::json!(crate::flow_resources::CAPACITY_EXHAUSTED)),
                ) {
                    (Some(pool), true) => {
                        let mut body = receipt.value().clone();
                        body["queued"] =
                            super::claims_console::queued_for(state.jobs.as_ref(), pool, &step_id)
                                .await;
                        (
                            StatusCode::CONFLICT,
                            axum::Extension(PullEnd::ResourceRefused),
                            Json(body),
                        )
                            .into_response()
                    }
                    _ => super::stations::selection_receipt_response(
                        receipt,
                        PullEnd::ResourceRefused,
                    ),
                }
            }
            Ok(SelectionResult::Claimed { receipt, .. }) => {
                super::stations::selection_receipt_response(receipt, PullEnd::Claimed)
            }
            Ok(SelectionResult::Replayed(receipt)) => {
                super::stations::selection_receipt_response(receipt, PullEnd::Replayed)
            }
            Err(crate::port::JobsError::SelectionConflict(reason)) => {
                (StatusCode::CONFLICT, reason).into_response()
            }
            Err(crate::port::JobsError::FeedRefused(refusal)) => {
                (StatusCode::CONFLICT, Json(refusal.body())).into_response()
            }
            Err(error @ crate::port::JobsError::Deferral(_)) => {
                (StatusCode::CONFLICT, error.to_string()).into_response()
            }
            Err(crate::port::JobsError::NoFreeBay {
                station,
                occupied,
                bays,
            }) => no_free_bay(&step_id, &station, occupied, bays, &holder),
            Err(crate::port::JobsError::SelectionCalendarConflict { existing }) => {
                (StatusCode::CONFLICT, Json(serde_json::json!({"error": "calendar conflict", "step_id": step_id.to_string(), "existing": existing}))).into_response()
            }
            Err(crate::port::JobsError::ClaimConflict { holder, status }) => (
                StatusCode::CONFLICT,
                Json(serde_json::json!({"holder":holder,"status":status})),
            )
                .into_response(),
            // A claim whose record would pass the packet budget (review
            // 7f932036 P2): nothing was written, and the text names it.
            Err(crate::port::JobsError::OverBudget(refusal)) => {
                (StatusCode::PAYLOAD_TOO_LARGE, refusal.to_string()).into_response()
            }
            Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
        };
    }
    let claimed_row = state
        .jobs
        .claim_step_displacing_with_intent_at(
            &step_id,
            &holder,
            &displaceable,
            Some(recovery_intent),
            &stamp,
            &claim_events,
        )
        .await;
    settle_start_hold(
        &state,
        &stamp,
        hold,
        &old,
        &claimed,
        claimed_row.as_ref().ok(),
        &user.id,
    )
    .await;
    match claimed_row {
        Ok(step) => Json(step).into_response(),
        // AN EXHAUSTED POOL MEANS WAIT (backlog 587f395a; David's steer
        // on design 012822ea: "queues are everywhere, so this is only
        // sequencing"). The step stays READY with its `waiting_on`, and the
        // answer says where it stands in that pool's line — `waiting_on`
        // keeps the shape it always had, `queued` is beside it. Only
        // exhaustion queues: an unknown capacity or duration is a
        // declaration to repair, not a line to stand in.
        Err(crate::port::JobsError::ResourceRefused(reason)) => {
            let mut body =
                serde_json::json!({"error":"resource claim refused","waiting_on":reason});
            // A station share's numbers, as one sentence (backlog
            // 5608c1a2): the dispatcher reads why the box is full here,
            // not in a worker's scheduling timeout.
            if let Some(why) = reason.sentence() {
                body["why"] = serde_json::json!(why);
            }
            // What the asker records on the job's own step (44e1e770 C3).
            if let Some(need) = crate::held_for_resources::need(&reason) {
                body[crate::held_for_resources::KEY] = need;
            }
            if reason.reason == crate::flow_resources::CAPACITY_EXHAUSTED {
                body["queued"] =
                    super::claims_console::queued_for(state.jobs.as_ref(), &reason.pool, &step_id)
                        .await;
            }
            (StatusCode::CONFLICT, Json(body)).into_response()
        }
        Err(crate::port::JobsError::NoFreeBay {
            station,
            occupied,
            bays,
        }) => no_free_bay(&step_id, &station, occupied, bays, &holder),
        Err(crate::port::JobsError::ClaimConflict { holder, status }) => {
            // The holder the CAS met is not the one this claim read: it
            // moved in the gap, and the claim may be sent again (the
            // review of car eb2f9b0f, finding 2).
            let moved = holder != old.assignee_id;
            (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": crate::active_holder::claim_conflict_line(&status, moved),
                    "holder": holder,
                    "status": status,
                    "retryable": moved && status == "ready",
                })),
            )
                .into_response()
        }
        Err(crate::port::JobsError::StepNotFound(_)) => {
            (StatusCode::NOT_FOUND, "step not found").into_response()
        }
        Err(crate::port::JobsError::SelectionConflict(reason)) => {
            (StatusCode::CONFLICT, reason).into_response()
        }
        // A full or unread builder feed, as JSON beside the pool's refusal
        // (review 181512c5 F1): its plain-text 409 was not read as a
        // refusal by `boss dispatch`, which stranded the run.
        Err(crate::port::JobsError::FeedRefused(refusal)) => {
            (StatusCode::CONFLICT, Json(refusal.body())).into_response()
        }
        Err(
            error @ (crate::port::JobsError::RecoveryHold(_) | crate::port::JobsError::Deferral(_)),
        ) => (StatusCode::CONFLICT, error.to_string()).into_response(),
        // A claim whose record would pass the packet budget, or a refusal
        // the bus could never carry (review 7f932036 P2): nothing was
        // written, and the text names the size, the budget and the bound.
        Err(crate::port::JobsError::OverBudget(refusal)) => {
            (StatusCode::PAYLOAD_TOO_LARGE, refusal.to_string()).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// The 403 for a claim the adapter refused inside its write because
/// every bay of `station` was occupied (backlog 5a571b1a): the body the
/// capability judgement before the CAS answers when its own read finds
/// the station full, so a claim that lost the race to the last bay is
/// told the same thing as one that came after it.
fn no_free_bay(
    step_id: &boss_core::job::StepId,
    station: &str,
    occupied: u32,
    bays: i32,
    holder: &str,
) -> Response {
    let executor = crate::step_executor::ExecutorDemand::Equipment(station.to_string());
    (
        StatusCode::FORBIDDEN,
        Json(
            crate::step_executor::Ineligible::no_free_bay(station, occupied, bays).refusal_body(
                &step_id.to_string(),
                &executor.declared(),
                holder,
            ),
        ),
    )
        .into_response()
}

/// Whether `user`, claiming `step` for itself, holds the step's
/// `authority_role`; the refusal when it does not. A step naming no
/// authority asks for none. It is held when:
///
/// - the step is already handed to the claimant (by id, or by an alias
///   its agents row carries) — handing it over was the judged act, and
///   a materialised `individual` step is claimed by the one it names;
/// - the role is one the claimant holds, in either vocabulary the
///   station gate reads (the asserted `user.role`, the agents row's
///   `role` — backlog 4b103f0f);
/// - the policy grants the claimant that authority's sign-off
///   (`step-signoff:<role>`, the resource the authority is enforced as
///   everywhere else — how `platform-admin` holds `workflow-approver`);
/// - or it holds `step-assign`, which may start the step for anyone and
///   so for itself.
///
/// A policy service that cannot be asked is a 503, never a pass.
#[allow(
    clippy::result_large_err,
    reason = "idiomatic axum Response error; crate-wide Box<Response> cleanup tracked separately"
)]
/// The capability evidence an executor demand names, read for `holder`
/// (its canonical id): the roster's holders of a role, the model class a
/// robot's registry row records, an equipment station's automaton and
/// its occupied bays. A read that cannot be made is a 503 naming it — a
/// capability nobody could read is not a capability held.
async fn executor_capability<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    demand: &crate::step_executor::ExecutorDemand,
    holder: &str,
    agent_row: Option<&crate::agents::AgentRow>,
    claimed: &boss_core::job::StepId,
) -> Result<crate::step_executor::Capability, Response> {
    use crate::step_executor::{Bays, Capability, ExecutorDemand};
    let unreadable = |what: String| (StatusCode::SERVICE_UNAVAILABLE, what).into_response();
    match demand {
        ExecutorDemand::Role(role) => {
            let Some(roster) = state.roster.as_deref() else {
                return Err(unreadable(format!(
                    "no roster is wired to say who holds {role}, so role:{role} admits no one"
                )));
            };
            let holders = roster.active_holders(role).await.map_err(|e| {
                unreadable(format!("the roster could not list {role}'s holders: {e}"))
            })?;
            Ok(Capability::Role {
                holds: holders.iter().any(|h| h == holder),
            })
        }
        // THE CLASS IS THE ONE THE ROW RECORDS (T2d, backlog 06d8988b),
        // never one parsed out of `default_model`, a model ID such as
        // `opus-5-5[1m]` (conductor decision 20261104T0939). No row, or a
        // row recording none, is "no class". A recorded class is known
        // only while its `robots:<class>` pool is active NOW: the
        // batch door checked it at write, and a pool retired since then
        // admits no one.
        ExecutorDemand::Model(_) => {
            let Some(class) = agent_row.and_then(|row| row.model_class.clone()) else {
                return Ok(Capability::Model {
                    class: None,
                    known: false,
                });
            };
            let pool = crate::resources::robot_pool(&class);
            let known = state
                .jobs
                .resource_pool_is_active(&pool)
                .await
                .map_err(|e| unreadable(format!("pool {pool} could not be read: {e}")))?;
            Ok(Capability::Model {
                class: Some(class),
                known,
            })
        }
        ExecutorDemand::Equipment(name) => {
            let Some(stations) = state.stations.as_deref() else {
                return Err(unreadable(format!(
                    "no station registry is wired, so equipment:{name} admits no one"
                )));
            };
            let row = match stations.get_active(name).await {
                Ok(row) => row,
                Err(crate::stations::StationError::NotFound(_)) => {
                    return Ok(Capability::Equipment(None));
                }
                Err(e) => {
                    return Err(unreadable(format!("station {name} could not be read: {e}")));
                }
            };
            let (crate::stations::StationKind::Equipment, Some(automaton), Some(bays)) =
                (row.kind, row.automaton, row.bays)
            else {
                return Ok(Capability::Equipment(None));
            };
            // Bays are counted only for the station's own automaton: any
            // other holder is refused on who it is, not on capacity.
            let occupied = match (automaton == holder, state.kind_registry.as_deref()) {
                (false, _) => 0,
                (true, None) => {
                    return Err(unreadable(format!(
                        "no workflow registry is wired to count {name}'s occupied bays"
                    )));
                }
                (true, Some(workflows)) => crate::step_executor::occupied_bays(
                    state.jobs.as_ref(),
                    workflows,
                    &automaton,
                    name,
                    claimed,
                )
                .await
                .map_err(unreadable)?,
            };
            Ok(Capability::Equipment(Some(Bays {
                automaton,
                bays,
                occupied,
            })))
        }
    }
}

async fn claimant_holds_authority_with_native<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    user: &User,
    agent_row: Option<&crate::agents::AgentRow>,
    step: &Step,
    native: Option<&crate::station_claim::NativeAuthorityObservation>,
) -> Result<(), Response> {
    let (holder, authority) = audience::reading(
        &step.metadata,
        step.assignee_id.as_deref(),
        |id| {
            id == user.id
                || agent_row
                    .is_some_and(|a| a.id == id || a.aliases.iter().any(|alias| alias == id))
        },
        |role| user.role == role || agent_row.and_then(|a| a.role.as_deref()) == Some(role),
    );
    let (authority, role_matches) = match authority {
        Authority::Unnamed => return Ok(()),
        Authority::Held(role) => (role, true),
        Authority::NotHeld(role) => (role, false),
    };
    if holder == Holder::Caller {
        return Ok(());
    }
    if let Some(reporter) = state.role_guards.as_ref() {
        reporter.observe_selection(
            "claim-authority-role-match",
            user,
            &role_matches,
            |candidate| {
                Some(
                    candidate.role == authority
                        || agent_row.and_then(|row| row.role.as_deref()) == Some(authority),
                )
            },
        );
    }
    if role_matches {
        return Ok(());
    }
    // The sign-off route names a role only a workflow declares, so it is
    // asked raw — coverage reads it off the workflows; the assign route
    // is a declared control (design 1c4e42e1, backlog 47aed706).
    let assign = controls::UPDATE_STEP_ASSIGN;
    for (action, resource) in [
        (
            Action::SignOff,
            Resource::new(format!("step-signoff:{authority}")),
        ),
        (assign.action(), assign.resource()),
    ] {
        let decision = match native {
            Some(observation) => Ok(observation.policy_decision(action, &resource)),
            None => state.policy.check(user, action, resource).await,
        };
        match decision {
            Ok(Decision::Allow { .. }) => return Ok(()),
            Ok(Decision::Deny { .. }) => {}
            Err(e) => return Err(e.into_response()),
        }
    }
    let held_roles: Vec<&str> = std::iter::once(user.role.as_str())
        .chain(agent_row.and_then(|a| a.role.as_deref()))
        .collect();
    Err((
        StatusCode::FORBIDDEN,
        Json(serde_json::json!({
            "error": "a claim needs the step's authority, and the claimant does not hold it",
            "step_id": step.id.to_string(),
            "authority_role": authority,
            "actor": user.id,
            // Every spelling compared, as the station gate reports it.
            "actor_roles": held_roles,
            "hint": format!(
                "the step is claimed by a holder of {authority}, or of \
                 step-signoff:{authority} or step-assign — who may also claim it FOR its \
                 holder with ?claimed_for="
            ),
        })),
    )
        .into_response())
}

pub(super) async fn post_step_sign_off<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path((id, step_id_str)): Path<(String, String)>,
    CurrentUser(user): CurrentUser,
    headers: axum::http::HeaderMap,
    Json(body): Json<SignOffBody>,
) -> Response {
    let job_id = match super::jobs::resolve_path_job_id(&state, &id).await {
        Ok(job_id) => job_id,
        Err(refusal) => return refusal,
    };
    let step_id = match parse_step_id(&step_id_str) {
        Some(v) => v,
        None => return (StatusCode::BAD_REQUEST, "invalid step id").into_response(),
    };
    let mut step = match state.jobs.get_step(&step_id).await {
        Ok(Some(s)) => s,
        Ok(None) => return (StatusCode::NOT_FOUND, "no such step").into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    // Same containment rule as the claim, merge and PUT routes, and
    // BEFORE the role and policy checks (backlog 3669f62f): the step is
    // read by its OWN id, so without this a sign-off POSTed under packet
    // A for packet B's step stamped B's step and recorded a signed-off
    // event naming A — an approval on a packet the path never named,
    // with provenance pointing at one the signer never touched.
    if step.job_id != job_id {
        return (StatusCode::NOT_FOUND, "step not on this job").into_response();
    }
    let role = body.role;
    if !step.sign_offs_required.iter().any(|r| r == &role) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("role {role} is not required on this step"),
        )
            .into_response();
    }
    let decision = match state
        .policy
        .check(
            &user,
            Action::SignOff,
            Resource::new(format!("step-signoff:{role}")),
        )
        .await
    {
        Ok(d) => d,
        Err(e) => {
            return e.into_response();
        }
    };
    if let Decision::Deny { reason } = decision {
        return (StatusCode::FORBIDDEN, reason).into_response();
    }
    // THE FILER DOES NOT SIGN, on a step whose protocol says so (design
    // 71f1113a Q1, D8). Before the ticket is judged, so a filer is told
    // why rather than sent to run a ceremony it may not use. A packet
    // that cannot be read is refused, never taken as filed by another.
    if crate::filer_never_signs::declared(&step.metadata) {
        let job = match state.jobs.get_job(&job_id).await {
            Ok(job) => job,
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        };
        if let Some(body) = crate::filer_never_signs::refusal(&step, job.as_ref(), &user.id) {
            return (StatusCode::FORBIDDEN, Json(body)).into_response();
        }
    }

    // ASSURANCE — the request's own ticket, read by the ONE function
    // that reads one (`judge_assurance`; §9a, backlog 148549c5). WRITING
    // a presence stamp takes a verifying ticket, always: this door is
    // where the proof a completion later stands on is made, so nothing
    // here is relaxed by design 1ce67f7e. What that design changed is
    // what COMPLETING needs (`judge_completion`), which reads the stamps
    // this door wrote.
    let floor = state
        .step_registry
        .get(&step.kind)
        .map(|t| t.assurance_floor)
        .unwrap_or_default();
    let claim = super::presence::claim(state.gateway_verifier.as_deref(), &headers).await;
    let assured = judge_assurance(floor, &step, &step_id_str, &user.id, claim);
    let produced = assured.produced;
    let presence_nonce = assured.presence_nonce.clone();
    if assured.falls_short() {
        return assured.refusal();
    }
    let shape = step.shape_hash();
    let now = boss_clock_client::now_from(&state.clock).await;
    // Idempotent only over a LIVE stamp (`Step::live_stamps`, design
    // 87329a13): a dead stamp on this same shape — the content left and
    // came back — is not a signature of it, and answering "already
    // signed" would leave the approver no way to sign it at all.
    //
    // AND, ON AN OPEN PRESENCE STEP, ONLY OVER A STAMP THAT CARRIES THE
    // ROLE (design 1ce67f7e), for that same reason. A completion now
    // stands on the stamps, and refuses one past its age or one a
    // session wrote before a re-pin raised the step to presence — asking
    // for a fresh signature. "Already signed" to that request would make
    // the refusal unanswerable. The fresh stamp is written beside the
    // old one, on this request's own verified ticket, and the newest
    // datable one carries the role (`Step::presence_stamp_of`).
    //
    // A FINISHED step is left exactly as it was: its stamps are its
    // record, and the ops runner reads an approve step's `stamped_at` —
    // an approval that aged out unrun is not renewed onto it here.
    let open = !matches!(step.status, StepStatus::Completed | StepStatus::Skipped);
    let signed = if open && assured.required >= boss_core::job::Assurance::Presence {
        step.presence_stamp_of(&role, now).is_ok()
    } else {
        step.live_stamps().any(|st| st.role == role)
    };
    if signed {
        return Json(step).into_response(); // idempotent re-stamp
    }
    let stamp = boss_core::job::SignOffStamp {
        authority_id: user.id.clone(),
        role: role.clone(),
        stamped_at: now,
        shape_hash: shape.clone(),
        assurance: produced,
        presence_nonce: presence_nonce.clone(),
        voided_at: None,
        voided_by_event: None,
    };
    // OUTBOX (phase 2): the signed-off marker records in the SAME
    // transaction as the stamp append, after the STEP_UPDATED the
    // append builds from the row it wrote (backlog f146a13a).
    let actor = boss_core::actor::ActorId::human(&user.id);
    let mut event_stamp = state.publisher.stamp_with_actor(actor).await;
    // The signed-off marker inherits the packet's admission-fixed
    // flag, like every other event about the Job.
    if let Ok(Some(job)) = state.jobs.get_job(&job_id).await {
        event_stamp = event_stamp.with_partition(job.partition);
    }
    let signed_off_event = event_stamp.event(
        events::STEP_SIGNED_OFF,
        serde_json::json!({
            "job_id": job_id.to_string(),
            "step_id": step_id.to_string(),
            "role": role,
            "authority_id": user.id,
            "shape_hash": shape,
            "assurance": produced,
            "presence_nonce": presence_nonce,
        }),
    );
    match state
        .jobs
        .append_sign_off(&step_id, &stamp, &event_stamp, &[signed_off_event])
        .await
    {
        Ok(()) => {}
        // The step moved between this handler's read and the append's
        // lock (backlog 4174c4a9): the stamp signs a shape the row no
        // longer has, and nothing was written. The approver reads the
        // step again and signs what is there.
        Err(crate::port::JobsError::StampOffShape {
            signed, current, ..
        }) => {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": "the step moved since it was read — sign it again as it stands",
                    "signed_shape": signed,
                    "current_shape": current,
                })),
            )
                .into_response();
        }
        // The ticket already stamped this step (backlog 3977b3d2): the
        // stamp it wrote was voided by an edit, and the content came
        // back to the shape the ticket was minted over. Presence is a
        // passkey touching THIS stamp, so the answer is a fresh
        // ceremony — `required` says so, the way a missing ticket does.
        Err(crate::port::JobsError::NonceSpent { .. }) => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!({
                    "error": "this presence ticket has already stamped this step — sign again with a fresh passkey ceremony",
                    "required": boss_core::job::Assurance::Presence,
                    "produced": produced,
                })),
            )
                .into_response();
        }
        Err(crate::port::JobsError::StepNotFound(_)) => {
            return (StatusCode::NOT_FOUND, "no such step").into_response();
        }
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
    step.sign_offs.push(stamp);
    Json(step).into_response()
}

/// Withdraw a person's own live stamp (65c52a63 D1). The verified session
/// establishes ownership, even if the person no longer holds the role.
pub(super) async fn withdraw_step_sign_off<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path((id, step_id_str)): Path<(String, String)>,
    caller: Option<axum::Extension<crate::field_writer::CredentialedCaller>>,
    headers: axum::http::HeaderMap,
    Json(body): Json<SignOffBody>,
) -> Response {
    use crate::port::JobsError;

    if caller.is_some() {
        return (
            StatusCode::UNAUTHORIZED,
            "withdrawal requires a person signer session",
        )
            .into_response();
    }
    let signer = match super::signer::verify_request(&state, &headers).await {
        Ok(signer) => signer,
        Err(reason) => return (StatusCode::UNAUTHORIZED, reason).into_response(),
    };
    let job_id = match super::jobs::resolve_path_job_id(&state, &id).await {
        Ok(job_id) => job_id,
        Err(refusal) => return refusal,
    };
    let Some(step_id) = parse_step_id(&step_id_str) else {
        return (StatusCode::BAD_REQUEST, "invalid step id").into_response();
    };
    let (mut step, version) = match state.jobs.get_step_versioned(&step_id).await {
        Ok(Some(read)) if read.0.job_id == job_id => read,
        Ok(_) => return (StatusCode::NOT_FOUND, "step not on this job").into_response(),
        Err(error) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
        }
    };
    let terminal = || {
        (
            StatusCode::CONFLICT,
            "a finished step keeps its signatures. Record a correction with boss correct.",
        )
            .into_response()
    };
    if matches!(step.status, StepStatus::Completed | StepStatus::Skipped) {
        return terminal();
    }
    let Some(mut voided) = step
        .live_stamps()
        .filter(|stamp| stamp.authority_id == signer.user.id && stamp.role == body.role)
        .max_by_key(|stamp| stamp.stamped_at)
        .cloned()
    else {
        return (
            StatusCode::NOT_FOUND,
            "no live signature of yours for this role",
        )
            .into_response();
    };
    if step
        .live_stamps()
        .filter(|stamp| stamp.same_stamp(&voided))
        .nth(1)
        .is_some()
    {
        return (
            StatusCode::CONFLICT,
            "the stored signatures do not identify one signing act",
        )
            .into_response();
    }
    let job = match state.jobs.get_job(&job_id).await {
        Ok(Some(job)) => job,
        Ok(None) => return (StatusCode::NOT_FOUND, "no such job").into_response(),
        Err(error) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
        }
    };
    let actor = boss_core::actor::ActorId::human(&signer.user.id);
    let stamp = state
        .publisher
        .stamp_with_actor(actor)
        .await
        .with_partition(job.partition);
    let marker_id = uuid::Uuid::new_v4();
    voided.voided_at = Some(stamp.timestamp);
    voided.voided_by_event = Some(marker_id);
    let voids = std::slice::from_ref(&voided);
    let Some(mut marker) = events::stamps_invalidated(&stamp, marker_id, &step, voids) else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            "withdrawal has no signature to record",
        )
            .into_response();
    };
    marker.payload["reason"] = serde_json::json!("withdrawn");
    marker.payload["withdrawn_by"] = serde_json::json!(signer.user.id);
    step.apply_voids(voids);
    let updated = stamp.event(events::STEP_UPDATED, events::step_state_payload(&step));
    if let Err(error) = signer.before_write() {
        return (StatusCode::UNAUTHORIZED, error.to_string()).into_response();
    }

    // Completion judges the same row version. Whichever update lands
    // first makes the other re-read and judge the remaining live stamps.
    match state
        .jobs
        .update_step_if_unchanged_at(&step, version, stamp.timestamp, &[updated, marker])
        .await
    {
        Ok(()) => StatusCode::OK.into_response(),
        Err(JobsError::TerminalStep { .. }) => terminal(),
        Err(JobsError::StepChanged { .. } | JobsError::JobChanged { .. }) => (
            StatusCode::CONFLICT,
            "step changed before the withdrawal. Read the step again.",
        )
            .into_response(),
        Err(JobsError::StepNotFound(_)) => (StatusCode::NOT_FOUND, "no such step").into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    }
}

/// Mark one still-open step `Skipped` for a terminal close, written only
/// over the row VERSION it was read at (backlogs e381689d, 6ec22d71). A
/// step another writer moved since the read — any column: a holder, a
/// note, metadata — is read again and skipped as it now stands, since a
/// skip decides nothing from the row's contents, so the fresh copy is
/// the same decision without erasing that write; and one that went
/// terminal in between needs no skip and records none, where the write
/// used to answer Ok over it while its `skipped` event was recorded
/// for a row that stayed completed. Bounded: a row that keeps moving
/// is left open.
///
/// A step it LEFT OPEN is the `Err`, naming the step and why (backlog
/// 0887d2a9). This returned nothing, and its doc said the catch-all
/// close "sees next pass" — but both callers close the packet whatever
/// the skip did, and the catch-all never judges a closed packet, so no
/// next pass came: a refused skip write, a re-read that failed, or three
/// attempts that kept losing were a warning in a log and a CLOSED packet
/// with an open step behind a success answer. Callers go through
/// [`skip_open_steps`], which refuses the end instead.
async fn skip_open_step<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    job_id: &boss_core::job::JobId,
    read: (Step, crate::port::StepVersion),
    terminal_stamp: &boss_core::publisher::EventStamp,
) -> Result<(), LeftOpen> {
    const ATTEMPTS: usize = 3;
    let (mut s, mut version) = read;
    for _ in 0..ATTEMPTS {
        if !matches!(
            s.status,
            StepStatus::Pending | StepStatus::Ready | StepStatus::Active
        ) {
            return Ok(());
        }
        let old = s.clone();
        s.status = StepStatus::Skipped;
        // OUTBOX (phase 2): the skip's state event records in the SAME
        // transaction as the row.
        let skip_event = terminal_stamp.event(events::STEP_UPDATED, events::step_state_payload(&s));
        match state
            .jobs
            .update_step_if_unchanged_at(&s, version, terminal_stamp.timestamp, &[skip_event])
            .await
        {
            Ok(()) => {
                // A terminal skip is the same landed transition as a step-door
                // skip: hand its abandoned time back only after the CAS wins
                // (design e1dba350). Completed history never enters this arm.
                crate::calendar_hook::after_step_written(
                    state.calendar.as_ref(),
                    &old,
                    &s,
                    &terminal_stamp.actor().to_string(),
                )
                .await;
                return Ok(());
            }
            Err(crate::port::JobsError::StepChanged { .. }) => {
                match state.jobs.get_step_versioned(&s.id).await {
                    Ok(Some(fresh)) => (s, version) = fresh,
                    Ok(None) => {
                        return Err(left_open(
                            job_id,
                            &s,
                            "it moved and then could not be found",
                        ));
                    }
                    Err(e) => {
                        return Err(left_open(
                            job_id,
                            &s,
                            &format!("it moved and reading it again failed ({e})"),
                        ));
                    }
                }
            }
            Err(e) => {
                let held = matches!(e, crate::port::JobsError::RecoveryHold(_));
                let left = left_open(job_id, &s, &format!("the skip write failed ({e})"));
                return Err(LeftOpen { held, ..left });
            }
        }
    }
    Err(left_open(
        job_id,
        &s,
        &format!("it kept changing under {ATTEMPTS} attempts to skip it"),
    ))
}

/// What a packet's end left open, in words that name each step, and
/// whether a recovery hold refused a skip. The hold refuses a re-send
/// too, so the close says when it lifts instead (backlog 0637287a).
pub(super) struct LeftOpen {
    pub(super) why: String,
    held: bool,
}

/// Why [`skip_open_step`] left `step` open, in words that name it —
/// logged here, and returned for the refusal that names it to the caller.
fn left_open(job_id: &boss_core::job::JobId, step: &Step, why: &str) -> LeftOpen {
    tracing::error!(job_id = %job_id, step_id = %step.id, why, "a packet's end could not skip its open step");
    LeftOpen {
        why: format!("step {} ({}) was left open: {why}", step.id, step.title),
        held: false,
    }
}

/// Skip every still-open step of a packet that is ending, through
/// [`skip_open_step`], and answer `Err` naming EVERY step left open
/// (backlog 0887d2a9). Each step is attempted, so a re-send has only
/// the ones named left to skip. The one loop both ends share — the
/// declared-terminal close, which refuses its close on `Err`, and the
/// job door's close/cancel, which refuses its answer.
pub(super) async fn skip_open_steps<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    job_id: &boss_core::job::JobId,
    steps: Vec<(Step, crate::port::StepVersion)>,
    terminal_stamp: &boss_core::publisher::EventStamp,
) -> Result<(), LeftOpen> {
    let mut left = Vec::new();
    let mut held = false;
    for read in steps {
        if let Err(one) = skip_open_step(state, job_id, read, terminal_stamp).await {
            held |= one.held;
            left.push(one.why);
        }
    }
    if left.is_empty() {
        Ok(())
    } else {
        Err(LeftOpen {
            why: left.join("; "),
            held,
        })
    }
}

/// The roles a claim's NOMINEE holds, as a station's capability reads
/// them (D1 of design 305cf4ce, backlog 5662d4b6). The caller's asserted
/// role plays no part: the caller is not who will hold the step. An
/// agent's is the `role` its agents row holds (`agent_row`, read for the
/// holder by id or alias). A person's are those of the station's roles
/// the roster names them a holder of — the roster answers holders by
/// role, not roles by holder. A roster that cannot answer refuses 503
/// (no evidence is not a pass); a stack with no roster knows a person to
/// hold none.
async fn nominee_roles<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    capability: &crate::stations::StationCapability,
    nominee: &str,
    agent_row: Option<&crate::agents::AgentRow>,
) -> Result<Vec<String>, Response> {
    if let Some(row) = agent_row {
        return Ok(row.role.iter().cloned().collect());
    }
    let Some(roster) = state.roster.as_deref() else {
        return Ok(Vec::new());
    };
    let mut held = Vec::new();
    for role in &capability.roles {
        match roster.active_holders(role).await {
            Ok(holders) if holders.iter().any(|h| h == nominee) => held.push(role.clone()),
            Ok(_) => {}
            Err(e) => {
                return Err((
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(serde_json::json!({
                        "error": "the roster could not say which of the station's roles \
                                  claimed_for holds",
                        "claimed_for": nominee,
                        "role": role,
                        "detail": e,
                    })),
                )
                    .into_response());
            }
        }
    }
    Ok(held)
}

/// The one id a claim's `claimed_for` names (the review of car
/// 611fbffd, S2), or the refusal that says why it names no one.
///
/// A registered agent by its id OR any login the agents registry maps
/// to it — resolved to the id, the spelling the login door signs its
/// claims with — else an active employee on the roster. The PG CAS
/// rewrites a stored alias only for its own claimant, so a login passed
/// through as the holder stayed the holder, and the hold, the event and
/// the marker named it too.
///
/// Anyone neither registry knows is refused 422, naming them: a claim
/// that starts someone's clock must start a real someone's. A registry
/// that cannot answer refuses too (500 / 503) — no evidence is not a
/// pass — and a stack with neither configured cannot say who anyone
/// is, so it admits no claim for someone else.
async fn resolve_nominee<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    named: &str,
) -> Result<String, Response> {
    if let Some(door) = state.agent_budget.as_ref() {
        let rows = door.agents.list().await.map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("agents registry could not answer for claimed_for {named}: {e}"),
            )
                .into_response()
        })?;
        if let Some(row) = rows
            .iter()
            .find(|a| a.id == named || a.aliases.iter().any(|l| l == named))
        {
            return Ok(row.id.clone());
        }
    }
    if let Some(roster) = state.roster.as_deref() {
        match roster.is_active_employee(named).await {
            Ok(true) => return Ok(named.to_string()),
            Ok(false) => {}
            Err(e) => {
                return Err((
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(serde_json::json!({
                        "error": "the roster could not say whether claimed_for names an \
                                  active employee",
                        "claimed_for": named,
                        "detail": e,
                    })),
                )
                    .into_response());
            }
        }
    }
    Err((
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(serde_json::json!({
            "error": "claimed_for names no one the agents registry or the roster knows",
            "claimed_for": named,
            "hint": "name a registered agent (by id or login) or an active employee by id",
        })),
    )
        .into_response())
}

/// What a step's start did on the calendar before its write: the
/// reservation it made, which a refused write hands back by id
/// (backlog 558396ff), or a hold it found already standing, which is
/// not this write's and is re-asserted if the write lands (the round-2
/// review of car 983696b5).
#[derive(Default)]
struct StartHold {
    reserved: Option<boss_core::calendar::ReservationId>,
    took_held: bool,
}

/// THE CALENDAR HALF OF A STEP'S START, before its write (design
/// 611fbffd, answered 2026-09-26). It ran only inside `update_step`, so
/// a Start moved to the claim door would silently have stopped
/// reserving the holder's time; for a day both doors called it. Once the
/// PUT's own start was refused (`active_holder::opens_by_put`) its call
/// could reserve nothing, and it was deleted (backlog e639899a (2)): the
/// claim door is the one caller, and the pin
/// `only_the_claim_door_starts_a_step_and_reserves` holds it so. `new`
/// is the row the write would store (its holder is whose time is held);
/// `actor` is recorded as the reservation's creator.
///
/// A hard conflict refuses the start with nothing stored — the 409 is
/// the `Err`. A no-op when no calendar is configured, the transition is
/// not a start, or the step lacks a complete schedule; a calendar that
/// errors is logged and the start proceeds, as it always has.
///
/// A CONFLICT IS FIRST SWEPT (backlog 868c2cf9). The rows that refuse
/// the start may be holds an attempt placed and was cut off before it
/// settled — this step's own, under its old schedule, or a Skipped
/// step's whose release never ran — and nothing else ever removes those.
/// Each one no step holds and no attempt can still settle is handed back
/// by id ([`crate::calendar_hook::release_abandoned_holds`]), and the
/// start reserves once more; what is left is a real conflict. `now` is
/// the request's own stamp, `stamp.timestamp`: wall time, because that is
/// the clock the calendar stamped each row's `created_at` with — not the
/// sim clock this service may run — and minted centrally by the publisher,
/// never a second wall reading of the handler's own (no-wallclock lint).
async fn start_hold<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    stamp: &boss_core::publisher::EventStamp,
    old: &Step,
    new: &Step,
    actor: &str,
) -> Result<StartHold, Response> {
    let calendar = state.calendar.as_ref();
    // One reservation call site, made at most twice: the pin
    // `only_the_claim_door_starts_a_step_and_reserves` counts it.
    let reserve = || crate::calendar_hook::apply_step_transition(calendar, old, new, actor);
    let mut outcome = reserve().await;
    if let Ok(crate::calendar_hook::HookOutcome::Conflict { existing_rows }) = &outcome {
        let jobs = &state.jobs;
        let swept = crate::calendar_hook::release_abandoned_holds(
            calendar,
            existing_rows,
            stamp.timestamp,
            actor,
            move |id| async move { jobs.get_step(&id).await.ok().flatten() },
        )
        .await;
        for reheld in swept.reheld {
            record_lost_hold(state, stamp, reheld).await;
        }
        if swept.released > 0 {
            outcome = reserve().await;
        }
    }
    match outcome {
        Ok(crate::calendar_hook::HookOutcome::Reserved(id)) => Ok(StartHold {
            reserved: Some(id),
            took_held: false,
        }),
        Ok(crate::calendar_hook::HookOutcome::AlreadyHeld) => Ok(StartHold {
            reserved: None,
            took_held: true,
        }),
        Ok(crate::calendar_hook::HookOutcome::Conflict { existing_rows }) => Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "calendar conflict",
                "step_id": new.id.to_string(),
                "existing": existing_rows,
            })),
        )
            .into_response()),
        Ok(_) => Ok(StartHold::default()),
        Err(e) => {
            tracing::warn!(error = %e, "calendar hook errored; proceeding with step write");
            Ok(StartHold::default())
        }
    }
}

/// The calendar half of a step write, AFTER it — `attempted` is the row
/// the write computed its hold from, and `stored` the row as the write
/// left it, `None` when it was refused. The claim door is its one
/// caller (backlog e639899a (2)); the claim CAS judges only status and
/// holder, so a schedule merged in between lands under it, and `stored`
/// is what says so (the review of car 611fbffd).
///
/// REFUSED: "nothing was written" must be true of the calendar too, so
/// the reservation this attempt made is handed back — that one and no
/// other, and not even that one when the start that refused this write
/// is Active on it; the row as stored decides (558396ff, 983696b5).
///
/// LANDED: the time is held as STORED
/// ([`crate::calendar_hook::settle_landed_start`]) — a start that landed
/// on a hold it did not place re-asserts it, and one that landed on a
/// schedule other than the one it reserved for hands that reservation
/// back and holds the stored time — and a skip releases the step's hold
/// only now. A lost hold either way is recorded (`jobs.step.hold_lost`,
/// 4bdb8150).
async fn settle_start_hold<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    stamp: &boss_core::publisher::EventStamp,
    hold: StartHold,
    old: &Step,
    attempted: &Step,
    stored: Option<&Step>,
    actor: &str,
) {
    let Some(stored) = stored else {
        if let Some(id) = hold.reserved {
            let jobs = &state.jobs;
            let sid = attempted.id;
            let reheld = crate::calendar_hook::release_after_refused_write(
                state.calendar.as_ref(),
                id,
                attempted,
                actor,
                move || async move { jobs.get_step(&sid).await.ok().flatten() },
            )
            .await;
            record_lost_hold(state, stamp, reheld).await;
        }
        return;
    };
    let reheld = crate::calendar_hook::settle_landed_start(
        state.calendar.as_ref(),
        old,
        hold.reserved,
        hold.took_held,
        attempted,
        stored,
        actor,
    )
    .await;
    record_lost_hold(state, stamp, reheld).await;
    crate::calendar_hook::after_step_written(state.calendar.as_ref(), old, stored, actor).await;
}

/// Record a hold a step lost, when the calendar hook reports one
/// (backlog 4bdb8150, the round-3 review of car 983696b5). The step
/// write already landed or was already refused, so there is no answer
/// left to change — the event is the record, stamped by this write
/// (its actor, instant and partition), and the dispatcher rule
/// `open-a-packet-when-a-step-loses-its-hold` turns it into a packet a
/// person reads. Until this, the loss was a `tracing::warn` and nothing
/// else. Any other outcome records nothing.
///
/// Best-effort, like the hook it reports on: a failure to record is
/// logged at ERROR, because it is the loss of the only record of a loss.
async fn record_lost_hold<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    stamp: &boss_core::publisher::EventStamp,
    outcome: crate::calendar_hook::HookOutcome,
) {
    let crate::calendar_hook::HookOutcome::HoldLost(lost) = outcome else {
        return;
    };
    let event = stamp.event(
        events::STEP_HOLD_LOST,
        events::step_hold_lost_payload(&lost),
    );
    if let Err(e) = state.jobs.record_events(std::slice::from_ref(&event)).await {
        tracing::error!(
            error = %e,
            step_id = %lost.step_id,
            "calendar: a step lost its hold and the event recording it was not written"
        );
    }
}

/// Close a Job because a *declared terminal* step reached
/// `Completed`. Mirrors the `compute_job_status`-driven close (same
/// JOB_UPDATED / JOB_STATUS_CHANGED / JOB_CLOSED events, same
/// closed_on anchoring) but is outcome-aware: it stamps
/// `metadata.outcome` and marks every still-non-terminal step
/// (`Pending` / `Ready` / `Active`) `Skipped` so the closed Job has no
/// dangling open work. No-ops if the Job is already terminal
/// (Cancelled / Draft) or already Closed.
///
/// The close itself is [`JobsRepository::close_job_at`]: it writes only
/// the fields a close owns and only while the row is still open
/// (backlog 29a7ea09), and its failure is returned rather than logged,
/// because the step write that called this has already committed and
/// its caller would otherwise be told the completion landed whole.
async fn close_job_on_terminal<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    job_id: &boss_core::job::JobId,
    outcome: &str,
    actor: &boss_core::actor::ActorId,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(), crate::port::JobsError> {
    let Some(mut job) = state.jobs.get_job(job_id).await? else {
        return Ok(());
    };
    if matches!(
        job.status,
        JobStatus::Closed | JobStatus::Cancelled | JobStatus::Draft
    ) {
        // Already terminal / not-yet-open — nothing to close.
        return Ok(());
    }

    let terminal_stamp = state
        .publisher
        .stamp_with_actor(actor.clone())
        .await
        .with_partition(job.partition);

    // Skip every still-non-terminal step. The Job is closing on its
    // terminal outcome; any Pending/Ready/Active step is now moot.
    //
    // A steps read the store could not answer stops the close (backlog
    // 140e7984): this was `if let Ok(..)`, so a failed read skipped
    // nothing and the close below went ahead — a CLOSED packet with its
    // open steps still open, which no re-send can repair, because a
    // re-send finds the packet closed and stops above. Refused here, the
    // packet stays open and the re-send its 500 asks for closes it whole.
    let steps = state.jobs.list_steps_versioned(job_id).await.map_err(|e| {
        crate::port::JobsError::Storage(format!(
            "reading its steps to skip the open ones failed, so it was not closed: {e}"
        ))
    })?;
    // A step the skip left open stops the close the same way (backlog
    // 0887d2a9): the skip used to log and return, and the close below
    // went ahead around the step it named. What to do about it is the
    // caller's to say, once ([`close_not_written`]).
    skip_open_steps(state, job_id, steps, &terminal_stamp)
        .await
        .map_err(|left| {
            let why = format!("{}, so it was not closed", left.why);
            if left.held {
                crate::port::JobsError::RecoveryHold(why)
            } else {
                crate::port::JobsError::Storage(why)
            }
        })?;

    let old_status = job.status;
    job.status = JobStatus::Closed;
    job.closed_on = Some(now.date_naive());
    // Stamp the terminal outcome onto the Job metadata so projections
    // / the SPA can render *why* the Job closed — and the precise
    // close instant beside the one-day-resolution `closed_on`
    // (`stamp_close_instant`, the one write shared by every close).
    if let serde_json::Value::Object(map) = &mut job.metadata {
        map.insert(
            "outcome".to_string(),
            serde_json::Value::String(outcome.to_string()),
        );
    } else {
        job.metadata = serde_json::json!({ "outcome": outcome });
    }
    stamp_close_instant(&mut job, &now);

    // OUTBOX (phase 2): the close's state event + markers record in
    // the SAME transaction as the row — the adapter builds the state
    // event from the post-close row, and these markers from it too.
    let markers = |job: &Job| {
        vec![
            terminal_stamp.event(
                events::JOB_STATUS_CHANGED,
                serde_json::json!({
                    "id": job.id.to_string(),
                    "old_status": old_status,
                    "new_status": JobStatus::Closed,
                }),
            ),
            terminal_stamp.event(
                events::JOB_CLOSED,
                serde_json::json!({
                    "id": job.id.to_string(),
                    "closed_on": job.closed_on,
                    "outcome": outcome,
                    // Which protocol closed. Present on all three emit
                    // sites so a rule can select the Workflow it cares
                    // about as data: the close marker otherwise names no
                    // kind, and every consumer had to fetch the Job to
                    // find out whether the event was even about them.
                    "kind": job.kind,
                    // Present on all three sites for the same reason `kind`
                    // is: a spawning rule can only name the packet it
                    // creates from a literal or from this payload.
                    "title": job.title,
                    // See the status-transition site above: the subject is
                    // the recurring packet's stable identity, and the only
                    // key a spawn rule can dedupe a repeating finding on.
                    "subject_id": boss_core::primitives::Subject::id(&job.subject),
                    // D7: surface the delegate-subjob back-link (if any) on
                    // the close marker so the jobs.subjob_resolve rule can
                    // gate `when` on it without fetching the Job. Null for
                    // an ordinary (non-delegated) Job.
                    "parent_step_id": job.metadata.get("parent_step_id"),
                }),
            ),
        ]
    };
    let closed_on = job.closed_on.unwrap_or_else(|| now.date_naive());
    state
        .jobs
        .close_job_at(
            job_id,
            closed_on,
            &close_owned_fields(&job),
            &terminal_stamp,
            &markers,
        )
        .await
        .map(|_| ())
}

/// The metadata keys a close OWNS, read off the closer's own copy of
/// the Job after it stamped them: the close instant (`closed_at`, from
/// [`stamp_close_instant`]) and the outcome, when the copy carries one.
/// Only these merge into the row ([`JobsRepository::close_job_at`]);
/// every other key stays as the row holds it at write time, so a key
/// another writer merged after this closer read the Job survives the
/// close (backlog 29a7ea09).
fn close_owned_fields(job: &Job) -> serde_json::Map<String, serde_json::Value> {
    ["closed_at", "outcome"]
        .into_iter()
        .filter_map(|key| {
            job.metadata
                .get(key)
                .map(|value| (key.to_string(), value.clone()))
        })
        .collect()
}

/// D6 ready marker — build the `step.ready.<kind>` event for a step
/// that just transitioned into `Ready`. Mirrors the `step.done.<kind>`
/// marker (informational duplicate of state already in STEP_UPDATED /
/// STEP_CREATED; the rebuilder ignores it). The dispatcher rule
/// registry subscribes to it the same way it subscribes to
/// `step.done.<kind>`; the D7 delegate-subjob spawn fork is its first
/// consumer. OUTBOX (phase 2): callers record the built event either
/// in the promoting write's transaction (re-eval) or via
/// `record_events` (the post-materialization pass).
///
/// The payload is shape-compatible with the `step.done` marker — same
/// `job_id` / `step_id` / `kind` / `subject_kind` / `subject_id` /
/// `metadata` keys — so handlers reuse the same `StepEvent` view. The
/// Subject identity comes from the parent `job` the caller already
/// holds, so no extra fetch.
/// Re-evaluate a Job's step readiness against its PINNED Workflow and
/// persist every promotion (Pending → Ready, with the `step.ready`
/// marker in the same transaction; Pending → Skipped). The single
/// persistence glue over `registry::reevaluate` — shared by step
/// updates (a status change flips downstream predicates) and Job
/// updates (a metadata write can flip a metadata-gated predicate; the
/// v3 ship-a-change `merged` marker was invisible without this,
/// aa9980c8).
///
/// Resolves the version the Job was OPENED under, not whatever is
/// active now. A Job materializes its steps once and keeps them;
/// evaluating those steps against a newer spec asks predicates about
/// steps the Job never had, and the length-guard then bails and the
/// Job stops advancing — silently, as a Job that simply never closes.
/// Two feedback Jobs were stranded exactly this way.
pub(super) async fn reevaluate_and_persist<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    job: &Job,
    actor: &boss_core::actor::ActorId,
) {
    if let Err(e) = reevaluate_reported(state, job, actor).await {
        tracing::warn!(job_id = %job.id, error = %e, "re-eval: the readiness pass did not complete");
    }
    if let Err(e) = reevaluate_open_frames(state, job, actor).await {
        tracing::warn!(job_id = %job.id, error = %e, "re-eval: the station frames' readiness pass did not complete");
    }
}

/// THE SAME WRITE WAKES THE PACKET'S STATION FRAMES (backlog 4d416279). A
/// frame's step can wait on the packet's metadata or on another of its
/// steps' hold, and a write to either completes no step, so only this pass
/// sees it: until 2026-12-17 such a step waited for the next completion on
/// the packet, whatever that was. The review transfer runs it too
/// (`release::settled`, backlog 74515a2c).
pub(super) async fn reevaluate_open_frames<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    job: &Job,
    actor: &boss_core::actor::ActorId,
) -> Result<(), String> {
    let Some(reg) = &state.kind_registry else {
        return Ok(());
    };
    let pinned = match reg.get_version(&job.kind, job.workflow_version).await {
        Ok(spec) => Some(spec),
        Err(crate::registry::WorkflowError::NotFound(_)) => None,
        Err(e) => {
            return Err(format!(
                "pinned Workflow {} v{} not resolvable: {e}",
                job.kind, job.workflow_version
            ));
        }
    };
    reevaluate_station_frames(state, job, pinned.as_ref(), actor).await
}

/// [`reevaluate_and_persist`], answering whether the pass COMPLETED.
///
/// An `Err` is a pass that could not read what it judges (the pinned
/// version, the steps) or could not persist a promotion it computed. A
/// pass still raced at its bound is also an error: the competing writer
/// may itself stop after committing its row, before running its settle.
///
/// The step PUT answers an `Err` as a 500 rather than the 204 it used to
/// give (backlog 17bf6f3e). A failed steps read here was a bare `return
/// false` — no log line at all — so a completion whose packet was never
/// re-evaluated was reported landed whole, the writer had no reason to
/// send it again, and the packet stayed open with its next step pending
/// forever: ops-request e8dd5479, 2026-10-09T04:01:20Z, whose log ends
/// at its `execute` completion.
///
/// THE PACKET JUDGED IS THE ONE THAT STANDS. `job` is the caller's copy,
/// often read before its own write, and it only names the packet and the
/// version to try first: the packet is read again after the steps, so what
/// is judged is never older than the steps it is judged with (backlog
/// e5c22ea7). A move to another version rewrites the packet and its steps
/// in one transaction, so the same version means the steps are that
/// version's, and another means this pass starts again under it (backlog
/// 3ea1f114).
pub(super) async fn reevaluate_reported<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    job: &Job,
    actor: &boss_core::actor::ActorId,
) -> Result<(), String> {
    let Some(reg) = &state.kind_registry else {
        return Ok(());
    };
    let stamp = state
        .publisher
        .stamp_with_actor(actor.clone())
        .await
        .with_partition(job.partition);
    let mut job = std::borrow::Cow::Borrowed(job);
    // Re-run while a promotion is refused (backlog 6ec22d71) or the packet
    // was moved under the pass.
    for _ in 0..SETTLE_PASSES {
        let spec = match reg.get_version(&job.kind, job.workflow_version).await {
            Ok(spec) => spec,
            // No active spec (ad-hoc / registry-less kind): nothing to
            // re-evaluate. The compute_job_status auto-close still
            // handles the all-steps-terminal case.
            Err(crate::registry::WorkflowError::NotFound(_)) => return Ok(()),
            Err(e) => {
                return Err(format!(
                    "pinned Workflow {} v{} not resolvable: {e}",
                    job.kind, job.workflow_version
                ));
            }
        };
        let (mut steps, versions) = steps_versioned(state, &job).await?;
        let stands = state
            .jobs
            .get_job(&job.id)
            .await
            .map_err(|e| format!("reading the packet failed: {e}"))?;
        if let Some(stands) = stands {
            let moved = stands.workflow_version != job.workflow_version;
            job = std::borrow::Cow::Owned(stands);
            if moved {
                continue;
            }
        }
        // `reevaluate` requires steps in spec order (sort_order == index);
        // the list read returns them sorted by sort_order, so the
        // invariant holds. Invariant (expose, don't swallow): a Job's live
        // step set must match its active Workflow spec, or `reevaluate`'s
        // length-guard bails and the Job can no longer advance. Surface it
        // loudly instead of silently stalling the Job.
        if spec.steps.len() != steps.len() {
            tracing::warn!(
                job_id = %job.id,
                kind = %job.kind,
                spec_len = spec.steps.len(),
                steps_len = steps.len(),
                "re-eval: live step count != active Workflow spec — \
                 readiness cannot advance this Job (its step graph \
                 is inconsistent with its Workflow)"
            );
        }
        let changed = crate::registry::reevaluate(&spec, &mut steps, &job.subject, &job.metadata);
        if !persist_promotions(state, &job, actor, &stamp, &steps, &versions, changed).await? {
            return Ok(());
        }
    }
    Err(readiness_unsettled(&job))
}

/// How many times a readiness pass is run over a packet that keeps
/// changing under it before the caller is told to ask again.
const SETTLE_PASSES: usize = 3;

fn readiness_unsettled(job: &Job) -> String {
    tracing::warn!(
        job_id = %job.id,
        "re-eval: steps kept changing under the promotion — readiness unsettled, caller must retry",
    );
    "steps kept changing under the promotion; readiness is not settled".into()
}

/// Judge the open frame `id` by `spec` until a pass has no promotion
/// refused. A pass whose promotion was refused because another writer
/// moved that row since the list read (backlog 6ec22d71) is run again
/// over the rows as they now stand: the promotion is re-judged there —
/// it may still hold, or the other writer may have finished the step —
/// rather than left to a later pass that a claim, a merge or a sign-off
/// never runs. Promotions that landed are not repeated: the next read
/// shows them done. Bounded, and a pass still refused at the bound is
/// logged and answered as an error.
///
/// EVERY PASS READS THE STEPS FIRST, THEN THE PACKET AND THE FRAME
/// (backlog e5c22ea7), as [`reevaluate_reported`] does: a pass that sees a
/// hand-off a return completed sees the packet that return was judged on,
/// or a later one, never the caller's older copy. A frame returned since
/// skipped what it left open, so there is nothing of it to judge.
async fn settle_frame<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    job: &Job,
    id: uuid::Uuid,
    spec: &crate::registry::WorkflowSpec,
    actor: &boss_core::actor::ActorId,
    stamp: &boss_core::publisher::EventStamp,
) -> Result<(), String> {
    for _ in 0..SETTLE_PASSES {
        let (mut steps, versions) = steps_versioned(state, job).await?;
        let Some(packet) = state
            .jobs
            .get_job(&job.id)
            .await
            .map_err(|e| format!("reading the packet failed: {e}"))?
        else {
            return Ok(());
        };
        let frames = state
            .jobs
            .station_frames(&job.id)
            .await
            .map_err(|e| format!("reading the station frames failed: {e}"))?;
        let Some(frame) = frames
            .iter()
            .find(|frame| frame.id == id && frame.returned.is_none())
        else {
            return Ok(());
        };
        let changed = crate::registry::reevaluate_station_frame(&packet, frame, spec, &mut steps)
            .map_err(|e| format!("station frame {id}: {e}"))?;
        if !persist_promotions(state, &packet, actor, stamp, &steps, &versions, changed).await? {
            return Ok(());
        }
    }
    Err(readiness_unsettled(job))
}

/// A configured admission duty belongs to the frame that admitted its
/// exact step ID. Only that frame's pinned version can say what the duty
/// must record, including when a finding is absent from the step.
async fn judge_admission_duty<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    job: Option<&Job>,
    step: &Step,
) -> Result<(), String> {
    use crate::duplicate_fold;

    let finds_duplicate = match step.spec_slug.as_deref() {
        Some(duplicate_fold::DUTY) => true,
        Some(crate::station_frames::PRIORITY_AND_TAGS_DUTY) => false,
        _ => return Ok(()),
    };
    let frames = state
        .jobs
        .station_frames(&step.job_id)
        .await
        .map_err(|e| format!("cannot read station frames for the admission duty: {e}"))?;
    let Some(frame) = frames
        .iter()
        .find(|frame| frame.admitted.step_ids.contains(&step.id))
    else {
        return Ok(());
    };
    let registry = state
        .kind_registry
        .as_ref()
        .ok_or("cannot read the registry for the admission duty")?;
    let workflow = crate::step_protocol::of_frame(registry.as_ref(), frame)
        .await
        .map_err(|e| e.to_string())?;
    if finds_duplicate {
        if !duplicate_fold::declared(&workflow)? {
            return Ok(());
        }
        let Some(named) = duplicate_fold::matched(step)? else {
            return Ok(());
        };
        let original = state
            .jobs
            .get_job(&named)
            .await
            .map_err(|e| format!("cannot read the packet this one duplicates: {e}"))?;
        let job = job.ok_or("cannot read the packet of the admission duty")?;
        duplicate_fold::takes(original.as_ref(), job)?;
        // ONE OF THEM STAYS. Judged here and not at the return, where the
        // duty is already completed and could name no other packet. Two
        // such duties completed in the same instant each miss the other.
        let mut seen = std::collections::HashSet::from([named]);
        let mut at = named;
        loop {
            let steps = state
                .jobs
                .list_steps(&at)
                .await
                .map_err(|e| format!("cannot read what packet {at} duplicates: {e}"))?;
            match duplicate_fold::last_match(&steps) {
                Some(next) if next == job.id => return Err(duplicate_fold::circular(named)),
                Some(next) if seen.insert(next) => at = next,
                _ => return Ok(()),
            }
        }
    }
    crate::station_frames::validate_admission_tag_completion(
        step,
        workflow
            .metadata
            .get(crate::tag_kinds::REQUIRED_ADMISSION_TAG_KINDS)
            .is_some(),
    )
}

/// THE FRAME'S OWN READINESS (backlog e922df39). A station frame's steps
/// are appended past the packet's own protocol, so [`reevaluate_reported`]
/// — which pairs steps against that protocol by slug — never pairs them,
/// and a frame step whose `ready_when` names another frame step stayed
/// pending after it was done: the review of d12a3b84 found the hand-off
/// fixture completing such a step straight from pending, which is the
/// only reason it passed. [`crate::registry::reevaluate_station_frame`]
/// judged exactly this, over the frame's admitted step ids and its
/// pinned version, and had no caller outside its tests.
///
/// Every OPEN frame is judged, each by its own pinned protocol, through
/// the same versioned read, compare-and-set write and outbox events as
/// the packet's own pass. A returned frame is skipped: its return skipped
/// whatever it left open. As with the frame return, steps of the
/// packet's own protocol pay nothing: with no step past `pinned` (the
/// packet's protocol, `None` for a kind with none) there can be no frame,
/// and the frame history is not read.
async fn reevaluate_station_frames<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    job: &Job,
    pinned: Option<&crate::registry::WorkflowSpec>,
    actor: &boss_core::actor::ActorId,
) -> Result<(), String> {
    let Some(reg) = &state.kind_registry else {
        return Ok(());
    };
    let own_steps = pinned.map_or(0, |spec| spec.steps.len());
    let steps = state
        .jobs
        .list_steps(&job.id)
        .await
        .map_err(|e| format!("reading the steps failed: {e}"))?;
    if !steps
        .iter()
        .any(|step| usize::try_from(step.sort_order).is_ok_and(|at| at >= own_steps))
    {
        return Ok(());
    }
    let frames = state
        .jobs
        .station_frames(&job.id)
        .await
        .map_err(|e| format!("reading the station frames failed: {e}"))?;
    let stamp = state
        .publisher
        .stamp_with_actor(actor.clone())
        .await
        .with_partition(job.partition);
    for frame in frames.iter().filter(|frame| frame.returned.is_none()) {
        // The version the frame was ADMITTED under, retired or not — the
        // frame's own pin, as the packet's pass reads the packet's.
        let spec = crate::step_protocol::of_frame(reg.as_ref(), frame)
            .await
            .map_err(|e| e.to_string())?;
        settle_frame(state, job, frame.id, &spec, actor, &stamp).await?;
        while answer_from_the_record(state, job, &frames, frame, &spec).await? {
            settle_frame(state, job, frame.id, &spec, actor, &stamp).await?;
        }
        if answer_for_the_intake(state, job, frame, &spec, &stamp).await? {
            settle_frame(state, job, frame.id, &spec, actor, &stamp).await?;
        }
    }
    Ok(())
}

/// Complete the next duty of `frame` its row or the packet's own record
/// answers ([`crate::admission_record`], backlog 4d416279), and say whether
/// it did. Signed as the jobs service and not as the caller, whose write
/// only opened the duty; the judge it was copied from, or the predicate
/// that held, is on the step.
///
/// The packet and its steps are read here, because the caller's copy may
/// be older than the change that makes an answer no longer stand, and the
/// write lands only while both still read so (review 2f18e2a1). One that
/// moved is read and judged again. An answer the packet has no room for is
/// not written, and its duty waits for a judge as any other.
async fn answer_from_the_record<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    job: &Job,
    frames: &[crate::station_frames::StationFrame],
    frame: &crate::station_frames::StationFrame,
    spec: &crate::registry::WorkflowSpec,
) -> Result<bool, String> {
    if !crate::admission_record::declares(spec) {
        return Ok(false);
    }
    let stamp = state
        .publisher
        .stamp_with_actor(crate::admission_record::machine())
        .await
        .with_partition(job.partition);
    for _ in 0..OWED_PASSES {
        let Some(packet) = state
            .jobs
            .get_job(&job.id)
            .await
            .map_err(|e| format!("reading the packet failed: {e}"))?
        else {
            return Ok(false);
        };
        let (steps, versions) = steps_versioned(state, job).await?;
        let Some((at, answer)) =
            crate::admission_record::answer(&packet, frames, frame, spec, &steps)
        else {
            return Ok(false);
        };
        let (step, facts) = completed_as_owed(&packet, &steps[at], answer, &stamp);
        let judged = crate::port::JudgedOn {
            packet: &packet,
            steps: &steps.iter().map(|step| step.id).zip(versions).collect(),
        };
        match state
            .jobs
            .complete_step_from_record_at(&step, judged, stamp.timestamp, &facts)
            .await
        {
            Ok(()) => return Ok(true),
            Err(
                crate::port::JobsError::JobChanged { .. }
                | crate::port::JobsError::StepChanged { .. },
            ) => {}
            Err(crate::port::JobsError::OverBudget(refused)) => {
                tracing::warn!(job_id = %job.id, step_id = %step.id, %refused,
                    "the answer on record does not fit; the duty waits for a judge");
                return Ok(false);
            }
            Err(e) => return Err(owed_failed(&step, &e)),
        }
    }
    Err(OWED_KEPT_MOVING.into())
}

/// How often a step the record answers is judged again after another writer
/// moved what it was judged on.
const OWED_PASSES: usize = 3;
const OWED_KEPT_MOVING: &str = "the step the record answers kept changing; it is not completed yet";

fn owed_failed(step: &Step, why: &crate::port::JobsError) -> String {
    format!(
        "completing step {} with the answer the record holds failed: {why}",
        step.id
    )
}

async fn steps_versioned<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    job: &Job,
) -> Result<(Vec<Step>, Vec<crate::port::StepVersion>), String> {
    Ok(state
        .jobs
        .list_steps_versioned(&job.id)
        .await
        .map_err(|e| format!("reading the steps failed: {e}"))?
        .into_iter()
        .unzip())
}

/// PURE: `step` completed with `answer` as `stamp`, and the events that
/// say so.
fn completed_as_owed(
    job: &Job,
    step: &Step,
    answer: serde_json::Map<String, serde_json::Value>,
    stamp: &boss_core::publisher::EventStamp,
) -> (Step, Vec<boss_core::event::Event>) {
    let mut step = step.clone();
    match step.metadata.as_object_mut() {
        Some(metadata) => metadata.extend(answer),
        None => step.metadata = serde_json::Value::Object(answer),
    }
    step.status = StepStatus::Completed;
    step.completed_on = Some(stamp.timestamp.date_naive());
    step.completed_at = Some(stamp.timestamp);
    step.completed_by = Some(stamp.actor().clone());
    let mut facts = vec![stamp.event(events::STEP_UPDATED, events::step_state_payload(&step))];
    facts.extend(events::step_completion_markers(
        stamp,
        Some(job),
        &step,
        None,
    ));
    (step, facts)
}

/// Complete the step a frame's intake answers, when one is owed
/// ([`crate::station_returns::intake_answer`], design 79a93644), and say
/// whether it did. The terminal that readies is completed by the rule
/// that completes every marker, which returns the frame.
///
/// Signed as the caller, whose write ended the intake or re-sent the one
/// that did; who decided is on the step. Judged against the row version
/// read, so a second writer completes nothing: it reads the step done.
async fn answer_for_the_intake<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    job: &Job,
    frame: &crate::station_frames::StationFrame,
    spec: &crate::registry::WorkflowSpec,
    stamp: &boss_core::publisher::EventStamp,
) -> Result<bool, String> {
    for _ in 0..OWED_PASSES {
        let (steps, versions) = steps_versioned(state, job).await?;
        let Some((at, answer)) = crate::station_returns::intake_answer(frame, spec, &steps)
            .map_err(|e| format!("station frame {}: {e}", frame.id))?
        else {
            return Ok(false);
        };
        let (step, facts) = completed_as_owed(job, &steps[at], answer, stamp);
        match state
            .jobs
            .update_step_if_unchanged_at(&step, versions[at], stamp.timestamp, &facts)
            .await
        {
            Ok(()) => return Ok(true),
            Err(crate::port::JobsError::StepChanged { .. }) => {}
            Err(e) => return Err(owed_failed(&step, &e)),
        }
    }
    Err(OWED_KEPT_MOVING.into())
}

/// The write half of a readiness pass: every step `changed` names is
/// persisted, each only over the row version the pass's read saw. Answers
/// whether a promotion was REFUSED because its row moved since that read
/// ([`crate::port::JobsError::StepChanged`]) — the caller's cue to run
/// another pass over the rows as they now stand (backlog 6ec22d71).
/// Any other failure is the `Err`, the first of them (the rest are still
/// attempted), so the caller can say the pass did not complete instead of
/// answering as if it had (backlog 17bf6f3e).
async fn persist_promotions<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    job: &Job,
    actor: &boss_core::actor::ActorId,
    stamp: &boss_core::publisher::EventStamp,
    steps: &[Step],
    versions: &[crate::port::StepVersion],
    changed: Vec<usize>,
) -> Result<bool, String> {
    let mut refused = false;
    let mut failed: Option<String> = None;
    for idx in changed {
        let changed_step = &steps[idx];
        // OUTBOX (phase 2): the promoted step's state event + D6 ready
        // marker (when it lands in `Ready` — lets dispatcher rules react
        // to a step *becoming eligible*, the delegate-subjob spawn fork
        // D7) record in the SAME transaction as the promotion.
        let mut reeval_events = vec![stamp.event(
            events::STEP_UPDATED,
            events::step_state_payload(changed_step),
        )];
        if changed_step.status == StepStatus::Ready && !changed_step.kind.is_empty() {
            reeval_events.push(build_step_ready_event(state, job, changed_step, actor).await);
        }
        // Judged against the row version the list read saw (backlogs
        // e381689d, 6ec22d71): a promotion computed before another
        // writer's claim, assignment or skip would otherwise write the
        // stale copy's holder back — or, over a row that went terminal,
        // record a `jobs.step.updated` the row refused.
        match state
            .jobs
            .update_step_if_unchanged_at(
                changed_step,
                versions[idx],
                stamp.timestamp,
                &reeval_events,
            )
            .await
        {
            Ok(()) => {}
            Err(crate::port::JobsError::StepChanged { .. }) => refused = true,
            Err(e) => {
                tracing::warn!(
                    job_id = %job.id,
                    step_id = %changed_step.id,
                    error = %e,
                    "re-eval: failed to persist promoted step",
                );
                failed.get_or_insert_with(|| {
                    format!(
                        "persisting the promotion of step {} failed: {e}",
                        changed_step.id
                    )
                });
            }
        }
    }
    match failed {
        Some(why) => Err(why),
        None => Ok(refused),
    }
}

/// The pinned protocol `step` belongs to ([`crate::step_protocol`]): the
/// packet's, or its station frame's (backlog 71bfc9f7). `None` when there
/// is none to read.
async fn step_protocol<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    job: Option<&Job>,
    step: &Step,
) -> Result<Option<crate::step_protocol::StepProtocol>, String> {
    let (Some(reg), Some(job)) = (&state.kind_registry, job) else {
        return Ok(None);
    };
    match crate::step_protocol::of_step(state.jobs.as_ref(), reg.as_ref(), job, step).await {
        Ok(protocol) => Ok(Some(protocol)),
        Err(e) if e.is_no_protocol() => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

fn protocol_unread(why: &str) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("reading the step's protocol failed: {why}"),
    )
        .into_response()
}

/// A GATE STAMPS A STEP ITS INTAKE HAS OPENED (backlog 71bfc9f7). The
/// refusal of a patch that puts a gate's stamp on a Testing frame's `test`
/// step ([`crate::testing_frame::stamps_unopened`]) while the frame's own
/// protocol says the step waits, naming what it waits on. `boss gate` and
/// the conductor refuse the launch themselves; here it holds for any
/// writer. A verdict completes only a step that is ready, so such a stamp
/// tests nothing and stands in the way of the launch that would.
async fn unopened_stamp_refusal<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    step: &Step,
    patch: &serde_json::Map<String, serde_json::Value>,
) -> Option<Response> {
    if !crate::testing_frame::stamps_unopened(step, patch) {
        return None;
    }
    let read: Result<Option<(String, Vec<String>)>, String> = async {
        let Some(job) = state.jobs.get_job(&step.job_id).await.map_err(|e| {
            format!(
                "reading packet {} failed, so its step is not written: {e}",
                step.job_id
            )
        })?
        else {
            return Ok(None);
        };
        let Some(protocol) = step_protocol(state, Some(&job), step)
            .await?
            .filter(|protocol| {
                protocol.frame.is_some() && crate::testing_frame::gate_answers_it(&protocol.spec)
            })
        else {
            return Ok(None);
        };
        let steps = state
            .jobs
            .list_steps(&step.job_id)
            .await
            .map_err(|e| e.to_string())?;
        match protocol
            .read(&job, &steps, &step.id)
            .map_err(|e| e.to_string())?
        {
            ProtocolReading::Waits { ready_when } => {
                let on = protocol.unfinished(&steps, &ready_when);
                Ok(Some((ready_when, on)))
            }
            ProtocolReading::Holds { .. } | ProtocolReading::Unpaired => Ok(None),
        }
    }
    .await;
    let (ready_when, waits_on) = match read {
        Ok(None) => return None,
        Ok(Some(waits)) => waits,
        Err(e) => return Some(protocol_unread(&e)),
    };
    let named: Vec<String> = waits_on.iter().map(|slug| format!("`{slug}`")).collect();
    Some(
        (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": format!(
                    "no gate starts for this packet yet: its `{}` step waits on {}",
                    crate::testing_frame::TEST,
                    if named.is_empty() { "its ready_when".into() } else { named.join(", ") }
                ),
                "step_id": step.id.to_string(),
                "waits_on": waits_on,
                "ready_when": ready_when,
                "hint": "the station's admission duties open the step; launch the gate once \
                         they have admitted the change",
            })),
        )
            .into_response(),
    )
}

/// What the PINNED protocol `step` belongs to says about it, read against
/// the packet as stored ([`crate::registry::read_step`]). `Unpaired` when
/// there is no protocol to read — no registry plumbed, no parent packet,
/// a kind the registry has no spec for — so such a step is judged
/// exactly as before (backlog 570e72bd). A failed read is an error, not
/// an `Unpaired`: a gate that cannot read its protocol does not open —
/// and that includes the packet itself, which `update_step` refuses to
/// go on without rather than handing this `None` (backlog 5186c5e1).
async fn protocol_reading<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    job: Option<&Job>,
    step: &Step,
) -> Result<ProtocolReading, String> {
    let Some(job) = job else {
        return Ok(ProtocolReading::Unpaired);
    };
    let Some(protocol) = step_protocol(state, Some(job), step).await? else {
        return Ok(ProtocolReading::Unpaired);
    };
    let steps = state
        .jobs
        .list_steps(&job.id)
        .await
        .map_err(|e| e.to_string())?;
    protocol
        .read(job, &steps, &step.id)
        .map_err(|e| e.to_string())
}

pub(super) async fn build_step_ready_event<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    job: &Job,
    step: &Step,
    actor: &boss_core::actor::ActorId,
) -> boss_core::event::Event {
    let stamp = state
        .publisher
        .stamp_with_actor(actor.clone())
        .await
        .with_partition(job.partition);
    events::step_ready_marker(&stamp, job, step)
}

#[cfg(test)]
mod claim_authority_tests {
    //! Who a step answers to at the claim door and at the native commit,
    //! over the table `audience::reading`, the station pull and the
    //! assignments display are each held to (design bc317d0f D3).
    use super::*;
    use crate::station_claim::{
        AuthenticatedSelectionIngress, NativeAuthorityObservation, PullExecutor,
        require_native_step_authority,
    };
    use boss_core::machine_gate::{MachineGate, Mode, Reading, RequestModeObservation, gated};
    use boss_policy_client::{FakePolicyClient, PolicyRule, Scope};
    use serde_json::json;
    use tower::ServiceExt;

    const LOGIN: &str = "caller@example.test";
    const USER_ROLE: &str = "engineering-agent";
    const ROW_ROLE: &str = "reviewing-agent";

    fn caller() -> (User, crate::agents::AgentRow) {
        let user = User {
            id: LOGIN.into(),
            role: USER_ROLE.into(),
            access_tier: boss_policy_client::AccessTier::Operator,
            territory_account_ids: vec![],
            direct_report_ids: vec![],
            department: None,
        };
        let row = serde_json::from_value(json!({
            "id": "agent-caller", "display_name": "Caller", "default_model": "opus-5-5",
            "model_class": "opus", "role": ROW_ROLE, "department": null,
            "hourly_budget_usd_micros": null, "max_concurrent_runs": null,
            "aliases": [LOGIN, "second-login@example.test"],
        }))
        .expect("an agents row");
        (user, row)
    }

    #[tokio::test]
    async fn a_wider_release_read_can_explain_but_cannot_reverse_a_refusal() {
        let accepted = explain_release_refusal(Ok(7), async || {
            panic!("an accepted decision does not need refusal wording")
        })
        .await;
        assert_eq!(accepted, Ok(7));

        let refused = explain_release_refusal(Err("first refusal".into()), async || Ok(7)).await;
        assert_eq!(refused, Err("first refusal".into()));

        let explained = explain_release_refusal(Err::<(), _>("first refusal".into()), async || {
            Err("refusal with next action".into())
        })
        .await;
        assert_eq!(explained, Err("refusal with next action".into()));
    }

    #[tokio::test]
    async fn separate_release_metadata_preserves_the_exact_reservation() {
        let (user, _) = caller();
        let bus = boss_testing::RecordingEventBus::new();
        let state = Arc::new(JobsApiState::minimal(
            Arc::new(crate::InMemoryJobs::new()),
            bus.clone(),
            DomainPublisher::new(bus as Arc<dyn EventBus>, "jobs"),
            Arc::new(FakePolicyClient::builder().build()),
            Arc::new(boss_clock_client::WallClockClient),
        ));
        let car = Job::new(
            "ship-a-change",
            boss_core::job::Subject::new("custom", "fixture"),
            "Release reservation fixture",
            &user.id,
            boss_core::job::Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 12, 15).unwrap(),
        );
        let mut release = Step::new(car.id, "task", "Release the change", 0);
        release.spec_slug = Some(crate::eligibility::RELEASE_STEP.into());
        release.metadata = json!({
            "hold": "independent release owed",
            "hold_sha": "1111111111111111111111111111111111111111",
            "operator_stop": true,
            "releaser": user.id,
        });
        let request = json!({"releaser": user.id});
        let expectation = review_reservation_expectation(
            &state,
            &user,
            &release,
            Some(&car),
            request.as_object().unwrap(),
        )
        .await
        .expect("preserving an existing reservation is allowed")
        .expect("the merge must still compare the exact Release row's authority");
        for key in ["hold", "hold_sha", "operator_stop", "releaser"] {
            assert_eq!(expectation[key], release.metadata[key]);
        }

        // A hold reworded or a stop added before the release lands only on
        // the brakes it was judged beside: a release in between lifted
        // them, and nothing would lift this one (backlog cb0edde1).
        for request in [
            json!({"hold": "David reads this first"}),
            json!({"operator_stop": "wait"}),
        ] {
            let fence = review_reservation_expectation(
                &state,
                &user,
                &release,
                Some(&car),
                request.as_object().unwrap(),
            )
            .await
            .expect("a step not yet released is still braked")
            .expect("the write must compare the brakes it was judged beside");
            assert_eq!(fence["hold"], release.metadata["hold"], "{request}");
            assert_eq!(fence["operator_stop"], true, "{request}");
        }

        // A genuine judged release can lift these brakes. Generic
        // metadata writes must preserve them even for the named holder.
        for request in [json!({"hold": null}), json!({"operator_stop": null})] {
            let refusal = review_reservation_expectation(
                &state,
                &user,
                &release,
                Some(&car),
                request.as_object().unwrap(),
            )
            .await
            .expect_err("only the judged release writer may lift Release brakes");
            assert_eq!(refusal.status(), StatusCode::CONFLICT);
        }

        // Nor does a server-side caller's own expectation stand in for
        // that judgement (review 7837c8b1, the mutant no test failed).
        use crate::port::JobsRepository as _;
        let policy = FakePolicyClient::builder()
            .allow(
                USER_ROLE,
                boss_policy_client::Action::Update,
                boss_policy_client::Resource::step(),
                boss_policy_client::Scope::All,
            )
            .build();
        let jobs = Arc::new(crate::InMemoryJobs::new());
        jobs.create_job(&car).await.unwrap();
        release.status = StepStatus::Active;
        jobs.add_step(&release).await.unwrap();
        let bus = boss_testing::RecordingEventBus::new();
        let served = Arc::new(JobsApiState::minimal(
            jobs.clone(),
            bus.clone(),
            DomainPublisher::new(bus as Arc<dyn EventBus>, "jobs"),
            Arc::new(policy),
            Arc::new(boss_clock_client::WallClockClient),
        ));
        let answer = patch_step_metadata_expecting(
            State(served),
            Path((car.id.to_string(), release.id.to_string())),
            CurrentUser(user.clone()),
            None,
            axum::http::HeaderMap::new(),
            Json(json!({"hold": null, "operator_stop": null})),
            StepMetadataExpectation {
                metadata: Some(crate::car_release::step_release_expectation(None)),
                release_version: None,
            },
        )
        .await;
        assert_eq!(answer.status(), StatusCode::CONFLICT);
        let body = axum::body::to_bytes(answer.into_body(), usize::MAX)
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("judged release door"), "{text}");
        let stored = jobs.get_step(&release.id).await.unwrap().unwrap();
        assert_eq!(stored.metadata, release.metadata);

        let unrelated = json!({"procedure_note": "independent release remains owed"});
        assert!(
            review_reservation_expectation(
                &state,
                &user,
                &release,
                Some(&car),
                unrelated.as_object().unwrap(),
            )
            .await
            .unwrap()
            .is_none()
        );
    }

    /// The mode reading only the machine gate can make.
    async fn observed_mode() -> RequestModeObservation {
        let captured = Arc::new(std::sync::Mutex::new(None));
        let sink = captured.clone();
        let app = axum::Router::new().route(
            "/health",
            axum::routing::get(
                move |mode: axum::Extension<RequestModeObservation>| async move {
                    *sink.lock().unwrap() = Some(mode.0);
                },
            ),
        );
        let gate = MachineGate::new(
            "jobs",
            &["/health"],
            Reading::new(Mode::Off, Default::default()),
        );
        gated(app, Arc::new(gate))
            .oneshot(
                axum::http::Request::builder()
                    .uri("/health")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        captured.lock().unwrap().take().expect("the gate observed")
    }

    fn observation(
        mode: RequestModeObservation,
        rules: &[PolicyRule],
    ) -> NativeAuthorityObservation {
        let (user, row) = caller();
        NativeAuthorityObservation {
            store_identity: Arc::new(()),
            request_id: uuid::Uuid::new_v4(),
            station_name: "engineering".into(),
            ingress: AuthenticatedSelectionIngress::from_credential(
                &crate::field_writer::CredentialedCaller {
                    principal: "machine:estate".into(),
                    actor_id: LOGIN.into(),
                    host: None,
                },
                mode,
            ),
            user,
            agents: vec![row],
            automations: vec![],
            rules: rules.to_vec(),
            overrides: vec![],
            observed_at: boss_policy_client::engine::expiry_now(),
            scope: JobScope::All,
            budget_hour: None,
            population: None,
        }
    }

    /// The door, asked by name and by a native pull, and the commit admit
    /// one set: the caller's own step, a step naming no role, and a role
    /// the caller holds. Only policy widens it. The pull's role clause
    /// reads the same set with no policy: it cannot ask for a grant.
    #[tokio::test]
    async fn the_claim_door_and_the_native_commit_admit_the_same_holders_and_roles() {
        let holders = [
            (None, false),
            (Some("agent-caller"), true),
            (Some(LOGIN), true),
            (Some("second-login@example.test"), true),
            (Some("agent-peer"), false),
            (Some(""), false),
        ];
        // (metadata, names a role, the caller holds it)
        let roles = [
            (json!({}), false, false),
            (json!({"authority_role": null}), false, false),
            (json!({"authority_role": 42}), false, false),
            (json!({"authority_role": ""}), false, false),
            (json!({"authority_role": " "}), true, false),
            (json!({"authority_role": USER_ROLE}), true, true),
            (json!({"authority_role": ROW_ROLE}), true, true),
            (json!({"authority_role": "finance"}), true, false),
        ];
        let assign = controls::UPDATE_STEP_ASSIGN;
        let grant = PolicyRule::new(USER_ROLE, assign.resource(), assign.action(), Scope::All);
        let mode = observed_mode().await;
        let (user, row) = caller();
        let pull = PullExecutor::from_user(&user, Some(&row));
        for rules in [vec![], vec![grant]] {
            let granted = !rules.is_empty();
            let mut policy = FakePolicyClient::builder();
            if granted {
                policy = policy.allow(USER_ROLE, assign.action(), assign.resource(), Scope::All);
            }
            let bus = boss_testing::RecordingEventBus::new();
            let state = JobsApiState::minimal(
                Arc::new(crate::InMemoryJobs::new()),
                bus.clone(),
                DomainPublisher::new(bus as Arc<dyn EventBus>, "jobs"),
                Arc::new(policy.build()),
                Arc::new(boss_clock_client::WallClockClient),
            );
            let native = observation(mode, &rules);
            for (assignee, own) in holders {
                for (metadata, named, held) in &roles {
                    let case = format!("assignee {assignee:?}, {metadata}, granted {granted}");
                    let mut step = Step::new(boss_core::job::JobId::new(), "task", "Work", 0);
                    step.assignee_id = assignee.map(str::to_owned);
                    step.metadata = metadata.clone();

                    let by_audience = own || !named || *held;
                    let admitted = by_audience || granted;
                    for native in [None, Some(&native)] {
                        let door = claimant_holds_authority_with_native(
                            &state,
                            &user,
                            Some(&row),
                            &step,
                            native,
                        )
                        .await;
                        assert_eq!(door.is_ok(), admitted, "door: {case}");
                        if let Err(refused) = door {
                            assert_eq!(refused.status(), StatusCode::FORBIDDEN, "{case}");
                        }
                    }

                    let commit = require_native_step_authority(
                        &native,
                        &step,
                        boss_policy_client::engine::expiry_now(),
                    );
                    assert_eq!(commit.is_ok(), admitted, "commit: {case}");
                    if let Ok(receipt) = commit {
                        assert_eq!(receipt["required"], json!(named), "{case}");
                        if *named {
                            assert_eq!(receipt["handed_to_actor"], json!(own), "{case}");
                            assert_eq!(receipt["role_matches"], json!(held), "{case}");
                            assert_eq!(
                                receipt["permission_checks"].as_array().unwrap().is_empty(),
                                by_audience,
                                "policy is asked only past the audience: {case}"
                            );
                        }
                    }

                    assert_eq!(
                        pull.refusal(&step.metadata, assignee, "opus-5-5", &Ok(None))
                            .is_none(),
                        by_audience,
                        "pull: {case}"
                    );
                }
            }
        }
    }
}
