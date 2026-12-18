//! Preparation and validation of evidence-only receipts (design a0951d90 Q1).
//! The jobs service retains authority to issue a receipt or act on it.

use std::collections::BTreeMap;
use std::time::Duration;

use boss_core::event::Event;
use boss_core::job::{Assurance, Job, JobId, JobStatus, Step, StepId, StepStatus};
use boss_core::publisher::EventStamp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::EDGE_KEY;
use crate::agent_budget::RUN_KIND;
use crate::car_release::BUILDING_SLUG;
use crate::execution_inputs::sha256_hex;
use crate::gate_handoff;
use crate::port::{JobFilter, JobScope, JobsRepository};
use crate::registry::{WorkflowSpec, reevaluate, steps_diverged_from_spec};

const SCHEMA: u8 = 1;
/// The longest reason a receipt holds; the report holds the rest.
pub const MAX_REASON_BYTES: usize = 1024;

/// Building result and terminal for evidence-only runs (design a0951d90 Q1).
pub const EVIDENCE_RESULT: &str = "evidence-only";
pub const EVIDENCE_TERMINAL: &str = "evidence-recorded";
pub const ACCEPTANCE_CONTRACT: &str = "agent-run-evidence-acceptance-v1";

/// A public completion cannot substitute for the service transaction,
/// even if the caller supplies a receipt with the right shape and digest.
/// Other building results still use their existing completion routes.
pub(crate) struct EvidenceAcceptance;

#[async_trait::async_trait]
impl crate::completion_contract::CompletionContract for EvidenceAcceptance {
    async fn validate(
        &self,
        job: &Job,
        step: &Step,
        _actor: &boss_policy_client::User,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            job.kind == RUN_KIND
                && step.spec_slug.as_deref() == Some(BUILDING_SLUG)
                && step.metadata["result"].as_str() != Some(EVIDENCE_RESULT),
            "evidence-only completion requires the jobs-service receipt acceptance transaction"
        );
        Ok(())
    }
}

/// Schema 1 candidate. Issuance requires an authorized service commit.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct EvidenceReceipt<'a> {
    schema: u8,
    run: Uuid,
    parent_job: Uuid,
    parent_step: Uuid,
    reason: &'a str,
    report_sha256: String,
}

/// State of the authoritative lookup for competing edges outside the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryEvidence {
    Absent,
    Present,
    Unread,
}

/// Counts describe matching records, not pages. A null count names an
/// unread source rather than asserting there were no matches there.
#[derive(Debug, Serialize)]
struct DeliverySource {
    count: Option<i64>,
}

/// A read-only observation, which fences nothing. The acceptance
/// ([`JobsRepository::accept_evidence_receipt_at`]) takes its own counts
/// inside its transaction, under the run's fence.
#[derive(Debug, Serialize)]
pub struct DeliveryLookup {
    run: boss_core::job::JobId,
    pub evidence: DeliveryEvidence,
    sources: BTreeMap<&'static str, DeliverySource>,
    unread: Vec<&'static str>,
}

pub(crate) fn is_open_builder(run: &Job) -> bool {
    run.kind == RUN_KIND
        && run.status == JobStatus::Open
        && !run.id.inner().as_uuid().is_nil()
        && run.metadata["profile"].as_str() == Some("builder")
        && !recorded(&run.metadata["outcome"])
}

/// Look up the run's delivery using the packet store and the retained
/// state events. Any confirmed match proves presence, even if another
/// source is unavailable. This performs no write and issues no receipt
/// (design e1f267d2).
pub async fn classify_delivery(jobs: &impl JobsRepository, run: &Job) -> DeliveryLookup {
    let deadline = tokio::time::Instant::now() + DELIVERY_READ_BUDGET;
    let (cars, car_history, gate_runs) = tokio::join!(
        tokio::time::timeout_at(deadline, count_packets(jobs, run, crate::regions::CAR_KIND)),
        tokio::time::timeout_at(
            deadline,
            jobs.count_builder_history(crate::regions::CAR_KIND, &run.id, run.partition, deadline),
        ),
        tokio::time::timeout_at(
            deadline,
            count_packets(jobs, run, crate::regions::GATE_RUN_KIND)
        ),
    );
    DeliveryCounts {
        cars: cars.ok().flatten(),
        car_history: car_history.ok().and_then(Result::ok),
        gate_runs: gate_runs.ok().flatten(),
    }
    .judge(run)
}

/// How long the delivery sources may take together before one that has
/// not answered is unread.
pub(crate) const DELIVERY_READ_BUDGET: Duration = Duration::from_secs(5);

/// What each source outside the run answered; `None` is a source that
/// was not read. One judgement for the read-only lookup and for the
/// acceptance, which counts the same sources under its own locks.
#[derive(Debug, Default)]
pub(crate) struct DeliveryCounts {
    pub cars: Option<i64>,
    pub car_history: Option<i64>,
    pub gate_runs: Option<i64>,
}

