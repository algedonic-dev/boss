//! THE TRUST AREAS, COMPILED IN (backlog 6986138a, design a1ccfebb D1).
//!
//! `infra/platform/trust-areas.toml` is the ONE list of the kinds of
//! change that cross a trust boundary (backlog 486dde37). `boss triage
//! --trust-boundary` and `boss mark` check a mark's area against it,
//! reading the file from the worktree the verb stands in
//! (`boss-cli` `trust_boundary::read_areas`). The admission tag registry
//! (e5c3ed96, design 187ab077 D3) serves the same rows as the values of
//! its trust-area kind from the jobs API, which has no worktree.
//!
//! WHY COMPILED, NOT LOADED. D1 chose the shape boss-jobs already uses
//! for superseded-areas.toml and handoffs.toml: rustc reads the file
//! through a named rust-build-stage COPY in infra/oss-quickstart/Dockerfile
//! (checked by infra/lint/the-image-carries-what-build-scripts-read.sh),
//! so a malformed or empty list fails the car's own gate instead of the
//! pod's boot — a dark system of record or a silent empty list. The
//! compiled copy and the runtime image's /opt/boss/infra/platform copy
//! come from one file in one image build.
//!
//! ONE PARSER. [`areas`] is the parser both readers use: boss-cli parses
//! the worktree's text with it, this crate the compiled text. Two parsers
//! of one file could disagree about which rows it declares.

use serde::Deserialize;

/// The trust-area list, compiled in from the one file that holds it.
pub const TRUST_AREAS_TOML: &str = include_str!("../../../../infra/platform/trust-areas.toml");

/// Where [`TRUST_AREAS_TOML`] lives, relative to the repo root.
pub const TRUST_AREAS_PATH: &str = "infra/platform/trust-areas.toml";

/// One row of the list: `name` is what a mark records, `what` the
/// sentence a triager matches a change against.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Area {
    pub name: String,
    pub what: String,
}

#[derive(Deserialize)]
struct Registry {
    #[serde(default)]
    area: Vec<Area>,
}

/// The areas a trust-area list's text declares, in its own order. A list
/// with no rows is refused: a triage that could choose from nothing
/// would refuse every mark and read as the operator's typo, and a reader
/// serving it would answer an empty list where it should name an error.
pub fn areas(toml_text: &str) -> Result<Vec<Area>, String> {
    let parsed: Registry = toml::from_str(toml_text).map_err(|e| e.to_string())?;
    if parsed.area.is_empty() {
        return Err("declares no [[area]] row — there is nothing to mark a car with".into());
    }
    Ok(parsed.area)
}

/// [`areas`] of the compiled list. Fallible, never defaulted: a caller
/// answers a failure as an error naming [`TRUST_AREAS_PATH`].
pub fn compiled() -> Result<Vec<Area>, String> {
    areas(TRUST_AREAS_TOML).map_err(|e| format!("{TRUST_AREAS_PATH}: {e}"))
}
