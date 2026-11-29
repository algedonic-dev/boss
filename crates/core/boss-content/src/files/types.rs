//! Domain types for file references.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// What primitive a file is attached to.
///
/// Per design Q6, all four are first-class targets — a file can be
/// attached to a Subject (KB artifact), Job (deliverable), Step (proof
/// of work), or Event (audit-log evidence).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResourceKind {
    Subject,
    Job,
    Step,
    Event,
}

impl ResourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Subject => "subject",
            Self::Job => "job",
            Self::Step => "step",
            Self::Event => "event",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "subject" => Some(Self::Subject),
            "job" => Some(Self::Job),
            "step" => Some(Self::Step),
            "event" => Some(Self::Event),
            _ => None,
        }
    }
}

/// Pointer to the resource a file is attached to.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ResourceRef {
    pub kind: ResourceKind,
    pub id: String,
}

/// A persisted file reference. Returned by reads + by inserts after
/// the row + bytes both committed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRef {
    /// Mirrors the audit_log event id of the `content.file.attached`
    /// event that created this row. Per the design's identity choice
    /// (line 96): rebuild reuses the event id as the row id, giving
    /// idempotent re-application of the rebuild.
    pub id: Uuid,
    pub target: ResourceRef,
    pub bucket: String,
    pub object_key: String,
    pub sha256: String,
    pub size_bytes: i64,
    pub mime: String,
    pub filename: String,
    pub uploaded_by: String,
    pub uploaded_at: DateTime<Utc>,
    /// Soft-delete marker. When `Some`, the row is hidden from
    /// `list_for` but still exists for audit. Bytes get GC'd
    /// separately (see Session 3).
    pub deleted_at: Option<DateTime<Utc>>,
    /// Set when a packet's metadata names these bytes as evidence
    /// (design 6ab85352 car 3, backlog 4f8783fb): a pinned row refuses
    /// its detach and the GC sweep keeps its bytes. Absent on the
    /// `content.file.attached` payload — a row is attached unpinned and
    /// pinned by its own `content.file.pinned` event — so an older
    /// payload or reader sees exactly the shape it always did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<FilePin>,
}

/// Who holds a file as evidence: the packet whose metadata references
/// its bytes through `$evidence`, the key that reference sits under,
/// and who recorded the pin when. A pin is never released — evidence is
/// permanent — so the FIRST pin is the one a row keeps, and a second
/// referrer's pin is an idempotent no-op (`PinOutcome::AlreadyPinned`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilePin {
    pub packet: String,
    pub key: String,
    pub pinned_by: String,
    pub pinned_at: DateTime<Utc>,
}

impl FilePin {
    /// Both adapters refuse a pin naming no packet or no key before
    /// writing anything: a pin nobody can trace to its reference is
    /// the unexplained hold the pin exists to replace.
    pub fn validate(&self) -> Result<(), crate::files::error::FileError> {
        if self.packet.trim().is_empty() || self.key.trim().is_empty() {
            return Err(crate::files::error::FileError::Validation(
                "a pin names the packet and the metadata key that reference the bytes".into(),
            ));
        }
        Ok(())
    }
}

/// What `FileRepository::pin` did: pinned the row now (one
/// `content.file.pinned` event), or found it already pinned (no event;
/// the row answers the pin it already had).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PinOutcome {
    Pinned(FileRef),
    AlreadyPinned(FileRef),
}

/// The words of a refused detach of a pinned row, spelled once so the
/// two adapters cannot word it differently (CLAUDE.md §9a). It names
/// the referencing packet and key, which is what a person needs to go
/// read why the bytes are held.
pub fn pinned_refusal(id: uuid::Uuid, pin: &FilePin) -> String {
    format!(
        "file {id} is pinned as evidence: packet {} references its bytes under key {} \
         (pinned {} by {}); evidence bytes are never detached",
        pin.packet,
        pin.key,
        pin.pinned_at.to_rfc3339(),
        pin.pinned_by
    )
}

/// The words of a refused pin on a detached row: bytes already on
/// their way to the GC sweep cannot become evidence.
pub fn detached_pin_refusal(id: uuid::Uuid) -> String {
    format!("file {id} is detached; a detached file cannot be pinned as evidence")
}

/// Pre-insert shape — the caller (Session 2's HTTP handler) fills
/// this after streaming the body, computing sha256, and writing the
/// object. Repository turns it into a `FileRef` row.
///
/// Carries `id` so the HTTP layer can mint a Uuid first, emit the
/// `content.file.attached` event with that id, and then call
/// `insert` — keeping row id ≡ event id (design line 96).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRefDraft {
    pub id: Uuid,
    pub target: ResourceRef,
    pub bucket: String,
    pub object_key: String,
    pub sha256: String,
    pub size_bytes: i64,
    pub mime: String,
    pub filename: String,
    pub uploaded_by: String,
    pub uploaded_at: DateTime<Utc>,
}

impl FileRefDraft {
    /// What both `FileRepository` adapters refuse before writing
    /// anything. The table CHECKs `size_bytes >= 0`; until the
    /// adapters-agree suite (backlog be459ab9) Postgres answered a
    /// negative size with that CHECK's raw text as a `Repository`
    /// error and the in-memory double stored it. One definition, so
    /// the two cannot word it differently.
    pub fn validate(&self) -> Result<(), crate::files::error::FileError> {
        if self.size_bytes < 0 {
            return Err(crate::files::error::FileError::Validation(format!(
                "size_bytes must not be negative, got {}",
                self.size_bytes
            )));
        }
        Ok(())
    }

    /// Convenience for tests + HTTP layer: turn a draft into a row
    /// shape with `deleted_at: None`. Repository implementations are
    /// free to use this or build the FileRef themselves.
    pub fn into_ref(self) -> FileRef {
        FileRef {
            id: self.id,
            target: self.target,
            bucket: self.bucket,
            object_key: self.object_key,
            sha256: self.sha256,
            size_bytes: self.size_bytes,
            mime: self.mime,
            filename: self.filename,
            uploaded_by: self.uploaded_by,
            uploaded_at: self.uploaded_at,
            deleted_at: None,
            pin: None,
        }
    }
}
