use boss_core::job::{Assurance, JobId, JobStatus, SignOffStamp, Step, StepStatus};
use boss_ledger::reopening::{
    ApprovalError, ApprovalEvidence, ReopenApprovals, ReopenRequest, ReviewedReopening,
};
use chrono::Utc;
use serde_json::json;
use uuid::Uuid;

pub fn decision(period: &boss_ledger::periods::Period) -> (ReopenRequest, Step) {
    let mut step = Step::new(JobId::new(), "sign-off", "Review this lock", 1);
    let request = ReopenRequest {
        approval_job: *step.job_id.inner().as_uuid(),
        approval_step: *step.id.inner().as_uuid(),
        reason: "Correct the bank reconciliation".into(),
        locked_at: period.locked_at.unwrap(),
        locked_checksum: period.locked_checksum.clone().unwrap(),
    };
    step.metadata = json!({
        "operation": "ledger-period-reopen", "period_id": period.id,
        "locked_at": request.locked_at, "locked_checksum": request.locked_checksum,
        "reason": request.reason, "decision": "approved",
    });
    step.status = StepStatus::Completed;
    step.sign_offs_required = vec!["platform-admin".into()];
    let at = Utc::now();
    step.completed_at = Some(at);
    step.sign_offs.push(SignOffStamp {
        authority_id: "emp-founder".into(),
        role: "platform-admin".into(),
        stamped_at: at,
        shape_hash: step.shape_hash(),
        assurance: Assurance::Presence,
        presence_nonce: Some("test-nonce".into()),
        voided_at: None,
        voided_by_event: None,
    });
    (request, step)
}

pub struct Memory(pub Step);

#[async_trait::async_trait]
impl ReopenApprovals for Memory {
    async fn read(&self, job: Uuid, step: Uuid) -> Result<ApprovalEvidence, ApprovalError> {
        if self.0.id.inner().as_uuid() == &step && self.0.job_id.inner().as_uuid() == &job {
            Ok(ApprovalEvidence {
                step: self.0.clone(),
                owner: "emp-founder".into(),
                job_status: JobStatus::Open,
            })
        } else {
            Err(ApprovalError::Refused("approval not found".into()))
        }
    }
}

pub fn reviewed(period: &boss_ledger::periods::Period) -> ReviewedReopening {
    let (request, step) = decision(period);
    request
        .reviewed(
            period.id,
            &ApprovalEvidence {
                step,
                owner: "emp-founder".into(),
                job_status: JobStatus::Open,
            },
            Utc::now(),
        )
        .unwrap()
}
