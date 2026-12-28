//! NATS event subjects for the jobs domain.
//!
//! Two layers:
//!
//! - **State events** carry full row state and are what the
//!   audit_log → projection rebuild path consumes. Every Job or
//!   Step mutation emits exactly one: `JOB_CREATED`, `JOB_UPDATED`,
//!   `STEP_CREATED`, `STEP_UPDATED`. The payload is a serialized
//!   `Job` / `Step` — the rebuilder reproduces the projection by
//!   replaying these in audit_log id order. One exception carries a
//!   delta instead of a row: `JOB_CLOSED_OVER_BOUND`, the close of a
//!   packet too large for one event, which names the digest of the row
//!   it leaves. And `JOB_EVIDENCE_EXTERNALISED` carries the row with a
//!   fact beside it — the keys the repair door moved to the file store,
//!   which the rebuild checks against the originals they replaced.
//! - **Marker events** are informational signals for downstream
//!   consumers (dispatcher rule registry, UI badges, integrations).
//!   They duplicate state already in the sibling state event but
//!   give consumers a topic to filter on without payload matching.
//!   Rebuilder ignores them.

// State events — projections rebuild from these.
pub const JOB_CREATED: &str = "jobs.job.created";
pub const JOB_UPDATED: &str = "jobs.job.updated";
pub const STEP_CREATED: &str = "jobs.step.created";
pub const STEP_UPDATED: &str = "jobs.step.updated";
/// Station frame history is replayed from these events. The step
/// state of the same packet rides the ordinary step events.
pub const STATION_FRAME_PUSHED: &str = "jobs.job.station_frame_pushed";
pub const STATION_FRAME_POPPED: &str = "jobs.job.station_frame_popped";
/// The close of a packet whose whole row cannot ride one event (backlog
/// b96df4f8). A state event, but a DELTA, not a row: the close's own
/// fields — `status`, `closed_on`, and `merged`, the metadata keys the
/// close owns — beside `row_sha256` / `row_bytes`, the digest and size
/// of the whole post-close row ([`crate::packet_budget::row_digest`]):
/// the row the [`JOB_UPDATED`] would have carried, except that a
/// priority with a legacy word is digested as that word (`"standard"`
/// for 200), the spelling rows had when the first digests were taken.
/// The rebuild applies the delta to the row the log already built and
/// goes on either way: a result that does not hash to `row_sha256` is
/// warned by name and counted in the rebuild report's
/// `bounded_closes_unreproduced`, so a rebuild that finishes proves every
/// bounded close only when that count is zero. Staged only when that
/// [`JOB_UPDATED`] would encode over the outbox bound
/// (`crate::packet_budget::close_event`): 044b189b, ~984 KB, stood open
/// with every step terminal because its close re-emitted the whole row.
pub const JOB_CLOSED_OVER_BOUND: &str = "jobs.job.closed_over_bound";
/// A packet's large values moved to the file store by the repair door
/// (design 6ab85352 point 5, backlog 4f8783fb). A state event carrying
/// the WHOLE shrunken row, as [`JOB_UPDATED`] does, plus
/// [`crate::externalise::MOVED_KEY`], the metadata keys it moved, each
/// now holding the `{"$evidence": …}` reference to its original. The
/// rebuild applies the row as it applies [`JOB_UPDATED`] and judges it
/// with [`crate::externalise::judge`] against the row the log built
/// before it: each reference must name exactly the bytes of the value
/// it replaced, and no other key may move. The originals stay byte for
/// byte in the earlier state events.
pub const JOB_EVIDENCE_EXTERNALISED: &str = "jobs.job.evidence_externalised";
/// The executor kind a claim's `STEP_UPDATED` fact records for the
/// step's new HOLDER — `person`, `robot` or `automaton` (factory
/// taxonomy M1, backlog 3ff2ef60). Beside `_actor` in the `_` family
/// rather than in the step's metadata: it is a fact about the claim, the
/// row is unchanged by it (so replay rebuilds exactly what the CAS
/// wrote), and the resource rewrite of a claim's fact keeps `_` keys.
/// The holder, not the signer: a claim made FOR someone records the
/// kind of the one it was made for, while `_actor` names who made it.
pub const EXECUTOR_KIND_KEY: &str = "_executor_kind";
/// The owning agent-run of its own building activation (item 70192032).
/// Like the executor kind, this is a fact about the claim. It is not an
/// editable run edge on the step row.
pub(crate) const BUILDING_CLAIM_RUN_KEY: &str = "_building_claim_run";
const CLAIM_INTENT_KEY: &str = "_claim_intent";

