#[cfg(feature = "postgres")]
pub mod audit_pg;
pub mod bus;
#[cfg(feature = "events-api")]
pub mod events_api_config;
#[cfg(feature = "postgres")]
pub mod gate_evidence_pg;
#[cfg(feature = "postgres")]
pub mod integrity;
#[cfg(feature = "postgres")]
pub mod log_counts;
#[cfg(feature = "postgres")]
pub mod messages_events_pg;
pub mod original_group;
#[cfg(feature = "postgres")]
pub mod original_groups;
#[cfg(feature = "postgres")]
pub mod outbox;
#[cfg(feature = "postgres")]
pub mod outbox_http;
#[cfg(feature = "postgres")]
pub mod projection_tail;
#[cfg(feature = "postgres")]
pub mod replay;
#[cfg(feature = "postgres")]
pub mod role_tally;
pub mod store;
#[cfg(feature = "postgres")]
pub mod tail_http;

#[cfg(feature = "postgres")]
pub use audit_pg::PgAuditWriter;
#[cfg(feature = "postgres")]
pub use gate_evidence_pg::PgGateEvidence;
#[cfg(feature = "postgres")]
pub use integrity::{
    ChainBreak, CreatedAtRegression, GapReading, IdGap, IntegrityReport, check_audit_log_integrity,
};
#[cfg(feature = "postgres")]
pub use messages_events_pg::PgMessagesEventWriter;
#[cfg(feature = "postgres")]
pub use tail_http::audit_tail_router;

#[cfg(feature = "postgres")]
pub mod statement_budget;
