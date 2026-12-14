//! Lease and physical-return contracts. A logical expiry never proves that
//! a worker or its storage stopped existing.
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    flow_resources::{Allocation, Claim},
    port::JobsError,
};
pub const IDENTITY_BOUND: &str = "jobs.step.resource_identity_bound";
pub const LEASE_EXPIRED: &str = "jobs.step.resource_lease_expired";
/// The sweep moved an agent-run's lease to its newest progress + 2 x the
/// claim's duration instead of expiring it (design 4b7a304d D1, item
/// 740b25b2). The claim body is the holder's token and stays frozen; the
/// renewal moves only the live deadline (`step_resource_claims.lease_until`),
/// and this fact, on the server's clock, is how a replay moves it again.
pub const LEASE_RENEWED: &str = "jobs.step.resource_lease_renewed";

/// Every top-level key a renewal fact carries, in the order
/// `renewal_payload` writes them. The claims projection keeps only the keys
/// it names (`claims_console::source::PAYLOAD_KEYS`), and its pin reads this
/// list: the first renewal once folded `progress_at` and `lease_until` as
/// nulls and stopped GET /api/claims (review 7d105f3f F1).
pub const RENEWAL_KEYS: [&str; 6] = [
    "job_id",
    "step_id",
    "claim",
    "progress_at",
    "lease_until",
    "observed_at",
];

/// The renewal fact's payload, built from `RENEWAL_KEYS` so no writer can
/// carry a key the projection's pin has not read. Both ledgers write it.
pub fn renewal_payload(
    claim: &Claim,
    progress_at: DateTime<Utc>,
    lease_until: DateTime<Utc>,
    observed: DateTime<Utc>,
) -> serde_json::Value {
    let values = [
        serde_json::json!(claim.job_id),
        serde_json::json!(claim.step_id),
        serde_json::json!(claim),
        serde_json::json!(progress_at),
        serde_json::json!(lease_until),
        serde_json::json!(observed),
    ];
    serde_json::Value::Object(
        RENEWAL_KEYS
            .iter()
            .zip(values)
            .map(|(key, value)| ((*key).to_owned(), value))
            .collect(),
    )
}

/// The deadline a claim's lease now holds to: its frozen `lease_until`,
/// or a later renewal. The stored column carries microseconds, so the
/// frozen instant stays the canonical one until a renewal passes it.
pub fn live_deadline(claim: &Claim, renewed: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
    match (claim.lease_until, renewed) {
        (Some(frozen), Some(renewed)) => Some(frozen.max(renewed)),
        (frozen, renewed) => frozen.or(renewed),
    }
}

