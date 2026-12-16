//! The one definition of `boss-dispatch-selection-parts-v1`: the manifest
//! `boss dispatch` keeps a native selection original by once its encoded
//! text outgrows one stored file (backlog 3d46864a), and the run then
//! cites the manifest in place of the text.
//!
//! WHY HERE. The writer and its strict reader live in boss-cli
//! (`dispatch_brief.rs`), and until review 16acab45 F1 the type was
//! private to it, so the pool runner's Settle seam in this crate could
//! not recognise a run citing one and judged it a run that cites some
//! other receipt (10 of 211 builder runs with a native selection, 2026-12-06
//! to 2026-12-14). Both read this type now, so the manifest cannot mean
//! one thing to the writer and another to the seam.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const SELECTION_PARTS_FORMAT: &str = "boss-dispatch-selection-parts-v1";

/// The manifest: the whole original's byte count and sha256, and the
/// ordered byte parts that hold it.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectionParts {
    pub format: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub parts: Vec<SelectionPart>,
}

/// One part: where its payload sits in the original, how long it is, and
/// the evidence reference to the framed bytes that carry it.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectionPart {
    pub offset: u64,
    pub payload_bytes: u64,
    pub reference: Value,
}

impl SelectionParts {
    /// Whether this manifest names `original` as its whole: its format,
    /// byte count and sha256. Says nothing of the parts, which a reader
    /// of the bytes verifies when it reads them.
    pub fn names(&self, original: &str) -> bool {
        self.format == SELECTION_PARTS_FORMAT
            && self.size_bytes == original.len() as u64
            && self.sha256 == boss_core::evidence::sha256_hex(original.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(original: &str) -> SelectionParts {
        SelectionParts {
            format: SELECTION_PARTS_FORMAT.into(),
            size_bytes: original.len() as u64,
            sha256: boss_core::evidence::sha256_hex(original.as_bytes()),
            parts: Vec::new(),
        }
    }

    #[test]
    fn a_manifest_names_only_the_original_its_count_and_digest_are() {
        assert!(manifest("hello").names("hello"));
        assert!(!manifest("hello").names("hellp"));
        let mut longer = manifest("hello");
        longer.size_bytes += 1;
        assert!(!longer.names("hello"));
        let mut other = manifest("hello");
        other.format = "boss-dispatch-selection-parts-v2".into();
        assert!(!other.names("hello"));
    }
}