/// Prepare the step state carried by a claim's [`STEP_UPDATED`] event.
/// An explicit intent belongs beside the signed actor, outside editable
/// step metadata. Ordinary claims retain their existing event shape.
///
/// The claim transaction owns authorization and admission. A writer that
/// admits explicit intent must supply it here and propagate encoding errors.
pub(crate) fn claim_fact_payload(
    step: &boss_core::job::Step,
    intent: crate::recovery_hold::ClaimIntent,
) -> Result<serde_json::Value, serde_json::Error> {
    let mut payload = serde_json::to_value(step)?;
    set_claim_fact_intent(&mut payload, intent)?;
    Ok(payload)
}

pub(crate) fn set_claim_fact_intent(
    payload: &mut serde_json::Value,
    intent: crate::recovery_hold::ClaimIntent,
) -> Result<(), serde_json::Error> {
    use crate::recovery_hold::ClaimIntent;
    use serde::ser::Error as _;

    let envelope = payload
        .as_object_mut()
        .ok_or_else(|| serde_json::Error::custom("claim fact is not a step object"))?;
    match intent {
        ClaimIntent::Ordinary => {
            envelope.remove(CLAIM_INTENT_KEY);
        }
        ClaimIntent::ResumeRecovery => {
            envelope.insert(CLAIM_INTENT_KEY.into(), serde_json::to_value(intent)?);
        }
    }
    Ok(())
}

