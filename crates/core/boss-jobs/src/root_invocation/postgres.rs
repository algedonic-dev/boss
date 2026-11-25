//! PostgreSQL ownership persistence for design14b6efdf / backlog7bfa8db1.
//! This adapter is deliberately unwired from admission, session/handoff writes
//! and native lifecycle observation. Its actor argument must already have been
//! authenticated and canonicalized by the owning boundary; storage does neither.

use super::*;
use sqlx::{PgPool, Postgres, Transaction, types::Json};

/// One fact reconstructs the actor projection AND the retained request receipt.
pub const RECORDED_KIND: &str = "jobs.root_invocation.recorded";

pub struct PgRootOwnershipRepository {
    pool: PgPool,
    #[cfg(test)]
    boundary: Option<std::sync::Arc<tests::Boundary>>,
}

impl PgRootOwnershipRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            #[cfg(test)]
            boundary: None,
        }
    }
}

fn storage(error: impl std::fmt::Display) -> OwnershipError {
    // Keep the actual SQL/transport cause where the operator can read it;
    // the domain port deliberately exposes only its bounded failure kinds.
    tracing::warn!(%error, "root ownership persistence refused before commit");
    OwnershipError::Unavailable
}

fn state_for(actor: &ActorId, state: OwnershipState) -> Result<OwnershipState, OwnershipError> {
    validate_state(&state)?;
    if state.latest.request.binding.actor != *actor {
        return Err(OwnershipError::Invalid);
    }
    Ok(state)
}

fn original_for(id: Uuid, receipt: OwnershipReceipt) -> Result<OwnershipReceipt, OwnershipError> {
    validate_receipt(&receipt, &receipt.change.request)?;
    if receipt.change.request.id != id {
        return Err(OwnershipError::Invalid);
    }
    Ok(receipt)
}

async fn original_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<Option<OwnershipReceipt>, OwnershipError> {
    let receipt: Option<Json<OwnershipReceipt>> =
        sqlx::query_scalar("SELECT receipt FROM root_invocation_receipts WHERE request_id = $1")
            .bind(id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(storage)?;
    receipt.map(|r| original_for(id, r.0)).transpose()
}

#[async_trait]
impl RootOwnershipRepository for PgRootOwnershipRepository {
    async fn read(&self, actor: &ActorId) -> Result<Option<OwnershipState>, OwnershipError> {
        let state: Option<Json<OwnershipState>> =
            sqlx::query_scalar("SELECT state FROM root_invocation_ownership WHERE actor = $1")
                .bind(actor.to_string())
                .fetch_optional(&self.pool)
                .await
                .map_err(storage)?;
        state.map(|s| state_for(actor, s.0)).transpose()
    }

    async fn receipt(&self, id: Uuid) -> Result<Option<OwnershipReceipt>, OwnershipError> {
        let receipt: Option<Json<OwnershipReceipt>> = sqlx::query_scalar(
            "SELECT receipt FROM root_invocation_receipts WHERE request_id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(storage)?;
        receipt.map(|r| original_for(id, r.0)).transpose()
    }

    async fn compare_and_record(
        &self,
        change: &OwnershipChange,
        stamp: &EventStamp,
    ) -> Result<RecordOutcome, OwnershipError> {
        validate_binding(&change.request.binding)?;
        if change.request.id.is_nil() {
            return Err(OwnershipError::Invalid);
        }
        if stamp.actor() != &change.request.binding.actor || stamp.timestamp != change.recorded_at {
            return Err(OwnershipError::ActorMismatch);
        }
        #[cfg(test)]
        let control = match &self.boundary {
            Some(boundary) => boundary.enter().await,
            None => super::conformance::Control::Ordinary,
        };
        let mut tx = self.pool.begin().await.map_err(storage)?;
        // The same order everywhere: request identity, THEN actor. The first
        // actor has no row to lock yet. Hash collisions can also deadlock;
        // an aborted writer returns Unavailable without committing. Actual
        // identity equality and SQL generation predicates still judge.
        for key in [
            format!("root-invocation:request:{}", change.request.id),
            format!("root-invocation:actor:{}", change.request.binding.actor),
        ] {
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
                .bind(key)
                .execute(&mut *tx)
                .await
                .map_err(storage)?;
        }
        if let Some(original) = original_in_tx(&mut tx, change.request.id).await? {
            if original.change.request != change.request {
                return Err(OwnershipError::RequestChanged);
            }
            return Ok(RecordOutcome::Reconciled(original));
        }
        let actor = &change.request.binding.actor;
        let current: Option<Json<OwnershipState>> = sqlx::query_scalar(
            "SELECT state FROM root_invocation_ownership WHERE actor = $1 FOR UPDATE",
        )
        .bind(actor.to_string())
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage)?;
        let current = current.map(|s| state_for(actor, s.0)).transpose()?;
        let next = apply(current.as_ref(), change)?;
        let receipt = OwnershipReceipt {
            change: change.clone(),
            state: next.clone(),
        };
        // JSONB keeps the exact original chrono instants and full u64 values.
        // No separate generation copy: the CAS reads the typed state's value.
        let written = sqlx::query(
            "INSERT INTO root_invocation_ownership (actor, state) VALUES ($1, $2) \
             ON CONFLICT (actor) DO UPDATE SET state = EXCLUDED.state \
             WHERE (root_invocation_ownership.state->>'generation')::NUMERIC = $3::TEXT::NUMERIC",
        )
        .bind(actor.to_string())
        .bind(Json(&next))
        .bind(change.request.expected_generation.to_string())
        .execute(&mut *tx)
        .await
        .map_err(storage)?;
        if written.rows_affected() != 1 {
            return Err(OwnershipError::GenerationChanged);
        }
        sqlx::query("INSERT INTO root_invocation_receipts (request_id, receipt) VALUES ($1, $2)")
            .bind(change.request.id)
            .bind(Json(&receipt))
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
        let fact = stamp.event(RECORDED_KIND, serde_json::json!({ "receipt": receipt }));
        boss_events::outbox::record_event_in_tx(&mut tx, &fact)
            .await
            .map_err(storage)?;

        #[cfg(test)]
        {
            use super::conformance::Control;
            if matches!(
                control,
                Control::RejectBeforeCommit | Control::UnknownBeforeCommit
            ) {
                tx.rollback().await.map_err(storage)?;
                return Err(if control == Control::UnknownBeforeCommit {
                    OwnershipError::CommitUnknown(change.request.id)
                } else {
                    OwnershipError::Unavailable
                });
            }
            if control == Control::PauseBeforeCommit
                && let Some(boundary) = &self.boundary
            {
                boundary.pause().await;
            }
        }
        // From the first COMMIT poll onwards, a transport error cannot prove
        // rollback. Cancellation likewise owes original-request reconciliation.
        tx.commit().await.map_err(|error| {
            tracing::warn!(%error, request_id = %change.request.id, "root ownership commit outcome unknown; reconcile original receipt");
            OwnershipError::CommitUnknown(change.request.id)
        })?;
        #[cfg(test)]
        {
            use super::conformance::Control;
            if control == Control::UnknownAfterCommit {
                return Err(OwnershipError::CommitUnknown(change.request.id));
            }
            if control == Control::PauseAfterCommit
                && let Some(boundary) = &self.boundary
            {
                boundary.pause().await;
            }
        }
        Ok(RecordOutcome::Recorded(receipt))
    }
}

#[cfg(test)]
mod tests;
