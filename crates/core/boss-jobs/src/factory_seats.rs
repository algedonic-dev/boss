//! Read contract for one published factory seat revision (1bd241ef, 65d19d13).
//!
//! A consumer resolves the complete revision against the registered executors
//! before selecting any seat. An incomplete revision gives no default or fallback
//! seat. Launch authorization and revision publication are separate operations.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::num::NonZeroU64;

use serde::de::{IgnoredAny, MapAccess, Visitor, value::MapAccessDeserializer};
use serde::{Deserialize, Serialize};
use serde_json::{Value, error::Category};
use serde_path_to_error::Segment;
use thiserror::Error;
use uuid::Uuid;

use crate::agents::{AgentRow, AgentsError};

// A clean-turn pause must keep the seat responsive to new orders. One hour
// covers the reviewed intervals while keeping a misconfigured seat from
// sleeping through the six-hour work-session age-out (f73138e4).
const MAX_PAUSE_SECONDS: u64 = 3_600;

// Same document bound as factory_seat_revisions. Enforce it at the HTTP
// boundary before reading the body and on the normalized JSONB at save.
pub(crate) const MAX_DOCUMENT_BYTES: usize = 65_536;

pub mod approval;
#[cfg(feature = "postgres")]
mod postgres;
#[cfg(feature = "postgres")]
pub use postgres::{PgFactorySeatRevisions, RevisionReadError};

/// One immutable draft, or the published revision recorded from it, and the SHA-256 of its normalized JSON document.
#[derive(Debug, PartialEq, Serialize)]
pub struct FactorySeatDraft {
    pub event_id: Uuid,
    pub revision: u64,
    pub digest: String,
    pub document: Value,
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
    #[error("no factory seat draft matches the specified revision and digest")]
    NotFound,
    #[error("no such factory seat revision is published")]
    Unpublished,
    /// A revision this door published no longer validates, for example
    /// because an executor it names has left the registry.
    #[error("stored factory seat revision is invalid: {0}")]
    StoredInvalid(#[source] SeatRevisionError),
    #[error(
        "factory seat revision {revision} must immediately follow published revision {newest} (0 means none)"
    )]
    OutOfSequence { revision: u64, newest: u64 },
    #[error(
        "publishing {change} requires the platform owner's separate recorded approval (design 1bd241ef Q1)"
    )]
    ApprovalRequired { change: &'static str },
    #[error("packet {packet} does not approve this factory seat publication: {why}")]
    NotApproved { packet: Uuid, why: String },
    #[error("a factory seat registry write requires a real jobs service stamp")]
    Stamp,
    #[error("registered executors could not be read for the factory seat draft")]
    Registry(#[from] AgentsError),
    #[error("factory seat registry storage is not configured")]
    Unavailable,
    #[error("the audit record does not hold a valid fact under this factory seat draft's id")]
    Record,
    #[cfg(feature = "postgres")]
    #[error("factory seat registry storage failed")]
    Storage(#[from] sqlx::Error),
    #[error("the factory seat registry's audit fact was refused: {0}")]
    Fact(String),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FactorySeatCli {
    Codex,
    Claude,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FactorySeatPull {
    Manual,
    Next,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FactorySeat {
    pub id: Uuid,
    pub name: String,
    pub agent: String,
    pub cli: FactorySeatCli,
    pub pause_seconds: u64,
    pub pull: FactorySeatPull,
    /// The interactive session that signs as this seat's agent and is never
    /// started beside it, or None (6384ea44; seats.tsv column 6). It says
    /// nothing about the seat's CLI login: that home is `agent`'s, declared
    /// in infra/platform/harnesses and read by dev-session.sh (37e71bb1).
    /// Required as a key so no revision drops it by omission.
    #[serde(deserialize_with = "Option::deserialize")]
    pub interactive_twin: Option<String>,
}

// A seat name and a twin both become tmux session names and file names on
// the pod, so both take one slug (f73138e4).
fn is_session_slug(name: &str) -> bool {
    let is_slug_byte = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    let mut bytes = name.bytes();
    bytes.next().is_some_and(is_slug_byte) && bytes.all(|byte| is_slug_byte(byte) || byte == b'-')
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SeatRevisionDocument {
    revision: NonZeroU64,
    default_seat: Uuid,
    #[serde(deserialize_with = "deserialize_seat_objects")]
    seats: Vec<FactorySeat>,
}

fn deserialize_seat_objects<'de, D>(deserializer: D) -> Result<Vec<FactorySeat>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(transparent)]
    struct SeatObject(#[serde(deserialize_with = "deserialize_seat_object")] FactorySeat);

    let rows = Vec::<SeatObject>::deserialize(deserializer)?;
    Ok(rows.into_iter().map(|row| row.0).collect())
}

fn deserialize_seat_object<'de, D>(deserializer: D) -> Result<FactorySeat, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct SeatObjectVisitor;

    impl<'de> Visitor<'de> for SeatObjectVisitor {
        type Value = FactorySeat;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a factory seat object")
        }

        fn visit_map<M: MapAccess<'de>>(self, fields: M) -> Result<Self::Value, M::Error> {
            FactorySeat::deserialize(MapAccessDeserializer::new(fields))
        }
    }

    // Serde's derived struct also accepts a positional array. Only offer it
    // a map so the same field validation and diagnostics apply to named rows.
    deserializer.deserialize_map(SeatObjectVisitor)
}

#[derive(Debug)]
pub struct FactorySeatRevision {
    document: SeatRevisionDocument,
    default_index: usize,
}

// Every key the document's schema declares. A refusal may repeat these and
// nothing else it read (70bf4ac9): any other key is the document's own text.
const DECLARED_FIELDS: [&str; 10] = [
    "revision",
    "default_seat",
    "seats",
    "id",
    "name",
    "agent",
    "cli",
    "pause_seconds",
    "pull",
    "interactive_twin",
];

/// Where a document failed to parse, carrying no text from it. For a stored
/// revision the position counts in PostgreSQL's `document::text`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DocumentFault {
    pub line: usize,
    pub column: usize,
    pub category: Category,
    /// The innermost declared field the parser had reached, as `seats[1].pull`.
    pub field: Option<String>,
}

impl DocumentFault {
    fn new(error: &serde_json::Error, path: &[Segment]) -> Self {
        let mut reached: Vec<String> = path
            .iter()
            .map_while(|segment| match segment {
                Segment::Map { key } if DECLARED_FIELDS.contains(&key.as_str()) => {
                    Some(format!(".{key}"))
                }
                Segment::Seq { index } => Some(format!("[{index}]")),
                _ => None,
            })
            .collect();
        // Serde reports an absent or repeated field against the object that
        // holds it, and names the field only in its message.
        let message = error.to_string();
        reached.extend(
            DECLARED_FIELDS
                .iter()
                .filter(|name| {
                    ["missing", "duplicate"]
                        .iter()
                        .any(|fault| message.starts_with(&format!("{fault} field `{name}`")))
                })
                .map(|name| format!(".{name}")),
        );
        let field = reached.concat();
        Self {
            line: error.line(),
            column: error.column(),
            category: error.classify(),
            field: field.strip_prefix('.').map(str::to_owned),
        }
    }
}

impl fmt::Display for DocumentFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            line,
            column,
            category,
            field,
        } = self;
        write!(f, "{category:?} error at line {line} column {column}")?;
        field.iter().try_for_each(|field| write!(f, " in {field}"))
    }
}