/// The station a claim made through the per-step door
/// (`POST /api/jobs/{id}/steps/{sid}/claim`) took its step from, on that
/// claim's own `STEP_UPDATED` fact (backlog 2682c418) — the station the
/// claim named and the gate admitted, else the one its step is queued
/// at. Beside [`EXECUTOR_KIND_KEY`] for the same reasons: a fact about
/// the claim, not a change to the row. The claims fold reads it into the
/// same `station-claim` row a [`STATION_CLAIMED`] receipt makes, so a
/// robot's claim no longer reads `not-recorded`. Absent when the step is
/// queued at no station; `claim-next` does not write it, because its own
/// selection receipt already names the station.
pub const CLAIM_STATION_KEY: &str = "_station";
/// Stable row identity and the recorded resolution, shared by both claim doors.
pub const CLAIM_STATION_ID_KEY: &str = "_station_id";
pub const STATION_RESOLUTION_KEY: &str = "station_resolution";
pub const STATION_RESOLUTION_REASON_KEY: &str = "station_resolution_reason";
pub const STATION_RESOURCE_REFUSED: &str = "jobs.station.resource_refused";
pub const STATION_CLAIMED: &str = "jobs.station.claimed";
/// A station pull that found no ready step, at a station that serves an
/// Empty recheck (design ecc45bb1 Q1, item 2ae53ee2). Its payload carries
/// the Empty receipt's exact JSON as `receipt_json`, as a claim's does, so
/// a replay of the log restores the original the receipt door serves.
pub const STATION_PULL_EMPTY: &str = "jobs.station.pull_empty";
pub const STATION_SELECTION_EVIDENCE: &str = "jobs.station.selection_evidence";
/// Full step state plus the immutable first record and server receipt.
/// Unlike a marker, this event reconstructs both projections on replay.
pub const STEP_FIRST_RECORDED: &str = "jobs.step.first_recorded";
/// A STAMP DIED (design 87329a13, option C decided 2026-09-25): an edit
/// moved a stamped step's completion-relevant shape, and every stamp
/// still alive on it was voided — kept on the step, marked `voided_at` /
/// `voided_by_event`, never to count again. Payload `{job_id, step_id,
/// stale_roles, required_roles, voided}`, `voided` being the stamps as
/// voided. Recorded in the SAME transaction as the edit, and APPLIED by
/// the rebuild, which voids exactly the listed stamps — or, for an
/// event written before `voided` existed, every stamp alive on the row
/// at that point, which is what the edit that emitted it left stale.
/// It was a marker the rebuild ignored, and the merge door wrote it
/// best-effort in a transaction of its own, so nothing on the step said
/// a stamp had died and an A-B-A edit revived a withdrawn approval
/// (backlog c085256d).
pub const STEP_STAMPS_INVALIDATED: &str = "jobs.step.stamps_invalidated";
/// A WorkflowSpec version went live: an author's publish, a
/// `workflow-publish` Step's `publish_authored` dispatch, or a
/// bootstrap reconcile inserting/republishing a platform default.
/// Recorded by the registry adapter atomically with the workflows
/// row. Payload is the full published `WorkflowSpec` (with
/// `authoring_job_id` set to the meta-Job's id when a Job authored
/// it), matching what `rebuild_workflows` consumes to reconstruct
/// the projection.
pub const WORKFLOW_PUBLISHED: &str = "jobs.kind.published";
/// A draft row was appended to the registry (author saved, not live).
pub const WORKFLOW_DRAFT_SAVED: &str = "jobs.kind.draft_saved";
/// The active row of a kind was retired with no successor.
pub const WORKFLOW_RETIRED: &str = "jobs.kind.retired";
/// A draft row deleted before it ever went live (ebd7bb70): the
/// armed-draft hazard removed, with the discard on the record.
pub const WORKFLOW_DRAFT_DISCARDED: &str = "jobs.kind.draft_discarded";
/// A draft that met traffic and lost was set `rejected` (backlog
/// 50ded63d): kept for the packets pinned to it, never promotable.
/// Payload is the rejected `WorkflowSpec`.
pub const WORKFLOW_DRAFT_REJECTED: &str = "jobs.kind.draft_rejected";
/// A draft StepPlugin row was appended to the registry (author
/// saved, not live). Recorded by the registry adapter atomically
/// with the step_plugins row; payload is the full `StepPluginSpec`.
pub const STEP_PLUGIN_DRAFT_SAVED: &str = "jobs.step_plugin.draft_saved";
/// A StepPluginSpec version went live: the latest draft flipped to
/// active, retiring any prior active row. Payload is the promoted
/// `StepPluginSpec`.
pub const STEP_PLUGIN_PUBLISHED: &str = "jobs.step_plugin.published";
/// The active StepPlugin version of a kind was retired with no
/// successor. Payload is the retired `StepPluginSpec`.
pub const STEP_PLUGIN_RETIRED: &str = "jobs.step_plugin.retired";
/// A draft station row was appended to the registry (author saved,
/// not live). Recorded by the registry adapter atomically with the
/// stations row; payload is the full `StationSpec`.
pub const STATION_DRAFT_SAVED: &str = "jobs.station.draft_saved";
/// A parent routing declaration was saved as an immutable draft. The
/// event preserves the declaration and its author without activating it.
pub const STATION_ROUTING_DRAFT_SAVED: &str = "jobs.station.routing_draft_saved";
/// A factory seat revision was saved as an immutable draft (37e71bb1).
/// Payload `document` is the whole revision. No seat reads a draft, and
/// the recorded revisions in `factory_seat_revisions` do not include it.
pub const FACTORY_SEAT_DRAFT_SAVED: &str = "jobs.factory_seat.draft_saved";
/// A factory seat revision and its named draft digest were published together.
/// Payload includes the exact document and the draft event ID, and names the
/// approval packet and its approvers where one was judged (1bd241ef Q1).
pub const FACTORY_SEAT_PUBLISHED: &str = "jobs.factory_seat.published";
/// A validated parent routing publication was held for its protected destinations.
/// Payload names the exact draft event and the authoritative destination markers.
pub const STATION_ROUTING_PUBLICATION_HELD: &str = "jobs.station.routing_publication_held";
/// A parent's route set went live: the exact draft, naming no protected
/// destination, published by a platform-admin seat. Payload names the draft
/// event, parent and version; the newest version per parent is live.
pub const STATION_ROUTING_PUBLISHED: &str = "jobs.station.routing_published";
/// A `StationSpec` version went live: the latest draft flipped to
/// active, retiring any prior active row. Payload is the promoted
/// `StationSpec`.
pub const STATION_PUBLISHED: &str = "jobs.station.published";
/// The active station version of a name was retired with no
/// successor. Payload is the retired `StationSpec`.
pub const STATION_RETIRED: &str = "jobs.station.retired";
/// A cadence rule version went live — the platform bundle's seed
/// landing a declared row, or an operator's `POST
/// /api/cadence/rules/{name}/publish` (backlog 13d1fff3): any prior
/// active row of the name retired, the declared version inserted
/// active, in one transaction. Payload is the row written, as a
/// `CadenceRuleSpec`. Until 2026-09-18 the only writer of
/// `cadence_rules` was a migration and no event ever recorded a
/// schedule change; this is the log witnessing one.
pub const CADENCE_PUBLISHED: &str = "jobs.cadence.published";
/// The active cadence rule of a name was retired with no successor —
/// the schedule switched off by a verb (`boss cadence retire`).
/// Payload is the retired `CadenceRuleSpec`.
pub const CADENCE_RETIRED: &str = "jobs.cadence.retired";
/// A priority band version went live in `priority_bands`, published by
/// the platform seed from `infra/platform/priority-bands/` (backlog
/// 9ca42fe5, design 67f17da0 D2): any prior active row of the name
/// retired, the declared version inserted active, in one transaction.
/// Payload is the row written, as a `PriorityBandSpec`.
pub const PRIORITY_BAND_PUBLISHED: &str = "jobs.priority_band.published";