impl DeliveryCounts {
    pub(crate) fn judge(self, run: &Job) -> DeliveryLookup {
        let readings = [
            ("cars", self.cars),
            ("car_history", self.car_history),
            ("gate_runs", self.gate_runs),
            ("run_receipt", count_run_receipt(run)),
        ]
        .map(|(source, count)| (source, count.filter(|count| *count >= 0)));
        let unread: Vec<_> = readings
            .iter()
            .filter_map(|(source, count)| count.is_none().then_some(*source))
            .collect();
        let evidence = if readings
            .iter()
            .any(|(_, count)| count.is_some_and(|count| count > 0))
        {
            DeliveryEvidence::Present
        } else if unread.is_empty() {
            DeliveryEvidence::Absent
        } else {
            DeliveryEvidence::Unread
        };
        DeliveryLookup {
            run: run.id,
            evidence,
            sources: readings
                .into_iter()
                .map(|(source, count)| (source, DeliverySource { count }))
                .collect(),
            unread,
        }
    }
}

async fn count_packets(jobs: &impl JobsRepository, run: &Job, kind: &str) -> Option<i64> {
    let filter = JobFilter {
        kind: Some(kind.into()),
        metadata_contains: Some(json!({ EDGE_KEY: run.id })),
        partition: Some(run.partition),
        scope: JobScope::All,
        ..JobFilter::default()
    };
    // The repository's zero limit returns the total of the filtered
    // set before pagination, including closed packets and old matches.
    let (page, total) = jobs.list_jobs(&filter, 0, 0).await.ok()?;
    (page.is_empty() && total >= 0).then_some(total)
}

fn count_run_receipt(run: &Job) -> Option<i64> {
    // The handoff stamp is verified against the exact retained
    // submission at write time. Its branch and full commit are the
    // verified source record, not whatever a mutable branch names today.
    if let Some(stamp) = gate_handoff::stamp_for(&run.metadata, &run.id.to_string()) {
        let has_branch = stamp["branch"]
            .as_str()
            .is_some_and(|branch| !branch.trim().is_empty());
        let has_head = stamp["sha"].as_str().is_some_and(|head| {
            head.len() == 40 && head.bytes().all(|byte| byte.is_ascii_hexdigit())
        });
        return (has_branch && has_head).then_some(1);
    }
    // A tenant check alone does not confirm its recorded branch on the
    // forge. A malformed handoff also cannot establish absence.
    (!recorded(&run.metadata[gate_handoff::KEY]) && !recorded(&run.metadata["tenant_receipt"]))
        .then_some(0)
}

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum PrepareReceiptError {
    #[error("evidence receipt requires an open builder run")]
    InvalidRun,
    #[error("evidence receipt requires one active, undecided building step")]
    InvalidBuildingStep,
    #[error("the run's pinned published protocol does not lead to an evidence-recorded terminal")]
    ProtocolIneligible,
    #[error("current parent claim does not match the run's retained claim")]
    ParentClaimMismatch,
    #[error("competing delivery records could not be ruled out")]
    DeliveryUnread,
    #[error("delivery or gate handoff already recorded")]
    DeliveryConflict,
    #[error("evidence receipt requires a nonblank persisted report")]
    InvalidReport,
    #[error("reason must be nonblank and at most 1024 UTF-8 bytes")]
    InvalidReason,
}

/// Prepare, without writing, from a complete service snapshot of the run,
/// its steps, and its independently loaded parent claim. `delivery` covers
/// cars, gates and delivery receipts stored outside the run. Supply the
/// run's registered workflow pin. The issuer is
/// [`JobsRepository::accept_evidence_receipt_at`], which commits against
/// the same pin, report and claim with competing writes fenced; its
/// caller authenticates the actor.
pub fn prepare_receipt<'a>(
    run: &Job,
    workflow: &WorkflowSpec,
    run_steps: &[Step],
    parent: &Job,
    parent_step: &Step,
    delivery: DeliveryEvidence,
    reason: &'a str,
) -> Result<EvidenceReceipt<'a>, PrepareReceiptError> {
    use PrepareReceiptError as Error;

    let run_id = *run.id.inner().as_uuid();
    if !is_open_builder(run) {
        return Err(Error::InvalidRun);
    }
    let mut building_steps = run_steps
        .iter()
        .filter(|step| step.spec_slug.as_deref() == Some(BUILDING_SLUG));
    let building = building_steps.next().ok_or(Error::InvalidBuildingStep)?;
    if building.status != StepStatus::Active
        || building_steps.next().is_some()
        || run_steps
            .iter()
            .any(|step| step.job_id != run.id || !step.metadata.is_object())
    {
        return Err(Error::InvalidBuildingStep);
    }
    if !parent_claim_matches(run, parent, parent_step) {
        return Err(Error::ParentClaimMismatch);
    }
    let result = &building.metadata["result"];
    if delivery == DeliveryEvidence::Present
        || [
            gate_handoff::KEY,
            "gate_run",
            "gate_request",
            "car",
            "tenant_receipt",
        ]
        .iter()
        .any(|key| recorded(&run.metadata[*key]))
        || recorded(&run.metadata["review"]["verdict"])
        || run_steps
            .iter()
            .any(|step| recorded(&step.metadata["gate_run"]))
        || recorded(&building.metadata["delivered"])
        || matches!(
            result.as_str(),
            Some("gated" | gate_handoff::HANDED | "delivered")
        )
    {
        return Err(Error::DeliveryConflict);
    }
    if delivery == DeliveryEvidence::Unread {
        return Err(Error::DeliveryUnread);
    }
    if recorded(result) {
        return Err(Error::InvalidBuildingStep);
    }
    check_pinned_protocol(run, workflow, run_steps)?;
    let report = run.metadata["report"]
        .as_str()
        .filter(|report| !report.trim().is_empty())
        .ok_or(Error::InvalidReport)?;
    if !valid_reason(reason) {
        return Err(Error::InvalidReason);
    }
    Ok(EvidenceReceipt {
        schema: SCHEMA,
        run: run_id,
        parent_job: *parent.id.inner().as_uuid(),
        parent_step: *parent_step.id.inner().as_uuid(),
        reason,
        report_sha256: sha256_hex(report.as_bytes()),
    })
}

