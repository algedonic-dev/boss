//! Read contract for one published factory seat revision (1bd241ef, 65d19d13).
//!
//! A consumer resolves the complete revision against the registered executors
//! before selecting any seat. An incomplete revision gives no default or fallback
//! seat. Launch authorization and revision publication are separate operations.

use std::collections::BTreeSet;
use std::num::NonZeroU64;

use serde::Deserialize;
use thiserror::Error;
use uuid::Uuid;

use crate::agents::AgentRow;

// A clean-turn pause must keep the seat responsive to new orders. One hour
// covers the reviewed intervals while keeping a misconfigured seat from
// sleeping through the six-hour work-session age-out (f73138e4).
const MAX_PAUSE_SECONDS: u64 = 3_600;

#[cfg(feature = "postgres")]
mod postgres;
#[cfg(feature = "postgres")]
pub use postgres::{PgFactorySeatRevisions, RevisionReadError};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum FactorySeatCli {
    Codex,
    Claude,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum FactorySeatPull {
    Manual,
    Next,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct FactorySeat {
    pub id: Uuid,
    pub name: String,
    pub agent: String,
    pub cli: FactorySeatCli,
    pub pause_seconds: u64,
    pub pull: FactorySeatPull,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SeatRevisionDocument {
    revision: NonZeroU64,
    default_seat: Uuid,
    seats: Vec<FactorySeat>,
}

#[derive(Debug)]
pub struct FactorySeatRevision {
    document: SeatRevisionDocument,
    default_index: usize,
}

#[derive(Debug, Error, Eq, PartialEq)]
pub enum SeatRevisionError {
    #[error("invalid factory seat revision document")]
    InvalidDocument,
    #[error("factory seat ID must not be nil")]
    NilId,
    #[error("factory seat {seat} repeats a seat ID")]
    DuplicateId { seat: Uuid },
    #[error(
        "factory seat {seat} name must start with a lowercase ASCII letter or digit and contain only those characters or dashes"
    )]
    InvalidName { seat: Uuid },
    #[error("factory seat {seat} repeats a seat name")]
    DuplicateName { seat: Uuid },
    #[error("factory seat {seat} pause_seconds exceeds {MAX_PAUSE_SECONDS}")]
    InvalidPause { seat: Uuid },
    #[error("factory seat {seat} must name one canonical registered executor")]
    InvalidAgent { seat: Uuid },
    #[error("factory seat {seat} repeats an executor binding")]
    DuplicateAgent { seat: Uuid },
    #[error("the default factory seat is missing from the revision")]
    UnknownDefault,
}

impl FactorySeatRevision {
    /// Validate against a complete agents registry read. Parse failures omit the
    /// raw error because its text can contain untrusted values from the row.
    pub fn read(input: &str, registered: &[AgentRow]) -> Result<Self, SeatRevisionError> {
        // Serde's derived struct also reads a sequence. A stored revision
        // uses named fields in a JSON object, so enforce the same boundary here.
        if !input.trim_start().starts_with('{') {
            return Err(SeatRevisionError::InvalidDocument);
        }
        let document: SeatRevisionDocument =
            serde_json::from_str(input).map_err(|_| SeatRevisionError::InvalidDocument)?;
        let mut ids = BTreeSet::new();
        let mut names = BTreeSet::new();
        let mut agents = BTreeSet::new();
        for seat in &document.seats {
            let id = seat.id;
            if id.is_nil() {
                return Err(SeatRevisionError::NilId);
            }
            if !ids.insert(id) {
                return Err(SeatRevisionError::DuplicateId { seat: id });
            }
            let is_slug_byte = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
            let mut name = seat.name.bytes();
            if !name.next().is_some_and(is_slug_byte)
                || !name.all(|byte| is_slug_byte(byte) || byte == b'-')
            {
                return Err(SeatRevisionError::InvalidName { seat: id });
            }
            if !names.insert(seat.name.as_str()) {
                return Err(SeatRevisionError::DuplicateName { seat: id });
            }
            if seat.pause_seconds > MAX_PAUSE_SECONDS {
                return Err(SeatRevisionError::InvalidPause { seat: id });
            }
            let mut matches = registered
                .iter()
                .filter(|agent| agent.id == seat.agent || agent.aliases.contains(&seat.agent));
            if !matches!((matches.next(), matches.next()), (Some(agent), None) if agent.id == seat.agent)
            {
                return Err(SeatRevisionError::InvalidAgent { seat: id });
            }
            if !agents.insert(seat.agent.as_str()) {
                return Err(SeatRevisionError::DuplicateAgent { seat: id });
            }
        }
        let default_index = document
            .seats
            .iter()
            .position(|seat| seat.id == document.default_seat)
            .ok_or(SeatRevisionError::UnknownDefault)?;
        Ok(Self {
            document,
            default_index,
        })
    }

    pub fn revision(&self) -> u64 {
        self.document.revision.get()
    }

    pub fn seats(&self) -> &[FactorySeat] {
        &self.document.seats
    }

    pub fn default_seat(&self) -> &FactorySeat {
        &self.seats()[self.default_index]
    }

    pub fn seat_named(&self, name: &str) -> Option<&FactorySeat> {
        self.seats().iter().find(|seat| seat.name == name)
    }
}