// Marker events — informational only; rebuild ignores them.
pub const JOB_STATUS_CHANGED: &str = "jobs.job.status_changed";
pub const STEP_COMPLETED: &str = "jobs.step.completed";
pub const STEP_SIGNED_OFF: &str = "jobs.step.signed_off";
/// A correction was appended beside a completed or skipped step
/// (`corrections`, design 4105b020): payload `{job_id, step_id, index,
/// correction}`. The fact of the correction; the job's row state rides
/// the sibling JOB_UPDATED in the same transaction, which is what the
/// rebuild replays, so the rebuild ignores this marker.
pub const STEP_CORRECTED: &str = "jobs.step.corrected";
/// An operator classified one frozen value of a packet for its executors'
/// START (`execution_inputs`, design e72dc7c9): payload `{job_id, index,
/// classification}`. The fact of the classification; the job's row state
/// rides the sibling JOB_UPDATED, which the rebuild replays.
pub const JOB_INPUT_CLASSIFIED: &str = "jobs.job.input_classified";
/// A packet was moved to another version of its protocol through the
/// re-pin door (`POST /api/jobs/{id}/convert`, design 7cf202a9 Q3):
/// payload `{job_id, from, to, by, at, reprojected: [{step, step_id,
/// changed, kept?}], inserted: [{step, step_id}]}` with the actor as
/// `_actor` — the same entry appended to the job's reserved `repins`
/// list. The fact of the move; the rows it changed ride the sibling
/// JOB_UPDATED / STEP_UPDATED / STEP_CREATED state events in the same
/// transaction, which is what the rebuild replays, so the rebuild
/// ignores this marker.
pub const JOB_REPINNED: &str = "jobs.job.repinned";
pub const JOB_CLOSED: &str = "jobs.job.closed";
/// A step that holds its time lost its calendar hold (backlog 4bdb8150,
/// the round-3 review of car 983696b5): the re-assertion after a racing
/// start found another reservation holding the assignee's time. Payload
/// `{job_id, step_id, assignee_id, window_start, window_end,
/// held_by_count, held_by}` — the scalars for a rule to bind, `held_by`
/// the reservation rows the calendar answered with. The only record of
/// the loss: nothing was refused, and the step row does not change, so
/// no state event carries it. The rule
/// `open-a-packet-when-a-step-loses-its-hold` opens the packet a person
/// reads. Rebuild ignores it.
pub const STEP_HOLD_LOST: &str = "jobs.step.hold_lost";
/// A quarantine pass found an ACTIVE Workflow that fails the viability
/// lint and retired it. Boot no longer emits this: it checks and logs
/// but never retires (`workflow_quarantine`).
/// The sibling state event is the registry's own
/// `jobs.kind.retired`; this marker is the loud one — it carries the
/// problems that condemned the row, so the log answers "why is this
/// kind gone?" without a re-lint. Rebuild ignores it.
pub const WORKFLOW_QUARANTINED: &str = "jobs.kind.quarantined";
/// A quarantine pass found an ACTIVE station that fails the viability
/// lint and retired it. Boot no longer emits this: it checks and logs
/// but never retires (`station_quarantine`, 2026-09-08). Same contract
/// as [`WORKFLOW_QUARANTINED`]: the sibling state event is the
/// registry's own `jobs.station.retired`, and this marker is the loud
/// one carrying the problems that condemned the row. Declared in
/// migration 120; nothing in the tree emits it today. Rebuild ignores
/// it.
pub const STATION_QUARANTINED: &str = "jobs.station.quarantined";
/// One firing of the packet-loss census (packet-loss.md Q3): the
/// network's conservation counts as a measured series, one event per
/// firing. A marker in the strict sense — it duplicates nothing and
/// projects nothing; the payload IS the datum, and lenses read the
/// series from the log instead of recomputing it. Rebuild ignores it.
pub const NETWORK_CENSUS: &str = "jobs.network.census";
/// One observation of the estate: what machines were actually there
/// when someone looked. Paired with the `nodes` registry, which says
/// what we MEANT to have — the difference between the two is the
/// finding (59ef456a).
pub const ESTATE_OBSERVED: &str = "jobs.estate.observed";
/// One estate comparison: declared vs observed for one observation.
/// The compare handler computes it, the comparison door records it,
/// and neither writes the registry — the difference stays a finding,
/// never a silent correction (59ef456a).
pub const ESTATE_COMPARED: &str = "jobs.estate.compared";