/// The terminal's field that carries the accepted receipt.
pub const RECEIPT_FIELD: &str = "evidence_receipt";

/// What a caller asks the jobs service to accept: the run, the exact
/// parent step it claimed, the digest of the stored report the caller
/// means, and why no delivery exists (design a0951d90 Q1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptanceRequest {
    pub run: JobId,
    pub parent_job: JobId,
    pub parent_step: StepId,
    pub reason: String,
    pub report_sha256: String,
    /// The id of the resource claim `building` holds, as the executor read
    /// it at its own claim. Required when one is held, as for every write
    /// that ends a claim ([`crate::flow_resources::EXIT_CLAIM_KEY`]).
    pub resource_claim: Option<String>,
}

impl AcceptanceRequest {
    fn is_recorded_as(&self, receipt: &Value) -> bool {
        EvidenceReceipt::deserialize(receipt).is_ok_and(|receipt| {
            receipt.schema == SCHEMA
                && receipt.run == *self.run.inner().as_uuid()
                && receipt.parent_job == *self.parent_job.inner().as_uuid()
                && receipt.parent_step == *self.parent_step.inner().as_uuid()
                && receipt.reason == self.reason
                && receipt.report_sha256 == self.report_sha256
        })
    }
}

/// The answer to an [`AcceptanceRequest`]. Only `Accepted` wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Acceptance {
    /// Both steps and this receipt committed together, now.
    Accepted(Value),
    /// This exact request was accepted before; its receipt, read back.
    Replayed(Value),
    Conflict(AcceptanceConflict),
    Refused(PrepareReceiptError),
}

#[derive(Debug, Clone, Copy, thiserror::Error, PartialEq, Eq)]
pub enum AcceptanceConflict {
    #[error("the run's evidence terminal is already completed by another request")]
    AlreadyRecorded,
    #[error("the run's stored report is not the one this request names")]
    ReportChanged,
    #[error("{}", crate::flow_resources::EXIT_REFUSAL)]
    ClaimNotNamed,
}

/// One step the acceptance completes: the row it was judged on, the row
/// to write, and the events that record the move.
pub(crate) struct CompletedStep {
    pub before: Step,
    pub after: Step,
    pub events: Vec<Event>,
}

/// The whole write: `building` and the evidence terminal, never one
/// without the other (review a4bd0c01 F2).
pub(crate) struct AcceptanceWrite {
    pub receipt: Value,
    pub steps: [CompletedStep; 2],
}

/// The answer a completed evidence terminal already gives `request`,
/// judged before anything current: the parent may have moved on and the
/// run may have closed since, and neither changes what was accepted.
pub(crate) fn recorded_acceptance(
    request: &AcceptanceRequest,
    run_steps: &[Step],
) -> Option<Acceptance> {
    let completed = |slug: &str| {
        run_steps.iter().find(|step| {
            step.spec_slug.as_deref() == Some(slug) && step.status == StepStatus::Completed
        })
    };
    let receipt = &completed(EVIDENCE_TERMINAL)?.metadata[RECEIPT_FIELD];
    let decided = completed(BUILDING_SLUG)
        .is_some_and(|building| building.metadata["result"].as_str() == Some(EVIDENCE_RESULT));
    Some(if decided && request.is_recorded_as(receipt) {
        Acceptance::Replayed(receipt.clone())
    } else {
        Acceptance::Conflict(AcceptanceConflict::AlreadyRecorded)
    })
}

