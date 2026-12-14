//! A reopening consumes a signed decision about one particular lock.
//! The packet is read through a port; a caller's JSON is never approval.

use boss_core::job::{Assurance, JobStatus, Step, StepStatus};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReopenRequest {
    pub approval_job: Uuid,
    pub approval_step: Uuid,
    pub reason: String,
    pub locked_at: DateTime<Utc>,
    pub locked_checksum: String,
}

#[derive(Debug, thiserror::Error)]
pub enum ApprovalError {
    #[error("reopening approval unavailable: {0}")]
    Unavailable(String),
    #[error("reopening approval refused: {0}")]
    Refused(String),
}

#[async_trait::async_trait]
pub trait ReopenApprovals: Send + Sync {
    async fn read(&self, job: Uuid, step: Uuid) -> Result<ApprovalEvidence, ApprovalError>;
}

/// Observed facts, not an authorization. Every adapter must supply the
/// parent packet's state: a surviving stamp cannot revive a closed job.
pub struct ApprovalEvidence {
    pub step: Step,
    pub owner: String,
    pub job_status: JobStatus,
}

/// A surface without an approval reader refuses; it cannot downgrade to
/// trusting a body. Tests of unrelated doors need no jobs service.
pub struct UnavailableApprovals;

#[async_trait::async_trait]
impl ReopenApprovals for UnavailableApprovals {
    async fn read(&self, _: Uuid, _: Uuid) -> Result<ApprovalEvidence, ApprovalError> {
        Err(ApprovalError::Unavailable(
            "no approval reader configured".into(),
        ))
    }
}

#[derive(Debug)]
pub struct ReviewedReopening {
    pub(crate) period: Uuid,
    pub(crate) request: ReopenRequest,
    pub(crate) approver: String,
}

impl ReopenRequest {
    pub fn validate(&self) -> Result<(), ApprovalError> {
        if self.reason.trim().is_empty() || self.locked_checksum.trim().is_empty() {
            return Err(ApprovalError::Refused(
                "reason and lock checksum must be nonempty".into(),
            ));
        }
        Ok(())
    }

    /// No workflow name is encoded here. The signed step declares the
    /// financial operation and its arguments; a tenant owns its protocol.
    pub fn reviewed(
        &self,
        period: Uuid,
        evidence: &ApprovalEvidence,
        now: DateTime<Utc>,
    ) -> Result<ReviewedReopening, ApprovalError> {
        self.validate()?;
        if evidence.job_status != JobStatus::Open {
            return Err(ApprovalError::Refused(format!(
                "approval packet is {:?}; an open packet is required",
                evidence.job_status
            )));
        }
        let step = &evidence.step;
        let owner = evidence.owner.as_str();
        let refused = || {
            ApprovalError::Refused(
                "a completed founder sign-off on this exact period, lock and reason is required"
                    .into(),
            )
        };
        if owner.trim().is_empty()
            || step.id.inner().as_uuid() != &self.approval_step
            || step.job_id.inner().as_uuid() != &self.approval_job
            || step.status != StepStatus::Completed
            || step.metadata["decision"] != "approved"
            || step.metadata["operation"] != "ledger-period-reopen"
            || step.metadata["period_id"] != period.to_string()
            || step.metadata["reason"] != self.reason
            || step.metadata["locked_checksum"] != self.locked_checksum
        {
            return Err(refused());
        }
        let lock_time = step.metadata["locked_at"]
            .as_str()
            .and_then(|v| DateTime::parse_from_rfc3339(v).ok())
            .map(|v| v.with_timezone(&Utc));
        if lock_time != Some(self.locked_at) {
            return Err(refused());
        }
        if !owner_signed_in_presence(step, owner, self.locked_at, now) {
            return Err(refused());
        }
        Ok(ReviewedReopening {
            period,
            request: self.clone(),
            approver: owner.into(),
        })
    }
}

/// The stamp itself, not a role string or completed_by supplied by a
/// caller, proves that the company's owner approved the step: a live
/// presence stamp of `owner` as platform-admin, made no earlier than
/// `not_before`, before the step completed, and young enough to complete
/// it now. The month reopening and the fiscal-year close
/// ([`crate::year_close`], backlog d1ba720a) read the same proof.
pub(crate) fn owner_signed_in_presence(
    step: &Step,
    owner: &str,
    not_before: DateTime<Utc>,
    now: DateTime<Utc>,
) -> bool {
    let Some(completed) = step.completed_at else {
        return false;
    };
    step.live_stamps().any(|stamp| {
        stamp.authority_id == owner
            && stamp.role == boss_core::roles::PLATFORM_ADMIN_ROLE
            && stamp.assurance == Assurance::Presence
            && stamp
                .presence_nonce
                .as_deref()
                .is_some_and(|nonce| !nonce.is_empty())
            && stamp.stamped_at <= completed
            && not_before <= stamp.stamped_at
            && completed <= now
            && now.signed_duration_since(stamp.stamped_at).num_seconds()
                <= boss_core::job::PRESENCE_STAMP_COMPLETES_FOR_HOURS * 3600
    })
}