/// The state-event payload for a Step: the serialized struct plus a
/// top-level `step_id` — the same key every marker event uses.
///
/// The struct's own identity key serializes as `id`, the markers say
/// `step_id`, and the intersection of the two identifier sets over
/// the whole audit_log was measured EMPTY
/// (requirements-based-addressing.md, Constraints) — every
/// queue-drain metric joining creation to completion silently read
/// zero rows. One payload key ends the schism going forward;
/// historical rows stay as they were written.
/// The [`STEP_STAMPS_INVALIDATED`] event for stamps already voided on
/// `step` by [`boss_core::job::Step::void_stamps_if_moved`] under
/// `event_id` — built with that id, so every voided stamp's
/// `voided_by_event` names the event that lists it. `None` when nothing
/// was voided: the event means "these stamps died", not "someone wrote".
pub fn stamps_invalidated(
    stamp: &boss_core::publisher::EventStamp,
    event_id: uuid::Uuid,
    step: &boss_core::job::Step,
    voided: &[boss_core::job::SignOffStamp],
) -> Option<boss_core::event::Event> {
    if voided.is_empty() {
        return None;
    }
    let mut stale_roles: Vec<&str> = Vec::new();
    for st in voided {
        if !stale_roles.contains(&st.role.as_str()) {
            stale_roles.push(&st.role);
        }
    }
    let mut event = stamp.event(
        STEP_STAMPS_INVALIDATED,
        serde_json::json!({
            "job_id": step.job_id.to_string(),
            "step_id": step.id.to_string(),
            "stale_roles": stale_roles,
            "required_roles": step.sign_offs_required,
            "voided": voided,
        }),
    );
    event.id = event_id;
    Some(event)
}

/// Void the stamps an edit left behind and build the event that records
/// it, in one call — for a write that has its [`EventStamp`] in hand
/// when it learns the shape moved (the merge door and the re-pin, both
/// inside their adapter's transaction). The void is dated with the
/// stamp's instant, the instant of the edit's own state event.
///
/// [`EventStamp`]: boss_core::publisher::EventStamp
pub fn void_stamps_if_moved(
    stamp: &boss_core::publisher::EventStamp,
    shape_before: &str,
    step: &mut boss_core::job::Step,
) -> Option<boss_core::event::Event> {
    let id = uuid::Uuid::new_v4();
    let voided = step.void_stamps_if_moved(shape_before, stamp.timestamp, id);
    stamps_invalidated(stamp, id, step, &voided)
}

/// The marker events a step's move to Completed owes its consumers:
/// [`STEP_COMPLETED`], then `step.done.<kind>` for a step with a kind —
/// informational duplicates of state already in its STEP_UPDATED, which
/// the rebuild ignores. `job` is the step's packet, read before the
/// write; `None` when it could not be read, and the subject fields fall
/// back to "". `assured` is what the completion's assurance stood on.
///
/// ONE BUILDER, EVERY COMPLETER (backlog 7a49a749, CLAUDE.md 9a). The
/// step door built these inline, and the station frame's return —
/// which completes its hand-off step in its own transaction — built
/// neither, so a hand-off a frame returned never reached a `step.done`
/// rule or a `jobs.step.completed` handler.
pub fn step_completion_markers(
    stamp: &boss_core::publisher::EventStamp,
    job: Option<&boss_core::job::Job>,
    step: &boss_core::job::Step,
    assured: Option<&serde_json::Value>,
) -> Vec<boss_core::event::Event> {
    let mut completed = serde_json::json!({
        "job_id": step.job_id.to_string(),
        "step_id": step.id.to_string(),
    });
    // NOT a duplicate of row state, unlike the rest of this marker:
    // what the completion's assurance stood on — the request's
    // ticket, or the stamps named here — is a fact of this request
    // that no column holds (design 1ce67f7e). Present only for a
    // step that requires more than a session; the rebuild reads
    // nothing from it.
    if let (Some(assured), Some(payload)) = (assured, completed.as_object_mut()) {
        payload.insert("assured".into(), assured.clone());
    }
    let mut markers = vec![stamp.event(STEP_COMPLETED, completed)];

    // Dispatcher routing: rules in infra/dispatcher/rules/
    // listen on `step.done.<kind>` so each StepType's side
    // effects can be declared as a rule without a giant `match`
    // in the subscriber. Payload mirrors the simulator's
    // in-process SimEventBus shape so handlers don't fork by
    // source — subject_kind / subject_id come from the parent
    // Job so every handler has the Subject identity without an
    // extra fetch.
    if !step.kind.is_empty() {
        let (subject_kind, subject_id, workflow_kind, job_owner_id) = match job {
            Some(job) => (
                boss_core::primitives::Subject::kind(&job.subject).to_string(),
                boss_core::primitives::Subject::id(&job.subject).to_string(),
                job.kind.clone(),
                job.owner_id.clone(),
            ),
            None => (String::new(), String::new(), String::new(), String::new()),
        };
        markers.push(stamp.event(
            &format!("step.done.{}", step.kind),
            serde_json::json!({
                "job_id": step.job_id.to_string(),
                "step_id": step.id.to_string(),
                "kind": step.kind,
                "subject_kind": subject_kind,
                "subject_id": subject_id,
                // The parent job's kind, always present ("" when the
                // job could not be read, like the subject fields): a
                // `spec_slug` repeats across workflows, and the
                // ledger's projection `when` picks ONE workflow's step
                // out of `step.done.task` by this (backlog a40541cb).
                "workflow_kind": workflow_kind,
                // The parent job's owner ("" when unread): the
                // person a `notify_on_done` step's wait-is-over
                // signal reaches when the step names no role. The
                // step's own audience says who EXECUTES it — for a
                // pr-train that is the conductor since v2 — and the
                // one waiting on the packet is its owner. Without
                // this, v2 silenced every train's done: signal for
                // a week (backlog 58f0b536).
                "job_owner_id": job_owner_id,
                "completed_on": step.completed_on,
                "metadata": step.metadata,
                // `notify_on_done` and `spec_slug` are BOTH hoisted
                // to the payload root, and BOTH always present, for
                // one reason: the dispatcher expr binder resolves
                // flat top-level identifiers only, and an absent
                // identifier is a PredicateFailed → Retry →
                // dead-letter storm, not a quiet false.
                //
                // `notify_on_done` defaults false; the
                // notify-on-step-done-marked rule (migration 106)
                // matches it.
                //
                // `spec_slug` is the step's stable slug, defaulting
                // to "" when the step has none (an ad-hoc step, or
                // one materialized before the column existed). It is
                // WHICH step of a kind completed: every step of a
                // pr-train is `kind = "task"`, so `step.done.task`
                // alone cannot tell `merged` from `deployed` from
                // `ci`, and a rule that must — `spec_slug ==
                // "merged"` — reads it here rather than digging into
                // the nested `metadata` the binder cannot reach.
                "notify_on_done": step
                    .metadata
                    .get("notify_on_done")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                "spec_slug": step.spec_slug.clone().unwrap_or_default(),
            }),
        ));
    }
    markers
}