/// Judge `request` on rows its adapter holds locked to its commit, and
/// build the write. Pure: both adapters decide here, so they cannot
/// disagree on what is accepted. `Err` is the answer to give instead,
/// with nothing written.
pub(crate) fn decide_acceptance(
    request: &AcceptanceRequest,
    run: &Job,
    workflow: Option<&WorkflowSpec>,
    run_steps: &[Step],
    parent: Option<(&Job, &Step)>,
    delivery: DeliveryEvidence,
    stamp: &EventStamp,
) -> Result<AcceptanceWrite, Acceptance> {
    use PrepareReceiptError as Error;

    let refuse = |error| Err(Acceptance::Refused(error));
    let Some((parent, parent_step)) = parent else {
        return refuse(Error::ParentClaimMismatch);
    };
    let Some(workflow) = workflow else {
        return refuse(Error::ProtocolIneligible);
    };
    // The readiness engine pairs steps with their protocol by position.
    let mut steps = run_steps.to_vec();
    steps.sort_by_key(|step| step.sort_order);
    let receipt = match prepare_receipt(
        run,
        workflow,
        &steps,
        parent,
        parent_step,
        delivery,
        &request.reason,
    ) {
        Ok(receipt) => receipt,
        Err(error) => return refuse(error),
    };
    if receipt.report_sha256 != request.report_sha256 {
        return Err(Acceptance::Conflict(AcceptanceConflict::ReportChanged));
    }
    let held = steps
        .iter()
        .find(|step| step.spec_slug.as_deref() == Some(BUILDING_SLUG))
        .and_then(|building| crate::flow_resources::held_claim_id(&building.metadata));
    if held.is_some() && held != request.resource_claim.as_deref() {
        return Err(Acceptance::Conflict(AcceptanceConflict::ClaimNotNamed));
    }
    let receipt = json!(receipt);
    let stamp = stamp.clone().with_partition(run.partition);
    let complete = |slug: &str, field: &str, value: Value| {
        let before = steps
            .iter()
            .find(|step| step.spec_slug.as_deref() == Some(slug))
            // A step that asks for a signature or a person's presence is
            // not this transaction's to complete.
            .filter(|step| {
                step.sign_offs_required.is_empty()
                    && matches!(step.assurance_required, None | Some(Assurance::Session))
            })
            .ok_or(Acceptance::Refused(Error::ProtocolIneligible))?;
        Ok(completed_step(run, before, field, value, &stamp))
    };
    Ok(AcceptanceWrite {
        steps: [
            complete(BUILDING_SLUG, "result", json!(EVIDENCE_RESULT))?,
            complete(EVIDENCE_TERMINAL, RECEIPT_FIELD, receipt.clone())?,
        ],
        receipt,
    })
}

/// The run `edge` names, when it is a run id.
pub(crate) fn linked_run(edge: Option<&Value>) -> Option<JobId> {
    let id = Uuid::parse_str(edge?.as_str()?).ok()?;
    Some(JobId::from_uuid(id))
}

/// Why a car or gate-run may not come to name a run: the run ended on an
/// accepted evidence receipt. Both the run and the receipt are named, and
/// so is the way on (dd49f300, `decided_2026_12_16`).
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
#[error(
    "{LINK_REFUSAL_PREFIX} a {packet_kind} may not name run {run} as its `{EDGE_KEY}`. That run \
     ended {EVIDENCE_TERMINAL}: the evidence receipt accepted on its step {step} (report sha256 \
     {report_sha256}) says it delivered no car or gate, and that stands. Nothing was written. \
     Dispatch a new run for this work and link to that one"
)]
pub struct LinkRefusal {
    pub packet_kind: String,
    pub run: JobId,
    pub step: StepId,
    pub report_sha256: String,
}

/// What every [`LinkRefusal`] starts with: the job doors answer it 409.
pub const LINK_REFUSAL_PREFIX: &str = "evidence link refused:";

/// Judge a `packet_kind` packet whose [`EDGE_KEY`] goes from `before` to
/// `link` against the steps of the run it comes to name. Both adapters ask
/// here, under the lock the acceptance commits its receipt under.
///
/// Only a car or a gate-run is a delivery, the two kinds
/// [`DeliveryCounts`] reads. A link that already stood is no new one, so a
/// save that carries it is never refused. A run ended any other way, or
/// not ended, is linked as before.
pub(crate) fn admit_delivery_link<'a>(
    packet_kind: &str,
    before: Option<&Value>,
    link: Option<&Value>,
    run_steps: impl IntoIterator<Item = &'a Step>,
) -> Result<(), LinkRefusal> {
    let Some(run) = linked_run(link).filter(|run| linked_run(before) != Some(*run)) else {
        return Ok(());
    };
    if ![crate::regions::CAR_KIND, crate::regions::GATE_RUN_KIND].contains(&packet_kind) {
        return Ok(());
    }
    let accepted = run_steps.into_iter().find(|step| {
        step.job_id == run
            && step.spec_slug.as_deref() == Some(EVIDENCE_TERMINAL)
            && step.status == StepStatus::Completed
            && recorded(&step.metadata[RECEIPT_FIELD])
    });
    match accepted {
        None => Ok(()),
        Some(step) => Err(LinkRefusal {
            packet_kind: packet_kind.into(),
            run,
            step: step.id,
            report_sha256: step.metadata[RECEIPT_FIELD]["report_sha256"]
                .as_str()
                .unwrap_or("not readable")
                .into(),
        }),
    }
}