#[derive(Debug, Error, Eq, PartialEq)]
pub enum SeatRevisionError {
    #[error("invalid factory seat revision document: {0}")]
    InvalidDocument(DocumentFault),
    #[error("factory seat at seats[{index}] must not have a nil ID")]
    NilId { index: usize },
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
    #[error(
        "factory seat {seat} interactive_twin must start with a lowercase ASCII letter or digit and contain only those characters or dashes"
    )]
    InvalidTwin { seat: Uuid },
    #[error("factory seat {seat} interactive_twin repeats a seat name or another seat's twin")]
    DuplicateTwin { seat: Uuid },
    #[error("the default factory seat is missing from the revision")]
    UnknownDefault,
}

impl FactorySeatRevision {
    /// Validate against a complete agents registry read. A parse failure gives
    /// its position and omits serde's text, which can quote untrusted values.
    pub fn read(input: &str, registered: &[AgentRow]) -> Result<Self, SeatRevisionError> {
        // Serde's derived struct also reads a sequence. A stored revision
        // uses named fields in a JSON object, so enforce the same boundary here,
        // and with it that the whole input is one JSON value.
        serde_json::from_str::<BTreeMap<String, IgnoredAny>>(input)
            .map_err(|error| SeatRevisionError::InvalidDocument(DocumentFault::new(&error, &[])))?;
        let document: SeatRevisionDocument =
            serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(input))
                .map_err(|error| {
                    let path: Vec<Segment> = error.path().iter().cloned().collect();
                    SeatRevisionError::InvalidDocument(DocumentFault::new(error.inner(), &path))
                })?;
        let mut ids = BTreeSet::new();
        let mut names = BTreeSet::new();
        let mut agents = BTreeSet::new();
        for (index, seat) in document.seats.iter().enumerate() {
            let id = seat.id;
            if id.is_nil() {
                return Err(SeatRevisionError::NilId { index });
            }
            if !ids.insert(id) {
                return Err(SeatRevisionError::DuplicateId { seat: id });
            }
            if !is_session_slug(&seat.name) {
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
        // Twins are checked once every seat name is known: a twin is a tmux
        // session beside the seats, so it may hold no seat's name nor another
        // seat's twin, or the exclusion would compare a session with itself.
        let mut sessions = names;
        for seat in &document.seats {
            let Some(twin) = seat.interactive_twin.as_deref() else {
                continue;
            };
            if !is_session_slug(twin) {
                return Err(SeatRevisionError::InvalidTwin { seat: seat.id });
            }
            if !sessions.insert(twin) {
                return Err(SeatRevisionError::DuplicateTwin { seat: seat.id });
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
