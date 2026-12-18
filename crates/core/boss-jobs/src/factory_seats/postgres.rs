//! Pinned reads and immutable drafts of factory seat revisions (design 1bd241ef).
//!
//! A draft lives only as its audit fact, the shape a parent routing draft
//! already has (`stations.rs`), so the revision table holds nothing a reader
//! may not select. Publishing a draft, and the authority to do it, are a
//! later car's.

use std::num::NonZeroU64;

use boss_core::partition::Partition;
use boss_core::publisher::EventStamp;
use boss_events::outbox::{StageEventError, record_event_with_cause_in_tx};
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres};
use thiserror::Error;
use uuid::Uuid;

use super::{FactorySeatRevision, SeatRevisionError};
use crate::agents::{AgentsError, AgentsRegistry, PgAgents};
use crate::events::FACTORY_SEAT_DRAFT_SAVED;

// The bound factory_seat_revisions CHECKs on document::text, held here too so
// a draft that could never be recorded is refused while its author is present.
const MAX_DOCUMENT_BYTES: i32 = 65_536;

#[derive(Debug, Error)]
pub enum RevisionReadError {
    #[error("factory seat revision storage could not be read")]
    Storage(#[source] sqlx::Error),
    #[error("registered executors could not be read for the factory seat revision")]
    Registry(#[from] AgentsError),
    #[error("stored factory seat revision is invalid: {0}")]
    Invalid(#[from] SeatRevisionError),
}

#[derive(Debug, Error)]
pub enum SeatDraftError {
    #[error("factory seat draft is invalid: {0}")]
    Invalid(#[from] SeatRevisionError),
    #[error("factory seat draft exceeds {MAX_DOCUMENT_BYTES} bytes")]
    TooLarge,
    #[error("factory seat revision {revision} is already recorded")]
    AlreadyRecorded { revision: u64 },
    #[error("factory seat draft {revision} already holds a different document")]
    Conflict { revision: u64 },
    #[error("a factory seat draft requires a real jobs service stamp")]
    Stamp,
    #[error("registered executors could not be read for the factory seat draft")]
    Registry(#[from] AgentsError),
    #[error("the audit record holds another fact under this factory seat draft's id")]
    Record,
    #[error("factory seat draft storage failed")]
    Storage(#[from] sqlx::Error),
    #[error("the factory seat draft's audit fact was refused: {0}")]
    Fact(String),
}

fn draft_id(revision: u64) -> Uuid {
    Uuid::new_v5(
        &Uuid::NAMESPACE_URL,
        format!("urn:boss:jobs:factory-seat-draft:{revision}").as_bytes(),
    )
}

/// The document already drafted under `id`. The outbox holds the fact until
/// delivery and retention leave the audit log with the only copy.
async fn drafted_in<'e, E>(exec: E, id: Uuid) -> Result<Option<Value>, SeatDraftError>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let facts: Vec<(String, String, Value)> = sqlx::query_as(
        "SELECT source, kind, payload FROM event_outbox WHERE event_id = $1
         UNION
         SELECT source, kind, payload FROM audit_log WHERE event_id = $1",
    )
    .bind(id)
    .fetch_all(exec)
    .await?;
    match facts.as_slice() {
        [] => Ok(None),
        [(source, kind, payload)]
            if source == "jobs"
                && kind == FACTORY_SEAT_DRAFT_SAVED
                && Partition::from_event_payload(payload).is_real() =>
        {
            Ok(Some(payload["document"].clone()))
        }
        _ => Err(SeatDraftError::Record),
    }
}

pub struct PgFactorySeatRevisions {
    pool: PgPool,
}

impl PgFactorySeatRevisions {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Read one complete revision and validate it against the registered executors.
    /// An absent revision gives no selection. An invalid revision or unavailable registry
    /// refuses the read, so readers cannot fall back to another revision.
    pub async fn read(
        &self,
        revision: NonZeroU64,
        agents: &dyn AgentsRegistry,
    ) -> Result<Option<FactorySeatRevision>, RevisionReadError> {
        let document: Option<String> = sqlx::query_scalar(
            "SELECT document::text FROM factory_seat_revisions WHERE revision = $1::text::numeric",
        )
        .bind(revision.to_string())
        .fetch_optional(&self.pool)
        .await
        .map_err(RevisionReadError::Storage)?;
        let Some(document) = document else {
            return Ok(None);
        };
        let registered = agents.list().await?;
        Ok(Some(FactorySeatRevision::read(&document, &registered)?))
    }

    /// Save one complete revision as an immutable draft and return its fact's id.
    /// The same document under the same number returns the same id, and another
    /// document under that number is refused.
    ///
    /// This judges the document and not the author. Whoever wires a caller owes
    /// the publication authority design 1bd241ef Q1 names.
    pub async fn stage_draft(
        &self,
        input: &str,
        stamp: &EventStamp,
    ) -> Result<Uuid, SeatDraftError> {
        // One snapshot, so the agents and their aliases are judged together.
        let mut tx = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ")
            .await?;
        let (registered, _) = PgAgents::selection_rows_budgeted_in(&mut tx, None).await?;
        let draft = FactorySeatRevision::read(input, &registered)?;
        let revision = draft.revision();
        let id = draft_id(revision);
        let document = json!(draft.document);
        let receipt = |held: Value| {
            if held == document {
                Ok(id)
            } else {
                Err(SeatDraftError::Conflict { revision })
            }
        };
        if let Some(held) = drafted_in(&mut *tx, id).await? {
            return receipt(held);
        }
        let (bytes, recorded): (i32, bool) = sqlx::query_as(
            "SELECT octet_length($1::jsonb::text), EXISTS (
                 SELECT 1 FROM factory_seat_revisions WHERE revision = $2::text::numeric)",
        )
        .bind(&document)
        .bind(revision.to_string())
        .fetch_one(&mut *tx)
        .await?;
        if bytes > MAX_DOCUMENT_BYTES {
            return Err(SeatDraftError::TooLarge);
        }
        if recorded {
            return Err(SeatDraftError::AlreadyRecorded { revision });
        }

        let mut event = stamp.event(FACTORY_SEAT_DRAFT_SAVED, json!({"document": document}));
        if event.source != "jobs" || !Partition::from_event_payload(&event.payload).is_real() {
            return Err(SeatDraftError::Stamp);
        }
        event.id = id;
        match record_event_with_cause_in_tx(&mut tx, &event, None).await {
            Ok(()) => {
                tx.commit().await?;
                Ok(id)
            }
            // Another author's draft took this number after the snapshot. Only a
            // fresh read can say whether it holds the same document.
            Err(StageEventError::Database(error)) if takes_a_drafted_id(&error) => {
                tx.rollback().await?;
                match drafted_in(&self.pool, id).await? {
                    Some(held) => receipt(held),
                    None => Err(SeatDraftError::Storage(error)),
                }
            }
            Err(StageEventError::Database(error)) => Err(SeatDraftError::Storage(error)),
            Err(StageEventError::Rejected(reason)) => Err(SeatDraftError::Fact(reason)),
        }
    }
}

fn takes_a_drafted_id(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .is_some_and(|error| error.constraint() == Some("event_outbox_event_id_key"))
}