/// The jobs and people HTTP adapters share the estate machine credential
/// client. Reads are bounded and a dark, malformed or cut roster refuses.
pub struct HttpReopenApprovals {
    http: boss_core::machine_token::Client,
    jobs: String,
    people: String,
}

impl HttpReopenApprovals {
    pub fn new(jobs: String, people: String) -> Result<Self, ApprovalError> {
        let signed = serde_json::to_string(&boss_policy_client::User::service("ledger"))
            .map_err(|e| ApprovalError::Unavailable(e.to_string()))?;
        let header = reqwest::header::HeaderValue::from_str(&signed)
            .map_err(|e| ApprovalError::Unavailable(e.to_string()))?;
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("x-boss-user", header);
        let http = boss_core::machine_token::Client::build(
            reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .default_headers(headers),
        )
        .map_err(|e| ApprovalError::Unavailable(e.to_string()))?;
        Ok(Self {
            http,
            jobs: jobs.trim_end_matches('/').into(),
            people: people.trim_end_matches('/').into(),
        })
    }

    async fn get(&self, url: String, surface: &str) -> Result<serde_json::Value, ApprovalError> {
        let mut response = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|e| ApprovalError::Unavailable(format!("{surface}: {e}")))?;
        if !response.status().is_success() {
            return Err(ApprovalError::Unavailable(format!(
                "{surface}: HTTP {}",
                response.status()
            )));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| ApprovalError::Unavailable(format!("{surface}: {e}")))?
        {
            if bytes.len().saturating_add(chunk.len()) > 2 * 1024 * 1024 {
                return Err(ApprovalError::Unavailable(format!(
                    "{surface}: response exceeds 2 MiB"
                )));
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes)
            .map_err(|e| ApprovalError::Unavailable(format!("{surface}: {e}")))
    }
}

#[async_trait::async_trait]
impl ReopenApprovals for HttpReopenApprovals {
    async fn read(&self, job: Uuid, step: Uuid) -> Result<ApprovalEvidence, ApprovalError> {
        let (packet, roster) = tokio::try_join!(
            self.get(
                format!("{}/api/jobs/{job}", self.jobs),
                "jobs approval packet"
            ),
            self.get(
                format!(
                    "{}{}",
                    self.people,
                    boss_core::platform_owner::roster_path()
                ),
                "people platform-owner roster"
            ),
        )?;
        if packet["id"].as_str() != Some(job.to_string().as_str()) {
            return Err(ApprovalError::Unavailable(
                "jobs reader returned a different packet".into(),
            ));
        }
        let job_status: JobStatus = serde_json::from_value(packet["status"].clone())
            .map_err(|e| ApprovalError::Unavailable(format!("approval packet status: {e}")))?;
        let row = packet["steps"]
            .as_array()
            .and_then(|rows| {
                rows.iter()
                    .find(|row| row["id"].as_str() == Some(step.to_string().as_str()))
            })
            .ok_or_else(|| ApprovalError::Refused("approval step not found".into()))?;
        let approved: Step = serde_json::from_value(row.clone())
            .map_err(|e| ApprovalError::Unavailable(e.to_string()))?;
        // The people roster's native contract is an unpaged array.
        // Also accept an explicitly whole envelope, never a cut page.
        let rows = if let Some(rows) = roster.as_array() {
            rows
        } else {
            let rows = roster["data"]
                .as_array()
                .ok_or_else(|| ApprovalError::Unavailable("people roster has no data".into()))?;
            if roster["total"].as_u64() != Some(rows.len() as u64)
                || roster["truncated"].as_bool() == Some(true)
            {
                return Err(ApprovalError::Unavailable(
                    "people roster is incomplete".into(),
                ));
            }
            rows
        };
        let holders: Vec<boss_core::platform_owner::Holder> =
            serde_json::from_value(serde_json::Value::Array(rows.clone()))
                .map_err(|e| ApprovalError::Unavailable(e.to_string()))?;
        let owner = boss_core::platform_owner::env_override()
            .or_else(|| boss_core::platform_owner::first_hire(&holders))
            .ok_or_else(|| ApprovalError::Unavailable("company has no platform owner".into()))?;
        Ok(ApprovalEvidence {
            step: approved,
            owner,
            job_status,
        })
    }
}
