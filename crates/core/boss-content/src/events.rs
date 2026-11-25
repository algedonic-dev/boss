//! Domain event subjects for content operations.
//!
//! Per `docs/design/projection-rebuilders.md`: state events carry
//! the full row state so the rebuild path can reconstruct
//! `bulletins` + `bulletin_dismissals` from the event log alone.
//!
//! Manual events carry the resulting section and the single newly
//! committed history version. They never invent earlier history.

pub const SECTION_CREATED: &str = "content.manual.section_created";
pub const SECTION_UPDATED: &str = "content.manual.section_updated";
pub const BASELINE_OBSERVED: &str = "content.manual.baseline_observed";

pub const BULLETIN_CREATED: &str = "content.bulletin.created";
pub const BULLETIN_UPDATED: &str = "content.bulletin.updated";
pub const BULLETIN_DELETED: &str = "content.bulletin.deleted";
pub const BULLETIN_DISMISSED: &str = "content.bulletin.dismissed";

// File references — see docs/architecture-decisions.md §Content,
// files, knowledge.
//
// `content.file.attached` payload is the full FileRef JSON so the
// rebuilder can reconstruct file_refs without reading the table; the
// event id IS the file_ref row id (per the design's identity choice).
//
// `content.file.detached` payload carries `{ file_id, target_kind,
// target_id, deleted_by, deleted_at }` so the rebuilder can flip the
// deleted_at column without a side-channel lookup.
pub const FILE_ATTACHED: &str = "content.file.attached";
pub const FILE_DETACHED: &str = "content.file.detached";

// `content.file.pinned` payload carries `{ file_id, sha256, packet,
// key, pinned_by, pinned_at }`: a packet's metadata references these
// bytes as evidence, so the row refuses its detach and the GC sweep
// keeps the bytes (design 6ab85352 car 3, backlog 4f8783fb). The
// rebuilder sets the row's pin from it, so a pin survives a rebuild.
pub const FILE_PINNED: &str = "content.file.pinned";

/// Resolve the outbox event stamp for a request. Content write
/// handlers derive identity from the X-Boss-User header, not a
/// CurrentUser extractor; the publisher's `default_actor` resolves
/// the request identity from the task-local context (else
/// `automation:content`), and its clock probe settles `_simulated` —
/// the same envelope the retired post-commit emits carried (outbox
/// phase 2).
pub(crate) async fn event_stamp(
    publisher: &Option<boss_core::publisher::DomainPublisher>,
) -> boss_core::publisher::EventStamp {
    match publisher {
        Some(p) => p.stamp_with_actor(p.default_actor()).await,
        None => boss_core::publisher::EventStamp::new(
            "content",
            boss_core::actor::ActorId::Automation("content".into()),
        ),
    }
}
