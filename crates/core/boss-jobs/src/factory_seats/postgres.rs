//! Pinned reads and immutable draft and publication records (design 1bd241ef).
//!
//! A draft lives only as its audit fact, the shape a parent routing draft
//! already has (`stations.rs`), so the revision table holds nothing a reader
//! may not select. Publication appends a revision and its audit fact together.

use std::collections::BTreeMap;
use std::num::NonZeroU64;

use boss_core::partition::Partition;
use boss_core::publisher::EventStamp;
use boss_events::outbox::{StageEventError, record_event_with_cause_in_tx};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres};
use thiserror::Error;
use uuid::Uuid;

use super::{
    FactorySeatDraft, FactorySeatRevision, MAX_DOCUMENT_BYTES, SeatDraftError, SeatRevisionError,
};
use crate::agents::{AgentsError, AgentsRegistry, PgAgents};
use crate::events::{FACTORY_SEAT_DRAFT_SAVED, FACTORY_SEAT_PUBLISHED};

#[derive(Debug, Error)]
pub enum RevisionReadError {
    #[error("factory seat revision storage could not be read")]
    Storage(#[source] sqlx::Error),
    #[error("registered executors could not be read for the factory seat revision")]
    Registry(#[from] AgentsError),
    #[error("stored factory seat revision is invalid: {0}")]
    Invalid(#[from] SeatRevisionError),
}

fn draft_id(revision: u64) -> Uuid {
    Uuid::new_v5(
        &Uuid::NAMESPACE_URL,
        format!("urn:boss:jobs:factory-seat-draft:{revision}").as_bytes(),
    )
}

fn draft_receipt(mut document: Value, revision: u64) -> Result<FactorySeatDraft, SeatDraftError> {
    if document["revision"].as_u64() != Some(revision) {
        return Err(SeatDraftError::Record);
    }
    // JSONB can reorder object keys. Use the same sorted compact JSON before
    // saving and after reading it, preserving the order of the seat array.
    document.sort_all_objects();
    let digest = hex::encode(Sha256::digest(document.to_string()));
    Ok(FactorySeatDraft {
        event_id: draft_id(revision),
        revision,
        digest,
        document,
    })
}

async fn exact_draft<'e, E>(
    exec: E,
    revision: u64,
    digest: &str,
) -> Result<FactorySeatDraft, SeatDraftError>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let document = drafted_in(exec, draft_id(revision))
        .await?
        .ok_or(SeatDraftError::NotFound)?;
    let draft = draft_receipt(document, revision)?;
    if draft.digest != digest {
        return Err(SeatDraftError::NotFound);
    }
    Ok(draft)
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

/// Who approved publishing this draft on `packet`, read under the packet's
/// lock in the publishing transaction. A cancellation or edit that commits
/// while this waits is a serialization failure under the transaction's one
/// snapshot, and it withdraws the approval like any other refusal.
async fn approved_in(
    tx: &mut sqlx::PgConnection,
    packet: Uuid,
    revision: u64,
    digest: &str,
) -> Result<Vec<String>, SeatDraftError> {
    let refused = |why: String| SeatDraftError::NotApproved { packet, why };
    let held = match crate::passkey_approval::read_in(tx, packet).await {
        Ok(held) => held.ok_or_else(|| refused("it is not on the record".into()))?,
        Err(error) if changed_since_the_snapshot(&error) => {
            return Err(refused("it changed while it was being judged".into()));
        }
        Err(error) => return Err(error.into()),
    };
    super::approval::judge(
        &held,
        revision,
        digest,
        &crate::publish_passkey::approvers(),
    )
    .map_err(refused)
}

fn changed_since_the_snapshot(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .is_some_and(|error| error.code().as_deref() == Some("40001"))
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
        Ok(self.save_draft(input, stamp).await?.event_id)
    }

    pub async fn save_draft(
        &self,
        input: &str,
        stamp: &EventStamp,
    ) -> Result<FactorySeatDraft, SeatDraftError> {
        // One snapshot, so the agents and their aliases are judged together.
        let mut tx = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ")
            .await?;
        let (registered, _) = PgAgents::selection_rows_budgeted_in(&mut tx, None).await?;
        let draft = FactorySeatRevision::read(input, &registered)?;
        let revision = draft.revision();
        let draft = draft_receipt(json!(draft.document), revision)?;
        let id = draft.event_id;
        let receipt = |held: Value| {
            let held = draft_receipt(held, revision)?;
            if held.document == draft.document {
                Ok(held)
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
        .bind(&draft.document)
        .bind(revision.to_string())
        .fetch_one(&mut *tx)
        .await?;
        if bytes as usize > MAX_DOCUMENT_BYTES {
            return Err(SeatDraftError::TooLarge);
        }
        if recorded {
            return Err(SeatDraftError::AlreadyRecorded { revision });
        }

        let mut event = stamp.event(
            FACTORY_SEAT_DRAFT_SAVED,
            json!({"document": draft.document}),
        );
        if event.source != "jobs" || !Partition::from_event_payload(&event.payload).is_real() {
            return Err(SeatDraftError::Stamp);
        }
        event.id = id;
        match record_event_with_cause_in_tx(&mut tx, &event, None).await {
            Ok(()) => {
                tx.commit().await?;
                Ok(draft)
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

    pub async fn read_draft(
        &self,
        revision: NonZeroU64,
        digest: &str,
    ) -> Result<FactorySeatDraft, SeatDraftError> {
        exact_draft(&self.pool, revision.get(), digest).await
    }

    /// The published revision named, or the newest: what every seat consumer
    /// starts from (design 1bd241ef). It is answered in the shape its draft
    /// was, so its digest is the one the publication was approved under. A
    /// newest revision that does not validate refuses the read; an older one
    /// is never answered in its place. Revisions are appended and never
    /// changed, so finding the newest and reading it need no transaction.
    pub async fn read_published(
        &self,
        revision: Option<NonZeroU64>,
        agents: &dyn AgentsRegistry,
    ) -> Result<FactorySeatDraft, SeatDraftError> {
        let revision = match revision {
            Some(named) => named,
            None => {
                let newest: Option<String> =
                    sqlx::query_scalar("SELECT max(revision)::text FROM factory_seat_revisions")
                        .fetch_one(&self.pool)
                        .await?;
                newest
                    .ok_or(SeatDraftError::Unpublished)?
                    .parse()
                    .map_err(|_| SeatDraftError::Record)?
            }
        };
        let published = self
            .read(revision, agents)
            .await
            .map_err(|error| match error {
                RevisionReadError::Storage(error) => SeatDraftError::Storage(error),
                RevisionReadError::Registry(error) => SeatDraftError::Registry(error),
                RevisionReadError::Invalid(error) => SeatDraftError::StoredInvalid(error),
            })?
            .ok_or(SeatDraftError::Unpublished)?;
        draft_receipt(json!(published.document), published.revision())
    }

    /// Publish the exact draft over the newest revision. The first revision and
    /// a changed executor binding need `approval`, the packet the platform
    /// owner signed for this draft (`super::approval`). A named approval is
    /// judged even where none is needed, so the fact credits only a real one.
    pub async fn publish_draft(
        &self,
        revision: NonZeroU64,
        digest: &str,
        approval: Option<Uuid>,
        stamp: &EventStamp,
    ) -> Result<FactorySeatDraft, SeatDraftError> {
        let revision = revision.get();
        let mut tx = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ")
            .await?;
        // Take the lineage lock before any data read. A waiting publisher's
        // first snapshot must include the winner, even when no row existed.
        sqlx::query("LOCK TABLE factory_seat_revisions IN SHARE ROW EXCLUSIVE MODE")
            .execute(&mut *tx)
            .await?;
        let draft = exact_draft(&mut *tx, revision, digest).await?;
        let active: Option<(String, String)> = sqlx::query_as(
            "SELECT revision::text, document::text FROM factory_seat_revisions
             ORDER BY revision DESC LIMIT 1",
        )
        .fetch_optional(&mut *tx)
        .await?;
        let newest = active
            .as_ref()
            .map(|(version, _)| version.parse::<u64>())
            .transpose()
            .map_err(|_| SeatDraftError::Record)?
            .unwrap_or(0);
        if newest.checked_add(1) != Some(revision) {
            return Err(SeatDraftError::OutOfSequence { revision, newest });
        }
        let (registered, _) = PgAgents::selection_rows_budgeted_in(&mut tx, None).await?;
        let proposed = FactorySeatRevision::read(&draft.document.to_string(), &registered)?;
        let mut fact = json!({
            "draft_event_id": draft.event_id,
            "digest": draft.digest,
            "document": draft.document,
        });
        if let Some(packet) = approval {
            let approved_by = approved_in(&mut tx, packet, revision, digest).await?;
            fact["approval"] = json!({"packet": packet, "approved_by": approved_by});
        } else {
            let Some((_, active)) = active else {
                return Err(SeatDraftError::ApprovalRequired {
                    change: "the first factory seat revision",
                });
            };
            let current = FactorySeatRevision::read(&active, &registered)?;
            // UUID, not name or array position, identifies a seat. The strict
            // document schema takes no namespace, controller or credential fields.
            let bindings = |revision: &FactorySeatRevision| -> BTreeMap<_, _> {
                revision
                    .seats()
                    .iter()
                    .map(|seat| (seat.id, seat.agent.clone()))
                    .collect()
            };
            if bindings(&current) != bindings(&proposed) {
                return Err(SeatDraftError::ApprovalRequired {
                    change: "a change to the executor bindings",
                });
            }
        }

        let event = stamp.event(FACTORY_SEAT_PUBLISHED, fact);
        if event.source != "jobs" || !Partition::from_event_payload(&event.payload).is_real() {
            return Err(SeatDraftError::Stamp);
        }
        sqlx::query(
            "INSERT INTO factory_seat_revisions (revision, document, recorded_by, recorded_at)
             VALUES ($1::text::numeric, $2, $3, $4)",
        )
        .bind(revision.to_string())
        .bind(&draft.document)
        .bind(stamp.actor().to_string())
        .bind(event.timestamp)
        .execute(&mut *tx)
        .await?;
        record_event_with_cause_in_tx(&mut tx, &event, None)
            .await
            .map_err(|error| match error {
                StageEventError::Database(error) => SeatDraftError::Storage(error),
                StageEventError::Rejected(reason) => SeatDraftError::Fact(reason),
            })?;
        tx.commit().await?;
        Ok(draft)
    }
}

fn takes_a_drafted_id(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .is_some_and(|error| error.constraint() == Some("event_outbox_event_id_key"))
}