/// Build the shared ready event for a step the pinned protocol promoted.
pub(crate) fn step_ready_marker(
    stamp: &boss_core::publisher::EventStamp,
    job: &boss_core::job::Job,
    step: &boss_core::job::Step,
) -> boss_core::event::Event {
    let subject_kind = boss_core::primitives::Subject::kind(&job.subject).to_string();
    let subject_id = boss_core::primitives::Subject::id(&job.subject).to_string();
    stamp.event(
        &format!("step.ready.{}", step.kind),
        serde_json::json!({
            "job_id": step.job_id.to_string(),
            "step_id": step.id.to_string(),
            "kind": step.kind,
            "subject_kind": subject_kind,
            "subject_id": subject_id,
            // `workflow_kind` and `spec_slug` are hoisted to the
            // payload root, and BOTH always present, exactly as
            // `step.done.<kind>` hoists them and for the same reason:
            // the dispatcher expr binder resolves flat top-level
            // identifiers only, and an absent identifier is a
            // PredicateFailed → Retry → dead-letter storm, not a quiet
            // false.
            //
            // They are WHICH packet and WHICH step of it. The shared
            // `step.ready.task` topic carries every task step on the
            // board, so without these a "when this kind's step X
            // becomes ready" rule had no `when` it could write and had
            // to fetch the Job in a handler — which is what
            // `ops.file_tag_release` and `maintenance.chore.file_reds`
            // were written to do (backlog 4d53fae2, left by the
            // builder of 89c95245).
            //
            // `workflow_kind` is "" only when the parent Job could not
            // be read, like the subject fields above; `spec_slug` is
            // "" for a step that has none (ad-hoc, or materialized
            // before the column existed).
            "workflow_kind": job.kind,
            "spec_slug": step.spec_slug.clone().unwrap_or_default(),
            // The packet's TITLE, hoisted for the same reason (backlog
            // 77ac4f30, 2026-11-18): a rule that files work ABOUT the
            // packet — a design-doc's `fold` filing its fold build —
            // names it in words a person reads, and the binder cannot
            // fetch the Job to find them. Always present; the Job is.
            "job_title": job.title,
            // A step assigned BEFORE it became ready notifies its
            // assignee, not the role's on-call member — the handler
            // prefers a named assignee when the payload carries one.
            "assignee_id": step.assignee_id,
            "metadata": step.metadata,
        }),
    )
}

pub fn step_state_payload(step: &boss_core::job::Step) -> serde_json::Value {
    let mut v = serde_json::to_value(step).unwrap_or_default();
    if let Some(obj) = v.as_object_mut() {
        obj.insert(
            "step_id".to_string(),
            serde_json::Value::String(step.id.to_string()),
        );
    }
    v
}

