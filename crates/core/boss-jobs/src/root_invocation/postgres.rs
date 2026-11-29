//! PostgreSQL ownership persistence for design14b6efdf / backlog7bfa8db1.
//! This adapter is deliberately unwired from admission, session/handoff writes
//! and native lifecycle observation. The owning boundary authenticates ingress.
//! Fresh writes re-resolve that identity against the locked agent registry.

use super::*;
use sqlx::{PgPool, Postgres, Transaction, types::Json};

/// One fact reconstructs the actor projection AND the retained request receipt.
pub const RECORDED_KIND: &str = "jobs.root_invocation.recorded";

pub struct PgRootOwnershipRepository {
    pool: PgPool,
    ingress_actor: String,
    #[cfg(test)]
    storage_fixture: bool,
    #[cfg(test)]
    boundary: Option<std::sync::Arc<tests::Boundary>>,
}

impl PgRootOwnershipRepository {
    /// Bind this store to one server-authenticated identity. The owning caller
    /// still authorizes reads and validates native evidence and work-session
    /// binding. This constructor does not admit a root.
    pub fn for_authenticated_ingress(
        pool: PgPool,
        ingress: &AuthenticatedSelectionIngress,
    ) -> Self {
        Self::with_ingress_actor(pool, ingress.actor_id())
    }

    fn with_ingress_actor(pool: PgPool, ingress_actor: &str) -> Self {
        Self {
            pool,
            ingress_actor: ingress_actor.to_owned(),
            #[cfg(test)]
            storage_fixture: false,
            #[cfg(test)]
            boundary: None,
        }
    }

    #[cfg(test)]
    fn new(pool: PgPool) -> Self {
        let mut repository = Self::with_ingress_actor(pool, "");
        repository.storage_fixture = true;
        repository
    }

    async fn require_current_actor(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        actor: &ActorId,
    ) -> Result<(), OwnershipError> {
        #[cfg(test)]
        if self.storage_fixture {
            return Ok(());
        }
        // A row lock cannot fence a new competing canonical row. Lock both
        // identity tables until commit, as native selection does. Refuse
        // contention instead of extending the ownership write's lock wait.
        sqlx::query("LOCK TABLE agents, actor_aliases IN SHARE MODE NOWAIT")
            .execute(&mut **tx)
            .await
            .map_err(storage)?;
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM agents
             WHERE id = $1 OR id = (SELECT actor_id FROM actor_aliases WHERE alias = $1)
             LIMIT 2",
        )
        .bind(&self.ingress_actor)
        .fetch_all(&mut **tx)
        .await
        .map_err(storage)?;
        let current = CanonicalRootActor::from_matching_ids(ids.iter().map(String::as_str))?;
        if current.actor_id() != actor {
            return Err(OwnershipError::ActorMismatch);
        }
        Ok(())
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

/// The retained stop that released this invocation from this actor, read
/// under the actor lock every write to that actor's receipts takes, so no
/// concurrent stop can land between this read and the judgement. The
/// partial unique index root_invocation_released_once serves it and holds
/// at most one such stop (review 798ff595).
async fn released_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    binding: &RootBinding,
) -> Result<Option<OwnershipReceipt>, OwnershipError> {
    let receipt: Option<Json<OwnershipReceipt>> = sqlx::query_scalar(
        "SELECT receipt FROM root_invocation_receipts \
         WHERE (receipt #>> '{change,request,binding,actor}') = $1 \
           AND ((receipt #>> '{change,request,binding,invocation}')::UUID) = $2 \
           AND (receipt #>> '{change,observation,state}') = 'stopped'",
    )
    .bind(binding.actor.to_string())
    .bind(binding.invocation)
    .fetch_optional(&mut **tx)
    .await
    .map_err(storage)?;
    receipt
        .map(|r| original_for(r.0.change.request.id, r.0))
        .transpose()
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
        // The registry read after acquiring its table locks must see changes
        // committed after the advisory-lock reads above the CAS. Use a fresh
        // statement snapshot even if the pool's session default is stricter.
        let mut tx = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
            .await
            .map_err(storage)?;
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
        self.require_current_actor(&mut tx, actor).await?;
        let current: Option<Json<OwnershipState>> = sqlx::query_scalar(
            "SELECT state FROM root_invocation_ownership WHERE actor = $1 FOR UPDATE",
        )
        .bind(actor.to_string())
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage)?;
        let current = current.map(|s| state_for(actor, s.0)).transpose()?;
        let released = released_in_tx(&mut tx, &change.request.binding).await?;
        let next = admit(current.as_ref(), released.as_ref(), change)?;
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
