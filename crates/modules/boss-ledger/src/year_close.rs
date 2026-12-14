//! A fiscal-year close consumes a signed decision about exactly the
//! entries it will post (design c2820008 D5, David 2026-10-31; backlog
//! d1ba720a).
//!
//! `POST /api/ledger/periods/{id}/close` posts the year's revenue and
//! expense balances to retained earnings, writes off the WIP residual and
//! locks the year. Until this module it asked only the `ledger-period`
//! Close grant, which design 98781bb9 says is who MAY write, not the
//! approval. D5 asks that the close preview those entries on its packet
//! before they post, so the decision names the digest of one preview
//! ([`preview_digest`]) and the close recomputes the preview under the
//! year's row lock and refuses when the digest differs: the founder
//! approved those figures, onto those accounts, for that year, and
//! nothing else. The packet is read through the same port the month
//! reopening reads ([`crate::reopening::ReopenApprovals`]); a caller's
//! JSON is never approval, and no workflow name is encoded here — the
//! signed step declares the operation, and a tenant owns its protocol.

use boss_core::job::{JobStatus, StepStatus};
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::reopening::{ApprovalError, ApprovalEvidence};

/// What the signed step must declare as its operation.
pub const OPERATION: &str = "ledger-year-close";

/// The digest of a close preview: sha256 over the exact payload the close
/// would record as its `finance.period.closed` fact, which is what the
/// posting rule turns into the closing entry. Same books, same accounts,
/// same digest; one cent or one account moved, another digest.
pub fn preview_digest(payload: &serde_json::Value) -> String {
    let bytes = serde_json::to_vec(payload).unwrap_or_default();
    format!("sha256:{}", hex::encode(Sha256::digest(&bytes)))
}

/// A close the founder approved, ready to record beside its fact.
#[derive(Debug)]
pub struct ReviewedYearClose {
    pub job: Uuid,
    pub step: Uuid,
    pub approver: String,
    pub preview_digest: String,
}

impl ReviewedYearClose {
    /// The `approval` the close's fact and event carry, so the record
    /// names the packet that authorised the entries it holds.
    pub fn record(&self) -> serde_json::Value {
        serde_json::json!({
            "job": self.job,
            "step": self.step,
            "approver": self.approver,
            "preview_digest": self.preview_digest,
        })
    }
}

