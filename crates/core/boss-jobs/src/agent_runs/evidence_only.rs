//! Preparation and validation of evidence-only receipts (design a0951d90 Q1).
//! The jobs service retains authority to issue a receipt or act on it.

use std::collections::BTreeMap;
use std::time::Duration;

use boss_core::job::{Job, JobStatus, Step, StepStatus};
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
const MAX_REASON_BYTES: usize = 1024;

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

/// A read-only observation. The future issuer must fence competing
/// writes against its own observation before acting on an absent result.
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
    const SOURCE_TIMEOUT: Duration = Duration::from_secs(5);
    let deadline = tokio::time::Instant::now() + SOURCE_TIMEOUT;
    let (cars, car_history, gate_runs) = tokio::join!(
        tokio::time::timeout_at(deadline, count_packets(jobs, run, crate::regions::CAR_KIND)),
        tokio::time::timeout_at(
            deadline,
            jobs.count_builder_history(crate::regions::CAR_KIND, &run.id, run.partition, deadline),
        ),
        tokio::time::timeout_at(deadline, count_packets(jobs, run, "gate-run")),
    );
    let readings = [
        ("cars", cars.ok().flatten()),
        (
            "car_history",
            car_history
                .ok()
                .and_then(Result::ok)
                .filter(|count| *count >= 0),
        ),
        ("gate_runs", gate_runs.ok().flatten()),
        ("run_receipt", count_run_receipt(run)),
    ];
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

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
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
/// run's registered workflow pin. An issuer must authenticate the caller
/// and commit against the same pin, report and claim revisions with
/// competing writes fenced.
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
