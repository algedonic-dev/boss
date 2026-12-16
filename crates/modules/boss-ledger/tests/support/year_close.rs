use boss_core::job::{Assurance, JobId, SignOffStamp, Step, StepStatus};
use chrono::Utc;
use serde_json::{Value, json};

/// The step a reviewed year close leaves: the founder's completed,
/// presence-stamped sign-off on ONE preview of ONE year (design c2820008
/// D5, backlog d1ba720a). `preview` is what
/// `GET /api/ledger/periods/{id}/close-preview` answered; its digest is
/// the whole of what the founder approved.
pub fn decision(preview: &Value) -> Step {
    let mut step = Step::new(JobId::new(), "sign-off", "Review the year close", 1);
    step.metadata = json!({
        "operation": "ledger-year-close",
        "period_id": preview["period_id"],
        "preview_digest": preview["preview_digest"],
        "decision": "approved",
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
    step
}

/// `body` naming the packet and step `step` belongs to — all a close
/// request carries of its approval; the door reads the rest.
pub fn naming(step: &Step, mut body: Value) -> Value {
    body["approval_job"] = json!(step.job_id.inner().as_uuid());
    body["approval_step"] = json!(step.id.inner().as_uuid());
    body
}
