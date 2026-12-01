//! Published rule value and bounded author-side version history (e41d96c6 D3).

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Deserialize, Serialize)]
pub struct OperatingRule {
    pub name: String,
    pub version: i32,
    pub reader: String,
    pub kind: String,
    pub owner_station: String,
    pub value: Value,
    pub why: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct OperatingRuleVersion {
    pub version: i32,
    pub status: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct OperatingRuleLineage {
    pub active: Option<OperatingRule>,
    pub versions: Vec<OperatingRuleVersion>,
    /// The next request selects versions strictly below this one.
    pub next_before: Option<i32>,
}