/// Judge `evidence` — the packet and step the request named, as the port
/// read them — against the close of `period` whose recomputed preview
/// has digest `digest`.
pub fn reviewed(
    job: Uuid,
    step_id: Uuid,
    period: Uuid,
    digest: &str,
    evidence: &ApprovalEvidence,
    now: DateTime<Utc>,
) -> Result<ReviewedYearClose, ApprovalError> {
    if evidence.job_status != JobStatus::Open {
        return Err(ApprovalError::Refused(format!(
            "close packet is {:?}; an open packet is required",
            evidence.job_status
        )));
    }
    let step = &evidence.step;
    let owner = evidence.owner.as_str();
    let decided = !owner.trim().is_empty()
        && step.id.inner().as_uuid() == &step_id
        && step.job_id.inner().as_uuid() == &job
        && step.status == StepStatus::Completed
        && step.metadata["decision"] == "approved"
        && step.metadata["operation"] == OPERATION
        && step.metadata["period_id"] == period.to_string();
    if !decided {
        return Err(ApprovalError::Refused(
            "a completed founder sign-off approving the close of this exact year is required"
                .into(),
        ));
    }
    if step.metadata["preview_digest"] != digest {
        return Err(ApprovalError::Refused(format!(
            "the signed preview is not what this close would post: the books or the accounts \
             changed since it was reviewed (now {digest}); preview the close again and have \
             that reviewed"
        )));
    }
    if !crate::reopening::owner_signed_in_presence(step, owner, DateTime::<Utc>::MIN_UTC, now) {
        return Err(ApprovalError::Refused(
            "the close packet carries no live presence sign-off by the company's owner".into(),
        ));
    }
    Ok(ReviewedYearClose {
        job,
        step: step_id,
        approver: owner.into(),
        preview_digest: digest.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use boss_core::job::{Assurance, JobId, SignOffStamp, Step};
    use chrono::Duration;
    use serde_json::json;

    const DIGEST: &str = "sha256:previewed";

    fn decision(period: Uuid) -> Step {
        let now = Utc::now();
        let mut step = Step::new(JobId::new(), "sign-off", "Review the year close", 1);
        step.metadata = json!({
            "operation": OPERATION, "period_id": period,
            "preview_digest": DIGEST, "decision": "approved",
        });
        step.status = StepStatus::Completed;
        step.completed_at = Some(now);
        step.sign_offs_required = vec!["platform-admin".into()];
        step.sign_offs.push(SignOffStamp {
            authority_id: "emp-founder".into(),
            role: "platform-admin".into(),
            stamped_at: now - Duration::minutes(1),
            shape_hash: step.shape_hash(),
            assurance: Assurance::Presence,
            presence_nonce: Some("nonce".into()),
            voided_at: None,
            voided_by_event: None,
        });
        step
    }

    fn judge(period: Uuid, step: &Step, digest: &str) -> Result<ReviewedYearClose, ApprovalError> {
        judge_as(period, step, digest, "emp-founder", JobStatus::Open)
    }

    fn judge_as(
        period: Uuid,
        step: &Step,
        digest: &str,
        owner: &str,
        job_status: JobStatus,
    ) -> Result<ReviewedYearClose, ApprovalError> {
        reviewed(
            *step.job_id.inner().as_uuid(),
            *step.id.inner().as_uuid(),
            period,
            digest,
            &ApprovalEvidence {
                step: step.clone(),
                owner: owner.into(),
                job_status,
            },
            Utc::now(),
        )
    }

    #[test]
    fn the_founders_signed_preview_authorises_exactly_that_close() {
        let period = Uuid::new_v4();
        let step = decision(period);
        let ok = judge(period, &step, DIGEST).unwrap();
        assert_eq!(ok.approver, "emp-founder");
        assert_eq!(ok.record()["preview_digest"], DIGEST);
    }

    #[test]
    fn a_decision_on_another_preview_year_or_operation_is_refused() {
        let period = Uuid::new_v4();
        let step = decision(period);
        assert!(judge(period, &step, "sha256:other").is_err());
        assert!(judge(Uuid::new_v4(), &step, DIGEST).is_err());
        for (key, value) in [
            ("operation", json!("ledger-period-reopen")),
            ("decision", json!("declined")),
            ("preview_digest", json!(null)),
        ] {
            let mut changed = step.clone();
            changed.metadata[key] = value;
            assert!(judge(period, &changed, DIGEST).is_err(), "{key}");
        }
    }

    #[test]
    fn an_unfinished_unsigned_or_foreign_sign_off_is_refused() {
        let period = Uuid::new_v4();
        let step = decision(period);
        let mut active = step.clone();
        active.status = StepStatus::Active;
        assert!(judge(period, &active, DIGEST).is_err());
        let mut unsigned = step.clone();
        unsigned.sign_offs.clear();
        assert!(judge(period, &unsigned, DIGEST).is_err());
        let mut typed = step.clone();
        typed.sign_offs[0].assurance = Assurance::Session;
        assert!(judge(period, &typed, DIGEST).is_err());
        let mut voided = step.clone();
        voided.sign_offs[0].voided_at = Some(Utc::now());
        assert!(judge(period, &voided, DIGEST).is_err());
        assert!(judge_as(period, &step, DIGEST, "emp-someone", JobStatus::Open).is_err());
        assert!(judge_as(period, &step, DIGEST, "", JobStatus::Open).is_err());
        assert!(judge_as(period, &step, DIGEST, "emp-founder", JobStatus::Closed).is_err());
    }

    #[test]
    fn a_preview_digest_moves_with_any_figure_or_account() {
        let base = json!({"period_id": "p", "retained_earnings_account": "3000",
            "revenue_lines": [{"account_code": "4100", "balance_cents": 5000}]});
        let mut cent = base.clone();
        cent["revenue_lines"][0]["balance_cents"] = json!(5001);
        let mut account = base.clone();
        account["retained_earnings_account"] = json!("3100");
        assert_eq!(preview_digest(&base), preview_digest(&base.clone()));
        assert_ne!(preview_digest(&base), preview_digest(&cent));
        assert_ne!(preview_digest(&base), preview_digest(&account));
        assert!(preview_digest(&base).starts_with("sha256:"));
    }
}