/// What a renewal fact must say to be one (the sweep writes it, a replay
/// re-judges it): a lease no claim's own clock has passed, renewed to the
/// run's progress + 2 x the claim's resolved duration, on the observing
/// clock, never from a future progress.
pub fn validate_renewal(
    claim: &Claim,
    progress_at: DateTime<Utc>,
    lease_until: DateTime<Utc>,
    observed: DateTime<Utc>,
) -> Result<(), String> {
    let duration = claim
        .resolved_duration_ms
        .ok_or("a renewed lease names no resolved duration")?;
    if claim.workflow_kind != crate::run_progress::RUN_KIND {
        return Err("only an agent-run's lease renews from its progress".into());
    }
    if progress_at > observed || lease_until <= observed {
        return Err("a renewal must come from past progress and reach past its sweep".into());
    }
    if crate::flow_resources::lease_until(progress_at, duration).ok() != Some(lease_until) {
        return Err("a renewal differs from progress + 2 x its frozen duration".into());
    }
    Ok(())
}
pub const STOCK_RETURNED: &str = "jobs.step.stock_returned";
pub const MAX_SWEEP: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceIdentity {
    pub namespace: String,
    pub job_uid: Uuid,
    pub pvc_uid: Uuid,
    pub run_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdentityBinding {
    pub acquisition: Uuid,
    pub generation: i64,
    pub identity: ResourceIdentity,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StockObligation {
    pub claim: Claim,
    pub allocation: Allocation,
    pub reclaimer: String,
    pub identity: Option<ResourceIdentity>,
    pub returned_by: Option<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SweepResult {
    pub observed_at: DateTime<Utc>,
    pub expired: usize,
}

/// This type intentionally has no Deserialize: request JSON is not a verified
/// machine observation. Only an installed trusted adapter constructs it.
pub struct VerifiedStockReturn {
    pub(crate) obligation: StockObligation,
    pub(crate) evidence: Uuid,
}
impl VerifiedStockReturn {
    /// Called only by a trusted verifier after qualifying its operation.
    pub fn from_qualified_operation(obligation: StockObligation, evidence: Uuid) -> Self {
        Self {
            obligation,
            evidence,
        }
    }
}
pub(crate) fn error(reason: &str) -> JobsError {
    JobsError::ResourceRefused(crate::flow_resources::Refusal {
        pool: "acquisition".into(),
        reason: reason.into(),
        observed: Vec::new(),
        kept: None,
    })
}
pub(crate) fn validate_binding(
    claim: &Claim,
    active: bool,
    actor: &str,
    binding: &IdentityBinding,
    now: DateTime<Utc>,
) -> Result<(), JobsError> {
    if !active
        || claim.id != binding.acquisition
        || claim.generation != binding.generation
        || claim.holder != actor
    {
        return Err(error("resource-binding-generation-holder-mismatch"));
    }
    if claim.lease_until.is_some_and(|until| until <= now) {
        return Err(error("resource-lease-expired"));
    }
    let i = &binding.identity;
    if i.namespace.is_empty()
        || i.namespace.len() > 63
        || i.namespace.starts_with('-')
        || i.namespace.ends_with('-')
        || !i
            .namespace
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        || i.job_uid.is_nil()
        || i.pvc_uid.is_nil()
        || i.run_id.is_nil()
    {
        return Err(error("invalid-resource-identity"));
    }
    Ok(())
}
pub(crate) fn obligations_for(
    claim: &Claim,
    identity: Option<ResourceIdentity>,
    pools: &[crate::pools::PoolSpec],
) -> Result<Vec<StockObligation>, JobsError> {
    claim
        .allocations
        .iter()
        .filter(|a| claim.observed.iter().any(|d| d.pool == a.pool && d.stock))
        .map(|a| {
            let p = pools
                .iter()
                .find(|p| {
                    p.name == a.pool
                        && p.version == a.version
                        && p.kind == crate::pools::PoolKind::Stock
                })
                .ok_or_else(|| error("stock-return-contract-unavailable"))?;
            let reclaimer = p
                .reclaimer
                .clone()
                .filter(|r| !r.trim().is_empty())
                .ok_or_else(|| error("stock-reclaimer-unavailable"))?;
            Ok(StockObligation {
                claim: claim.clone(),
                allocation: a.clone(),
                reclaimer,
                identity: identity.clone(),
                returned_by: None,
            })
        })
        .collect()
}
pub(crate) fn validate_return(
    current: &StockObligation,
    actor: &str,
    evidence: Uuid,
    verified: &VerifiedStockReturn,
) -> Result<(), JobsError> {
    if current.reclaimer != actor {
        return Err(error("stock-reclaimer-mismatch"));
    }
    if current.identity.is_none() {
        return Err(error("stock-resource-identity-unbound"));
    }
    if evidence.is_nil() || verified.evidence != evidence || verified.obligation != *current {
        return Err(error("stock-return-evidence-mismatch"));
    }
    Ok(())
}

#[async_trait]
pub trait ResourceReturnVerifier: Send + Sync {
    async fn verify(
        &self,
        obligation: &StockObligation,
        evidence: Uuid,
    ) -> Result<VerifiedStockReturn, JobsError>;
}

pub struct NoQualifiedReturnAdapter;
#[async_trait]
impl ResourceReturnVerifier for NoQualifiedReturnAdapter {
    async fn verify(&self, _: &StockObligation, _: Uuid) -> Result<VerifiedStockReturn, JobsError> {
        Err(JobsError::Storage("no qualified return adapter".into()))
    }
}
