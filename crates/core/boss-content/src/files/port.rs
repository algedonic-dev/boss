//! Ports — what the file-references layer needs from infrastructure.
//!
//! Two ports, not one: the metadata layer (Postgres rows) and the
//! bytes layer (S3-compatible object storage) are genuinely different
//! adapters. Forcing them through one trait would punish either
//! adapter author. See design doc § "Two ports" for the rationale.

use std::time::Duration;

use async_trait::async_trait;
use boss_core::publisher::EventStamp;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::files::error::FileError;
use crate::files::types::{FilePin, FileRef, FileRefDraft, PinOutcome, ResourceRef};

/// Metadata persistence — the `file_refs` table behind a trait.
///
/// `insert` is the only write. Updates aren't a concept (file_refs
/// are append-only); replacement is detach-then-attach, which lands
/// as two events and two rows. `soft_delete` flips `deleted_at` on
/// the row but never touches bytes (Session 3 GC handles that).
#[async_trait]
pub trait FileRepository: Send + Sync {
    /// Insert one new row. The draft's `id` is preserved so callers
    /// can mint it ahead of time and use it as both the row PK and
    /// the audit_log event id (per the design's identity choice).
    /// Returns the persisted row with `deleted_at: None`.
    /// Refuses, writing nothing: a negative `size_bytes` and a taken
    /// id as `Validation`, and a (bucket, object_key) any row already
    /// holds — detached rows included — as `DuplicateObject(sha256)`.
    /// OUTBOX (phase 2): records `content.file.attached` (the full
    /// FileRef) in the same transaction as the row.
    async fn insert(&self, draft: FileRefDraft, stamp: &EventStamp) -> Result<FileRef, FileError>;

    /// Lookup by id. Returns `Some` even for soft-deleted rows so
    /// the audit page can render historical attachments; callers that
    /// only want live rows filter on `deleted_at.is_none()`.
    async fn get(&self, id: Uuid) -> Result<Option<FileRef>, FileError>;

    /// All live (deleted_at IS NULL) attachments for one resource,
    /// newest first by `uploaded_at`, a tie in id order (backlog
    /// be459ab9). The Session 2 HTTP layer calls
    /// this from the `<FileAttachments target_*>` Svelte component.
    async fn list_for(&self, target: &ResourceRef) -> Result<Vec<FileRef>, FileError>;

    /// All rows (live + soft-deleted) sharing this sha256. Used by
    /// the Session 3 GC sweep: an object is safe to delete only when
    /// every ref pointing at it is soft-deleted past the grace
    /// window. Returns rows newest-first, a tie in id order.
    async fn list_for_sha256(&self, sha256: &str) -> Result<Vec<FileRef>, FileError>;

    /// Mark a row soft-deleted at the given timestamp. Idempotent —
    /// re-deleting an already-deleted row is a no-op (the original
    /// timestamp is preserved for audit). Returns `NotFound` if the
    /// row id doesn't exist.
    /// OUTBOX (phase 2): records `content.file.detached`
    /// (`{file_id, target_kind, target_id, deleted_by, deleted_at}`)
    /// in-tx — and ONLY when this call actually flipped the row, so
    /// a repeat soft-delete records no duplicate event.
    /// A pinned row refuses with `Conflict(types::pinned_refusal)` and
    /// stays live (design 6ab85352 car 3): evidence bytes are never
    /// detached.
    async fn soft_delete(
        &self,
        id: Uuid,
        at: DateTime<Utc>,
        deleted_by: &str,
        stamp: &EventStamp,
    ) -> Result<(), FileError>;

    /// Pin a live row as evidence a packet's metadata references
    /// (design 6ab85352 car 3, backlog 4f8783fb). Pins are permanent:
    /// the first pin is kept, and pinning a pinned row answers
    /// `AlreadyPinned` with the row as it stands and writes nothing.
    /// Refuses, writing nothing: an unknown id as `NotFound`, a
    /// detached row as `Conflict(types::detached_pin_refusal)`, and a
    /// pin naming no packet or key as `Validation`.
    /// OUTBOX: records `content.file.pinned`
    /// (`{file_id, sha256, packet, key, pinned_by, pinned_at}`) in-tx,
    /// and only when this call pinned the row.
    async fn pin(
        &self,
        id: Uuid,
        pin: FilePin,
        stamp: &EventStamp,
    ) -> Result<PinOutcome, FileError>;
}

/// Object-storage interface — the bytes layer behind a trait.
///
/// Implementations: `LocalDiskStorage` (production — bytes under a
/// configured root directory; large files stream through the app),
/// `InMemoryFileStorage` (tests). Backends without a native presigned
/// path return `FileError::Unsupported` from `sign_*_url`; callers
/// fall back to streaming.
#[async_trait]
pub trait FileStorage: Send + Sync {
    /// Write bytes at `key`. Idempotent — re-PUTting the same key
    /// with the same content is a no-op (S3 + GCS both overwrite
    /// silently; that's the contract here). `mime` lands as
    /// `Content-Type` so direct streaming to a browser sets the
    /// right header without a separate metadata fetch.
    async fn put(&self, key: &str, bytes: Bytes, mime: &str) -> Result<(), FileError>;

    /// Read bytes back. v1 reads the whole object into memory — the
    /// design's >8MiB-signed-URL path (Session 4) avoids ever calling
    /// this on large files. A streaming variant can land later if a
    /// genuine 100MiB+ small-file case shows up.
    async fn get(&self, key: &str) -> Result<Bytes, FileError>;

    /// Remove bytes. Idempotent — deleting a missing key is OK.
    /// Called by the Session 3 GC sweep, never by the synchronous
    /// soft-delete path (the design keeps row-soft-delete and
    /// bytes-GC decoupled to support the 30-day grace window).
    async fn delete(&self, key: &str) -> Result<(), FileError>;

    /// Mint a time-bounded URL the client can GET directly. Session 4
    /// uses this for the >8MiB download path (browser fetches from
    /// the bucket, not through the gateway). `ttl` should be small
    /// (minutes, not hours) — the URL leaks scope by construction.
    async fn sign_get_url(&self, key: &str, ttl: Duration) -> Result<String, FileError>;

    /// Mint a time-bounded URL the client can PUT to directly. Session
    /// 4's large-file upload path uses this so >50MiB files don't
    /// stream through the gateway. `mime` is bound into the signature
    /// (the client must send the same Content-Type at PUT time) so a
    /// signed URL can't be used to upload a Trojan disguised as a
    /// declared mime.
    ///
    /// The URL alone is the auth — anyone holding it within `ttl` can
    /// PUT. Keep the TTL short (minutes) and treat leakage as the
    /// equivalent of leaking a one-shot upload token.
    async fn sign_put_url(&self, key: &str, mime: &str, ttl: Duration)
    -> Result<String, FileError>;

    /// Cheap existence + size check. The Session 4 finalize endpoint
    /// uses this after a presigned-URL upload to verify the bytes
    /// actually landed before INSERTing the row. Returns the recorded
    /// size in bytes, or `NotFound` if the object doesn't exist.
    async fn head(&self, key: &str) -> Result<u64, FileError>;
}
