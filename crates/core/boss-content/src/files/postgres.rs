//! Postgres adapter for `FileRepository`.
//!
//! Schema lives in `infra/postgres/schema/07-content.sql` (table `file_refs`).
//! This adapter is a straight CRUD mapping; the only non-obvious bit
//! is that `(bucket, object_key)` UNIQUE means two live refs sharing
//! the same `sha256/<hash>` key would conflict at INSERT — which is
//! the dedup contract: the caller should `list_for_sha256` first and
//! reuse the existing object_key when uploading bytes that already
//! exist.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::files::error::FileError;
use crate::files::port::FileRepository;
use crate::files::types::{
    FilePin, FileRef, FileRefDraft, PinOutcome, ResourceKind, ResourceRef, detached_pin_refusal,
    pinned_refusal,
};

pub struct PgFileRepository {
    pool: PgPool,
}

impl PgFileRepository {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

fn store(e: sqlx::Error) -> FileError {
    FileError::Repository(e.to_string())
}

/// The INSERT's refusals, in the words the in-memory double uses.
/// Until the adapters-agree suite (backlog be459ab9) a taken key
/// answered `DuplicateObject` carrying the constraint's raw message
/// where the variant's Display promises the sha256, and a taken id
/// answered `Repository` carrying the primary key's raw text (a 500
/// at the door). Any other failure stays `Repository`.
fn refused_insert(e: sqlx::Error, draft: &FileRefDraft) -> FileError {
    if let sqlx::Error::Database(db_err) = &e {
        match db_err.constraint() {
            Some("file_refs_bucket_object_key_key") => {
                return FileError::DuplicateObject(draft.sha256.clone());
            }
            Some("file_refs_pkey") => {
                return FileError::Validation(format!("file {} already exists", draft.id));
            }
            _ => {}
        }
    }
    store(e)
}

fn row_to_file_ref(row: &sqlx::postgres::PgRow) -> Result<FileRef, FileError> {
    let kind_str: String = row.get("target_kind");
    let kind = ResourceKind::parse(&kind_str)
        .ok_or_else(|| FileError::Repository(format!("unknown target_kind in row: {kind_str}")))?;
    Ok(FileRef {
        id: row.get("id"),
        target: ResourceRef {
            kind,
            id: row.get("target_id"),
        },
        bucket: row.get("bucket"),
        object_key: row.get("object_key"),
        sha256: row.get("sha256"),
        size_bytes: row.get("size_bytes"),
        mime: row.get("mime"),
        filename: row.get("filename"),
        uploaded_by: row.get("uploaded_by"),
        uploaded_at: row.get("uploaded_at"),
        deleted_at: row.get("deleted_at"),
        pin: row
            .get::<Option<serde_json::Value>, _>("pin")
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e| FileError::Repository(format!("unreadable pin in row: {e}")))?,
    })
}

/// Every column `row_to_file_ref` reads, spelled once for each SELECT
/// and RETURNING.
const COLUMNS: &str = "id, target_kind, target_id, bucket, object_key, \
     sha256, size_bytes, mime, filename, uploaded_by, uploaded_at, deleted_at, pin";

fn pin_json(pin: &FilePin) -> Result<serde_json::Value, FileError> {
    serde_json::to_value(pin).map_err(|e| FileError::Repository(format!("pin: {e}")))
}

#[async_trait]
impl FileRepository for PgFileRepository {
    async fn insert(
        &self,
        draft: FileRefDraft,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<FileRef, FileError> {
        draft.validate()?;
        let mut tx = self.pool.begin().await.map_err(store)?;
        sqlx::query(
            "INSERT INTO file_refs (
                id, target_kind, target_id, bucket, object_key,
                sha256, size_bytes, mime, filename,
                uploaded_by, uploaded_at, deleted_at
             ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,NULL)",
        )
        .bind(draft.id)
        .bind(draft.target.kind.as_str())
        .bind(&draft.target.id)
        .bind(&draft.bucket)
        .bind(&draft.object_key)
        .bind(&draft.sha256)
        .bind(draft.size_bytes)
        .bind(&draft.mime)
        .bind(&draft.filename)
        .bind(&draft.uploaded_by)
        .bind(draft.uploaded_at)
        .execute(&mut *tx)
        .await
        .map_err(|e| refused_insert(e, &draft))?;
        let row = draft.into_ref();
        // OUTBOX (phase 2): the attached event (the full FileRef —
        // its event id IS the row id per the design's identity
        // choice) records with the row.
        let event = stamp.event(
            crate::events::FILE_ATTACHED,
            serde_json::to_value(&row).unwrap_or_default(),
        );
        boss_events::outbox::record_event_in_tx(&mut tx, &event)
            .await
            .map_err(FileError::Storage)?;
        tx.commit().await.map_err(store)?;
        Ok(row)
    }

    async fn get(&self, id: Uuid) -> Result<Option<FileRef>, FileError> {
        let row = sqlx::query(&format!("SELECT {COLUMNS} FROM file_refs WHERE id = $1"))
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(store)?;
        row.as_ref().map(row_to_file_ref).transpose()
    }