/// A workflow-registry event, built inside the adapter that owns the
/// row transaction. Under 3P a protocol edit IS a network
/// configuration change (protocol-policy-publish.md, Constraints):
/// the registry's writes were the one un-evented path in boss-jobs,
/// which made "protocols as data the log witnesses" false. The actor
/// rides as `_actor` exactly as EventStamp injects it, so consumers
/// and the rebuild read one shape.
///
/// The stamp is wall-clock, minted here — sim time is retired from
/// the record (David, 2026-08-22, packet a7a4cae5). Same for every
/// builder below.
pub fn workflow_registry_event(
    kind: &str,
    actor: &boss_core::actor::ActorId,
    spec: &crate::registry::WorkflowSpec,
) -> boss_core::event::Event {
    workflow_registry_event_at(kind, actor, spec, boss_clock_client::wall_now())
}

/// A conditional publication records the clock supplied to its owning port.
pub fn workflow_registry_event_at(
    kind: &str,
    actor: &boss_core::actor::ActorId,
    spec: &crate::registry::WorkflowSpec,
    now: chrono::DateTime<chrono::Utc>,
) -> boss_core::event::Event {
    let payload =
        boss_core::publisher::inject_actor(serde_json::to_value(spec).unwrap_or_default(), actor);
    boss_core::event::Event::new("jobs", kind, payload, now)
}

/// The `jobs.kind.quarantined` marker: which Workflow row a
/// quarantine retired, and the lint problems that condemned it. Payload keys
/// mirror the registry events (`kind`, `version`, `label`) plus a
/// `problems` list in the same `{step, reason, message}` wire shape
/// `POST /api/workflows/_validate` returns, so one reader parses
/// both. Actor rides as `_actor` exactly as EventStamp injects it.
pub fn workflow_quarantined_event(
    actor: &boss_core::actor::ActorId,
    spec: &crate::registry::WorkflowSpec,
    problems: &[crate::workflow_lint::WorkflowLintError],
) -> boss_core::event::Event {
    let payload = boss_core::publisher::inject_actor(
        serde_json::json!({
            "kind": spec.kind,
            "version": spec.version,
            "label": spec.label,
            "problems": crate::workflow_lint::problems_json(problems),
        }),
        actor,
    );
    boss_core::event::Event::new(
        "jobs",
        WORKFLOW_QUARANTINED,
        payload,
        boss_clock_client::wall_now(),
    )
}

/// One packet-loss census firing — same contract as the quarantine
/// markers: built where the write happens, actor riding as `_actor`
/// exactly as EventStamp injects it. `counts` is the census payload
/// verbatim (the dispatcher handler computed it; this side only
/// stamps and records), so the field list lives in ONE place — the
/// handler that measures — rather than being re-declared here.
pub fn network_census_event(
    actor: &boss_core::actor::ActorId,
    counts: serde_json::Value,
) -> boss_core::event::Event {
    let payload = boss_core::publisher::inject_actor(counts, actor);
    boss_core::event::Event::new(
        "jobs",
        NETWORK_CENSUS,
        payload,
        boss_clock_client::wall_now(),
    )
}

/// One estate observation, recorded verbatim.
///
/// DUMB ON PURPOSE, exactly like the census: the honesty lives in the
/// thing that looked, and a door that second-guesses its instrument is
/// a second instrument.
pub fn estate_observed_event(
    actor: &boss_core::actor::ActorId,
    observation: serde_json::Value,
) -> boss_core::event::Event {
    let payload = boss_core::publisher::inject_actor(observation, actor);
    boss_core::event::Event::new(
        "jobs",
        ESTATE_OBSERVED,
        payload,
        boss_clock_client::wall_now(),
    )
}

/// One estate comparison, recorded verbatim — the same dumb-door
/// contract as the observation above: the handler computed it, this
/// only records what it was handed.
pub fn estate_compared_event(
    actor: &boss_core::actor::ActorId,
    comparison: serde_json::Value,
) -> boss_core::event::Event {
    let payload = boss_core::publisher::inject_actor(comparison, actor);
    boss_core::event::Event::new(
        "jobs",
        ESTATE_COMPARED,
        payload,
        boss_clock_client::wall_now(),
    )
}

/// The [`STEP_HOLD_LOST`] payload for `lost`, stamped by the step write
/// that found it (its actor, instant and partition). The scalars sit at
/// the top level because a rule binds only scalars (an array resolves
/// to `Absent` in the DSL); the rows the calendar answered with ride
/// whole in `held_by`, copied, not summarised.
pub fn step_hold_lost_payload(lost: &crate::calendar_hook::LostHold) -> serde_json::Value {
    serde_json::json!({
        "job_id": lost.job_id.to_string(),
        "step_id": lost.step_id.to_string(),
        "assignee_id": lost.subject.id,
        "window_start": lost.window.start.to_rfc3339(),
        "window_end": lost.window.end.to_rfc3339(),
        "held_by_count": lost.held_by.len(),
        "held_by": lost.held_by,
    })
}

