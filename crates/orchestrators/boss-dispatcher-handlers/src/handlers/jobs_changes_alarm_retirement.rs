//! Eligibility for stale UNREPAIRED CHANGES alarms is shared with the jobs store.

pub use boss_jobs::changes_alarm_retirement::{StaleReason, classify_stale_alarm};