    async fn list_for(&self, target: &ResourceRef) -> Result<Vec<FileRef>, FileError> {
        let rows = sqlx::query(&format!(
            "SELECT {COLUMNS}
             FROM file_refs
             WHERE target_kind = $1 AND target_id = $2
               AND deleted_at IS NULL
             ORDER BY uploaded_at DESC, id"
        ))
        .bind(target.kind.as_str())
        .bind(&target.id)
        .fetch_all(&self.pool)
        .await
        .map_err(store)?;
        rows.iter().map(row_to_file_ref).collect()
    }

    async fn list_for_sha256(&self, sha256: &str) -> Result<Vec<FileRef>, FileError> {
        let rows = sqlx::query(&format!(
            "SELECT {COLUMNS}
             FROM file_refs
             WHERE sha256 = $1
             ORDER BY uploaded_at DESC, id"
        ))
        .bind(sha256)
        .fetch_all(&self.pool)
        .await
        .map_err(store)?;
        rows.iter().map(row_to_file_ref).collect()
    }

    async fn soft_delete(
        &self,
        id: Uuid,
        at: DateTime<Utc>,
        deleted_by: &str,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<(), FileError> {
        let mut tx = self.pool.begin().await.map_err(store)?;
        // The deleted_at IS NULL guard preserves the original
        // timestamp on a re-delete ("first timestamp wins") AND
        // doubles as the event gate: RETURNING yields the row only
        // when THIS call flipped it, so a repeat soft-delete records
        // no duplicate detached event. The pin IS NULL guard keeps
        // evidence live (design 6ab85352 car 3): the row lock makes a
        // concurrent pin and detach serialise, and the loser re-reads
        // the row below.
        let flipped: Option<(String, String)> = sqlx::query_as(
            "UPDATE file_refs
             SET deleted_at = $2
             WHERE id = $1 AND deleted_at IS NULL AND pin IS NULL
             RETURNING target_kind, target_id",
        )
        .bind(id)
        .bind(at)
        .fetch_optional(&mut *tx)
        .await
        .map_err(store)?;
        match flipped {
            Some((target_kind, target_id)) => {
                // OUTBOX (phase 2): the detached event records with
                // the flip.
                let event = stamp.event(
                    crate::events::FILE_DETACHED,
                    serde_json::json!({
                        "file_id": id,
                        "target_kind": target_kind,
                        "target_id": target_id,
                        "deleted_by": deleted_by,
                        "deleted_at": at,
                    }),
                );
                boss_events::outbox::record_event_in_tx(&mut tx, &event)
                    .await
                    .map_err(FileError::Storage)?;
                tx.commit().await.map_err(store)?;
            }
            None => {
                // Missing row, a pinned live row, or an already-deleted
                // no-op.
                let Some(row) = self.get(id).await? else {
                    return Err(FileError::NotFound(id.to_string()));
                };
                if let (None, Some(pin)) = (row.deleted_at, &row.pin) {
                    return Err(FileError::Conflict(pinned_refusal(id, pin)));
                }
            }
        }
        Ok(())
    }

    async fn pin(
        &self,
        id: Uuid,
        pin: FilePin,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<PinOutcome, FileError> {
        pin.validate()?;
        let mut tx = self.pool.begin().await.map_err(store)?;
        // Guarded like the detach: only a live, unpinned row is pinned,
        // and RETURNING is the event gate, so a retried or second pin
        // records nothing and the first pin stands.
        let pinned = sqlx::query(&format!(
            "UPDATE file_refs
             SET pin = $2
             WHERE id = $1 AND deleted_at IS NULL AND pin IS NULL
             RETURNING {COLUMNS}"
        ))
        .bind(id)
        .bind(pin_json(&pin)?)
        .fetch_optional(&mut *tx)
        .await
        .map_err(store)?;
        match pinned {
            Some(row) => {
                let row = row_to_file_ref(&row)?;
                let event = stamp.event(
                    crate::events::FILE_PINNED,
                    serde_json::json!({
                        "file_id": id,
                        "sha256": row.sha256,
                        "packet": pin.packet,
                        "key": pin.key,
                        "pinned_by": pin.pinned_by,
                        "pinned_at": pin.pinned_at,
                    }),
                );
                boss_events::outbox::record_event_in_tx(&mut tx, &event)
                    .await
                    .map_err(FileError::Storage)?;
                tx.commit().await.map_err(store)?;
                Ok(PinOutcome::Pinned(row))
            }
            None => {
                drop(tx);
                let Some(row) = self.get(id).await? else {
                    return Err(FileError::NotFound(id.to_string()));
                };
                if row.deleted_at.is_some() {
                    return Err(FileError::Conflict(detached_pin_refusal(id)));
                }
                if row.pin.is_none() {
                    // The guarded UPDATE matched nothing, yet the row
                    // reads live and unpinned: say so rather than
                    // answer a pin that does not exist.
                    return Err(FileError::Repository(format!(
                        "file {id}: pin matched no row but the row reads live and unpinned"
                    )));
                }
                Ok(PinOutcome::AlreadyPinned(row))
            }
        }
    }
}