/// A step-plugin registry event — same contract as
/// [`workflow_registry_event`], for the `step_plugins` table: built
/// inside the adapter that owns the row transaction, payload is the
/// serialized `StepPluginSpec` with the actor riding as `_actor`
/// exactly as EventStamp injects it.
pub fn step_plugin_registry_event(
    kind: &str,
    actor: &boss_core::actor::ActorId,
    spec: &crate::step_plugins::StepPluginSpec,
) -> boss_core::event::Event {
    let payload =
        boss_core::publisher::inject_actor(serde_json::to_value(spec).unwrap_or_default(), actor);
    boss_core::event::Event::new("jobs", kind, payload, boss_clock_client::wall_now())
}

/// A station registry event — same contract as
/// [`workflow_registry_event`], for the `stations` table: built
/// inside the adapter that owns the row transaction, payload is the
/// serialized `StationSpec` with the actor riding as `_actor`
/// exactly as EventStamp injects it.
pub fn station_registry_event(
    kind: &str,
    actor: &boss_core::actor::ActorId,
    spec: &crate::stations::StationSpec,
) -> boss_core::event::Event {
    let payload =
        boss_core::publisher::inject_actor(serde_json::to_value(spec).unwrap_or_default(), actor);
    boss_core::event::Event::new("jobs", kind, payload, boss_clock_client::wall_now())
}

/// A cadence registry event — same contract as
/// [`workflow_registry_event`], for the `cadence_rules` table: built
/// inside the adapter that owns the row transaction, payload is the
/// serialized `CadenceRuleSpec` with the actor riding as `_actor`
/// exactly as EventStamp injects it.
pub fn cadence_registry_event(
    kind: &str,
    actor: &boss_core::actor::ActorId,
    spec: &crate::cadence::CadenceRuleSpec,
) -> boss_core::event::Event {
    let payload =
        boss_core::publisher::inject_actor(serde_json::to_value(spec).unwrap_or_default(), actor);
    boss_core::event::Event::new("jobs", kind, payload, boss_clock_client::wall_now())
}

#[cfg(test)]
mod payload_tests {
    use super::step_state_payload;
    use boss_core::job::{JobId, Step};

    #[test]
    fn ordinary_claim_fact_preserves_the_step_payload_without_promoting_metadata() {
        let mut step = Step::new(JobId::new(), "task", "Take work", 0);
        step.metadata = serde_json::json!({"_claim_intent": "resume_recovery"});
        let payload =
            super::claim_fact_payload(&step, crate::recovery_hold::ClaimIntent::Ordinary).unwrap();
        assert_eq!(payload, serde_json::to_value(&step).unwrap());
        assert!(payload.get("_claim_intent").is_none());
    }

    #[test]
    fn explicit_recovery_claim_fact_keeps_its_intent_through_the_claim_rewrite() {
        use crate::recovery_hold::ClaimIntent;
        use boss_core::job::StepStatus;
        use boss_core::publisher::EventStamp;

        let mut step = Step::new(JobId::new(), "task", "Take work", 0);
        step.status = StepStatus::Active;
        step.metadata = serde_json::json!({"_claim_intent": "untrusted metadata"});
        let payload = super::claim_fact_payload(&step, ClaimIntent::ResumeRecovery).unwrap();
        assert_eq!(payload["_claim_intent"], "resume_recovery");
        assert_eq!(
            serde_json::from_value::<Step>(payload.clone()).unwrap(),
            step
        );

        let stamp = EventStamp::new("jobs", "emp-builder".parse().unwrap());
        let fact = stamp.event(super::STEP_UPDATED, payload);
        step.metadata["reservation_example"] = serde_json::json!("stored by claim");
        let rewritten =
            crate::flow_resources::state_events(std::slice::from_ref(&fact), &step, &stamp)
                .unwrap();
        assert_eq!(rewritten.len(), 1);
        assert_eq!(rewritten[0].id, fact.id);
        assert_eq!(rewritten[0].payload["_actor"], fact.payload["_actor"]);
        assert_eq!(rewritten[0].payload["_claim_intent"], "resume_recovery");
        assert_eq!(
            serde_json::from_value::<Step>(rewritten[0].payload.clone()).unwrap(),
            step
        );
    }

    #[test]
    fn state_payloads_carry_the_marker_key() {
        let step = Step::new(JobId::new(), "task", "Do it", 0);
        let p = step_state_payload(&step);
        assert_eq!(
            p["step_id"], p["id"],
            "state events and marker events must agree on the step's identity key"
        );
        assert_eq!(p["step_id"], step.id.to_string().as_str());
    }
}