fn completed_step(
    run: &Job,
    before: &Step,
    field: &str,
    value: Value,
    stamp: &EventStamp,
) -> CompletedStep {
    use crate::events;

    let mut after = before.clone();
    after.status = StepStatus::Completed;
    after.completed_on = Some(stamp.timestamp.date_naive());
    after.completed_at = Some(stamp.timestamp);
    after.completed_by = Some(stamp.actor().clone());
    after.metadata[field] = value;
    let voided = events::void_stamps_if_moved(stamp, &before.shape_hash(), &mut after);
    let mut recorded = vec![stamp.event(events::STEP_UPDATED, events::step_state_payload(&after))];
    recorded.extend(voided);
    recorded.extend(events::step_completion_markers(
        stamp,
        Some(run),
        &after,
        None,
    ));
    CompletedStep {
        before: before.clone(),
        after,
        events: recorded,
    }
}

fn check_pinned_protocol(
    run: &Job,
    workflow: &WorkflowSpec,
    steps: &[Step],
) -> Result<(), PrepareReceiptError> {
    use PrepareReceiptError as Error;

    if workflow.kind != run.kind
        || workflow.version != run.workflow_version
        || !workflow.status.was_published()
        || steps.iter().any(|step| {
            let spec = usize::try_from(step.sort_order)
                .ok()
                .and_then(|index| workflow.steps.get(index));
            step.spec_slug
                .as_deref()
                .is_none_or(|slug| spec.is_none_or(|spec| spec.title != slug))
        })
        || steps_diverged_from_spec(workflow, steps)
    {
        return Err(Error::ProtocolIneligible);
    }
    if steps.iter().any(|step| {
        workflow.terminal_outcome_at(step.sort_order).is_some()
            && matches!(
                step.status,
                StepStatus::Ready | StepStatus::Active | StepStatus::Completed
            )
    }) {
        return Err(Error::InvalidRun);
    }
    if !workflow.steps.iter().any(|spec| {
        spec.title == BUILDING_SLUG
            && spec.fields.iter().any(|field| {
                field.name == "result"
                    && field
                        .field_type
                        .split('|')
                        .any(|value| value == EVIDENCE_RESULT)
            })
    }) {
        return Err(Error::ProtocolIneligible);
    }

    // Use the live readiness predicates on a copy. A declared label alone
    // cannot show which terminal actually opens when building is decided.
    let mut candidate = steps.to_vec();
    let building = candidate
        .iter_mut()
        .find(|step| step.spec_slug.as_deref() == Some(BUILDING_SLUG))
        .ok_or(Error::ProtocolIneligible)?;
    building.status = StepStatus::Completed;
    building.metadata["result"] = Value::String(EVIDENCE_RESULT.into());
    reevaluate(workflow, &mut candidate, &run.subject, &run.metadata);

    let mut eligible = candidate.iter().filter_map(|step| {
        if step.status != StepStatus::Ready {
            return None;
        }
        workflow
            .terminal_outcome_at(step.sort_order)
            .map(|outcome| (step.spec_slug.as_deref(), outcome))
    });
    if eligible.next() != Some((Some(EVIDENCE_TERMINAL), EVIDENCE_TERMINAL))
        || eligible.next().is_some()
    {
        return Err(Error::ProtocolIneligible);
    }
    Ok(())
}

fn parent_claim_matches(run: &Job, parent: &Job, parent_step: &Step) -> bool {
    let (Some(slug), Some(holder)) = (&parent_step.spec_slug, &parent_step.assignee_id) else {
        return false;
    };
    let parent_id = *parent.id.inner().as_uuid();
    let claim = &run.metadata["claim_receipt"];
    let names_id = |value: &Value, id| value.as_str().is_some_and(|text| same_id(id, text));
    parent.status == JobStatus::Open
        && parent.id != run.id
        && parent.partition == run.partition
        && parent_step.job_id == parent.id
        && parent_step.status == StepStatus::Active
        && !slug.trim().is_empty()
        && !holder.trim().is_empty()
        && names_id(&run.metadata["packet"], parent_id)
        && run.metadata["step"].as_str() == Some(slug)
        && names_id(&claim["job_id"], parent_id)
        && names_id(&claim["id"], *parent_step.id.inner().as_uuid())
        && claim["spec_slug"].as_str() == Some(slug)
        && claim["assignee_id"].as_str() == Some(holder)
        && claim["status"].as_str() == Some("active")
        && names_id(&parent_step.metadata[EDGE_KEY], *run.id.inner().as_uuid())
}

fn recorded(value: &Value) -> bool {
    !value.is_null()
}

fn valid_reason(reason: &str) -> bool {
    reason.len() <= MAX_REASON_BYTES && !reason.trim().is_empty()
}

/// Schema 1 binds the exact UTF-8 bytes of the report value stored on the
/// run. The issuer must commit the receipt against those bytes. Display
/// formatting and the original summary file are outside the wire contract.
/// Supply the run and parent identity from the recorded claim, independently
/// of the receipt being checked.
pub fn receipt_matches(
    value: &Value,
    run: &str,
    parent_job: &str,
    parent_step: &str,
    report: &str,
) -> bool {
    let Ok(receipt) = EvidenceReceipt::deserialize(value) else {
        return false;
    };
    receipt.schema == SCHEMA
        && same_id(receipt.run, run)
        && same_id(receipt.parent_job, parent_job)
        && same_id(receipt.parent_step, parent_step)
        && valid_reason(receipt.reason)
        && !report.trim().is_empty()
        && receipt.report_sha256 == sha256_hex(report.as_bytes())
}

fn same_id(recorded: Uuid, expected: &str) -> bool {
    !recorded.is_nil() && Uuid::parse_str(expected).is_ok_and(|id| id == recorded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{StepSpec, Terminal, WorkflowStatus};
    use boss_core::job::{Priority, StepField, Subject};
    use serde_json::json;

    const REPORT: &str = "  résultats\nsecond line\n";

    fn workflow() -> WorkflowSpec {
        let building = StepSpec {
            title: "building".into(),
            kind: "task".into(),
            ready_when: "true".into(),
            fields: vec![StepField::new(
                "result",
                "gated|delivered|handed|refused|died|evidence-only",
            )],
            ..StepSpec::default()
        };
        let outcome = |label: &str, result: &str| StepSpec {
            title: label.into(),
            kind: "outcome".into(),
            ready_when: format!(
                "steps.building.done AND steps.building.metadata.result = \"{result}\""
            ),
            terminal: Some(Terminal {
                outcome: label.into(),
            }),
            ..StepSpec::default()
        };
        WorkflowSpec::platform_seed(
            "agent-run",
            "Agent run",
            "platform",
            vec!["custom".into()],
            vec![
                building,
                outcome("refused", "refused"),
                outcome("landed", "delivered"),
                outcome("evidence-recorded", "evidence-only"),
            ],
        )
    }

    fn records() -> (Job, Vec<Step>, Job, Step) {
        let mut parent = Job::new(
            "backlog",
            Subject::new("work", "fixture"),
            "Parent",
            "agent-test",
            Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 12, 3).unwrap(),
        );
        parent.status = JobStatus::Open;
        let mut run = parent.clone();
        run.id = boss_core::job::JobId::new();
        run.kind = "agent-run".into();
        run.workflow_version = 1;
        let mut source = Step::new(parent.id, "task", "Build", 0);
        source.spec_slug = Some("build".into());
        source.assignee_id = Some("agent-test".into());
        source.status = StepStatus::Active;
        run.metadata = json!({
            "profile": "builder",
            "packet": parent.id,
            "step": "build",
            "claim_receipt": source,
            "report": REPORT,
        });
        source.metadata = json!({(super::super::EDGE_KEY): run.id});
        let mut building = Step::new(run.id, "task", "Building", 0);
        building.spec_slug = Some("building".into());
        building.status = StepStatus::Active;
        let mut steps = vec![building];
        for (index, slug) in [(1, "refused"), (2, "landed"), (3, "evidence-recorded")] {
            let mut terminal = Step::new(run.id, "outcome", slug, index);
            terminal.spec_slug = Some(slug.into());
            terminal.status = StepStatus::Pending;
            steps.push(terminal);
        }
        (run, steps, parent, source)
    }

    /// The judgement itself: what is an accepted receipt, what is a new
    /// link, and which packets are deliveries.
    #[test]
    fn only_a_new_delivery_link_to_an_accepted_receipt_is_refused() {
        let (run, mut steps, parent, _) = records();
        let link = json!(run.id);
        let other = json!(parent.id);
        let judge = |kind: &str, before: Option<&Value>, link: &Value, steps: &[Step]| {
            admit_delivery_link(kind, before, Some(link), steps)
        };
        let car = crate::regions::CAR_KIND;
        assert_eq!(judge(car, None, &link, &steps), Ok(()), "undecided");
        steps[3].status = StepStatus::Completed;
        assert_eq!(judge(car, None, &link, &steps), Ok(()), "no receipt on it");
        steps[3].metadata = json!({ (RECEIPT_FIELD): { "report_sha256": "abc" } });
        steps[3].status = StepStatus::Skipped;
        assert_eq!(judge(car, None, &link, &steps), Ok(()), "not accepted");

        steps[3].status = StepStatus::Completed;
        let upper = json!(run.id.to_string().to_uppercase());
        for kind in [car, crate::regions::GATE_RUN_KIND] {
            for (before, named) in [
                (None, &link),
                (Some(&other), &link),
                (Some(&Value::Null), &link),
                (None, &upper),
            ] {
                let refused = judge(kind, before, named, &steps).expect_err(kind);
                assert_eq!(
                    refused,
                    LinkRefusal {
                        packet_kind: kind.into(),
                        run: run.id,
                        step: steps[3].id,
                        report_sha256: "abc".into(),
                    }
                );
                assert!(refused.to_string().starts_with(LINK_REFUSAL_PREFIX));
            }
            assert_eq!(judge(kind, Some(&link), &link, &steps), Ok(()), "it stood");
            assert_eq!(judge(kind, None, &other, &steps), Ok(()), "another run");
            assert_eq!(judge(kind, None, &json!("not a run"), &steps), Ok(()));
        }
        assert_eq!(judge("backlog-item", None, &link, &steps), Ok(()));
    }

    #[test]
    fn prepared_receipt_matches_only_the_exact_persisted_report_and_claim() {
        let (run, steps, parent, source) = records();
        let reason = "Evidence from the build";
        let receipt = prepare_receipt(
            &run,
            &workflow(),
            &steps,
            &parent,
            &source,
            DeliveryEvidence::Absent,
            reason,
        )
        .unwrap();
        let receipt = serde_json::to_value(receipt).unwrap();
        let run_id = run.id.to_string();
        let parent_id = parent.id.to_string();
        let source_id = source.id.to_string();
        assert_eq!(receipt["reason"], reason);
        assert!(receipt_matches(
            &receipt, &run_id, &parent_id, &source_id, REPORT
        ));
        assert!(!receipt_matches(
            &receipt,
            &run_id,
            &parent_id,
            &source_id,
            REPORT.trim()
        ));
        assert!(!receipt_matches(
            &receipt,
            &run_id,
            &parent_id,
            &steps[0].id.to_string(),
            REPORT
        ));
    }

    #[tokio::test]
    async fn public_completion_cannot_decide_evidence_only_even_with_matching_bytes() {
        use crate::completion_contract::CompletionContract;

        let (run, mut steps, parent, source) = records();
        let receipt = prepare_receipt(
            &run,
            &workflow(),
            &steps,
            &parent,
            &source,
            DeliveryEvidence::Absent,
            "Evidence from the build",
        )
        .unwrap();
        let actor = boss_policy_client::User::service("jobs");
        let building = &mut steps[0];
        building.status = StepStatus::Completed;
        for result in ["gated", "delivered", "handed", "refused", "died"] {
            building.metadata["result"] = json!(result);
            EvidenceAcceptance
                .validate(&run, building, &actor)
                .await
                .unwrap();
        }
        building.metadata["result"] = json!(EVIDENCE_RESULT);
        assert!(
            EvidenceAcceptance
                .validate(&run, building, &actor)
                .await
                .is_err()
        );

        let terminal = &mut steps[3];
        terminal.status = StepStatus::Completed;
        terminal.metadata["evidence_receipt"] = serde_json::to_value(receipt).unwrap();
        assert!(
            EvidenceAcceptance
                .validate(&run, terminal, &actor)
                .await
                .is_err()
        );
    }

    #[test]
    fn preparation_requires_current_parent_and_exact_claim() {
        let (run, steps, parent, source) = records();
        let assert_refused = |run: &Job, parent: &Job, source: &Step| {
            assert_eq!(
                prepare_receipt(
                    run,
                    &workflow(),
                    &steps,
                    parent,
                    source,
                    DeliveryEvidence::Absent,
                    "working notes"
                ),
                Err(PrepareReceiptError::ParentClaimMismatch)
            );
        };
        for (key, value) in [
            ("spec_slug", json!("review")),
            ("status", json!("completed")),
            ("id", json!(steps[0].id)),
            ("job_id", json!(run.id)),
            ("assignee_id", json!("agent-other")),
        ] {
            let mut contradictory_run = run.clone();
            contradictory_run.metadata["claim_receipt"][key] = value;
            assert_refused(&contradictory_run, &parent, &source);
        }
        let mut reassigned = source.clone();
        reassigned.assignee_id = Some("agent-new".into());
        assert_refused(&run, &parent, &reassigned);
        let mut replaced = source.clone();
        replaced.metadata[super::super::EDGE_KEY] = json!(parent.id);
        assert_refused(&run, &parent, &replaced);
        let mut closed = parent;
        closed.status = JobStatus::Closed;
        assert_refused(&run, &closed, &source);
    }

    #[test]
    fn preparation_requires_a_confirmed_absence_of_delivery() {
        let (run, steps, parent, source) = records();
        let prepare = |run: &Job, steps: &[Step], delivery| {
            prepare_receipt(
                run,
                &workflow(),
                steps,
                &parent,
                &source,
                delivery,
                "working notes",
            )
        };
        assert_eq!(
            prepare(&run, &steps, DeliveryEvidence::Unread),
            Err(PrepareReceiptError::DeliveryUnread)
        );
        assert_eq!(
            prepare(&run, &steps, DeliveryEvidence::Present),
            Err(PrepareReceiptError::DeliveryConflict)
        );
        for key in [
            "handed_to_gate",
            "gate_run",
            "gate_request",
            "car",
            "tenant_receipt",
        ] {
            let mut conflicting_run = run.clone();
            conflicting_run.metadata[key] = json!({});
            assert_eq!(
                prepare(&conflicting_run, &steps, DeliveryEvidence::Absent),
                Err(PrepareReceiptError::DeliveryConflict)
            );
        }
        let mut conflicting_run = run.clone();
        conflicting_run.metadata["review"] = json!({"verdict": "approve"});
        assert_eq!(
            prepare(&conflicting_run, &steps, DeliveryEvidence::Absent),
            Err(PrepareReceiptError::DeliveryConflict)
        );
        for (key, value) in [
            ("gate_run", json!(run.id)),
            ("delivered", json!({})),
            ("result", json!("handed")),
            ("result", json!("gated")),
            ("result", json!("delivered")),
        ] {
            let mut conflicting_steps = steps.clone();
            conflicting_steps[0].metadata[key] = value;
            assert_eq!(
                prepare(&run, &conflicting_steps, DeliveryEvidence::Absent),
                Err(PrepareReceiptError::DeliveryConflict)
            );
        }
    }

    #[test]
    fn preparation_requires_an_open_builder_and_an_undecided_build_step() {
        let (run, steps, parent, source) = records();
        let prepare = |run: &Job, steps: &[Step]| {
            prepare_receipt(
                run,
                &workflow(),
                steps,
                &parent,
                &source,
                DeliveryEvidence::Absent,
                "working notes",
            )
        };
        let mut reviewer = run.clone();
        reviewer.metadata["profile"] = json!("reviewer");
        assert_eq!(
            prepare(&reviewer, &steps),
            Err(PrepareReceiptError::InvalidRun)
        );
        let mut closed = run.clone();
        closed.status = JobStatus::Closed;
        assert_eq!(
            prepare(&closed, &steps),
            Err(PrepareReceiptError::InvalidRun)
        );
        let mut decided_run = run.clone();
        decided_run.metadata["outcome"] = json!("landed");
        assert_eq!(
            prepare(&decided_run, &steps),
            Err(PrepareReceiptError::InvalidRun)
        );
        let mut duplicates = steps.clone();
        duplicates.push(steps[0].clone());
        assert_eq!(
            prepare(&run, &duplicates),
            Err(PrepareReceiptError::InvalidBuildingStep)
        );
        assert_eq!(
            prepare(&run, &[]),
            Err(PrepareReceiptError::InvalidBuildingStep)
        );
        let mut decided = steps.clone();
        decided[0].metadata["result"] = json!("refused");
        assert_eq!(
            prepare(&run, &decided),
            Err(PrepareReceiptError::InvalidBuildingStep)
        );
        let mut ended = steps;
        ended[1].status = StepStatus::Completed;
        assert_eq!(prepare(&run, &ended), Err(PrepareReceiptError::InvalidRun));
    }

    #[test]
    fn preparation_requires_the_pinned_terminal_to_open_by_itself() {
        let (run, steps, parent, source) = records();
        let prepare = |workflow: &WorkflowSpec| {
            prepare_receipt(
                &run,
                workflow,
                &steps,
                &parent,
                &source,
                DeliveryEvidence::Absent,
                "working notes",
            )
            .map(drop)
        };
        let mut protocol = workflow();
        assert_eq!(prepare(&protocol), Ok(()));
        protocol.status = WorkflowStatus::Retired;
        assert_eq!(prepare(&protocol), Ok(()));
        for mismatched in [
            WorkflowSpec {
                version: 2,
                ..workflow()
            },
            WorkflowSpec {
                kind: "car".into(),
                ..workflow()
            },
            WorkflowSpec {
                status: WorkflowStatus::Draft,
                ..workflow()
            },
            WorkflowSpec {
                status: WorkflowStatus::Rejected,
                ..workflow()
            },
        ] {
            assert_eq!(
                prepare(&mismatched),
                Err(PrepareReceiptError::ProtocolIneligible)
            );
        }
        let mut legacy = workflow();
        legacy.steps[0].fields[0].field_type = "gated|delivered|handed|refused|died".into();
        assert_eq!(
            prepare(&legacy),
            Err(PrepareReceiptError::ProtocolIneligible)
        );
        let mut unreachable = workflow();
        unreachable.steps[3].ready_when = "false".into();
        assert_eq!(
            prepare(&unreachable),
            Err(PrepareReceiptError::ProtocolIneligible)
        );
        let mut overlapping = workflow();
        overlapping.steps[2].ready_when = overlapping.steps[3].ready_when.clone();
        assert_eq!(
            prepare(&overlapping),
            Err(PrepareReceiptError::ProtocolIneligible)
        );
    }

    #[test]
    fn preparation_requires_nonblank_report_and_bounded_utf8_reason() {
        let (mut run, steps, parent, source) = records();
        let prepare = |run: &Job, reason: &str| {
            prepare_receipt(
                run,
                &workflow(),
                &steps,
                &parent,
                &source,
                DeliveryEvidence::Absent,
                reason,
            )
            .map(drop)
        };
        assert_eq!(prepare(&run, &"é".repeat(512)), Ok(()));
        assert_eq!(
            prepare(&run, &"é".repeat(513)),
            Err(PrepareReceiptError::InvalidReason)
        );
        assert_eq!(
            prepare(&run, " \n\t"),
            Err(PrepareReceiptError::InvalidReason)
        );
        run.metadata["report"] = json!(" \n");
        assert_eq!(
            prepare(&run, "working notes"),
            Err(PrepareReceiptError::InvalidReport)
        );
        run.metadata["report"] = json!({"text": REPORT});
        assert_eq!(
            prepare(&run, "working notes"),
            Err(PrepareReceiptError::InvalidReport)
        );
    }
}
