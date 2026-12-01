//! Typed content checks for authored rows (design e41d96c6 D1–D2).

use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[cfg(feature = "postgres")]
pub(crate) mod postgres;

pub(crate) const MAX_BODY_BYTES: usize = 16 * 1024;
const MAX_NAME_BYTES: usize = 128;
const MAX_REASON_BYTES: usize = 4096;
const MAX_PATTERN_BYTES: usize = 1024;
const MAX_REGEX_BYTES: usize = 256 * 1024;
const MAX_EXAMPLE_BYTES: usize = 1024;
const MAX_EXAMPLES_PER_PATTERN: usize = 16;

/// A direct registry write. Held kinds cannot use this port.
#[derive(Debug)]
pub enum Mutation {
    Publish(Value),
    Revert { to: i32, over: i32, why: String },
}

#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Held(String),
    #[error("version conflict: {reason}")]
    Conflict { newest: i32, reason: String },
    #[error("published operating rule {name} v{version} was not found")]
    NotFound { name: String, version: i32 },
    #[error("operating-rule writes are not configured")]
    Unavailable,
    #[error("operating-rule storage failure: {0}")]
    Storage(String),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct AuthoredRule {
    name: String,
    version: i32,
    reader: String,
    kind: String,
    owner_station: String,
    value: Value,
    why: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SeatLimitWordings {
    codex: ProviderWordings,
    claude: ProviderWordings,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProviderWordings {
    limit_pattern: String,
    limit_examples: Vec<String>,
    reset: Option<ResetWordings>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResetWordings {
    pattern: String,
    examples: Vec<ResetExample>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResetExample {
    message: String,
    expected: String,
}

pub(crate) fn validate(row: Value) -> Result<(), String> {
    let row: AuthoredRule = serde_json::from_value(row).map_err(|error| error.to_string())?;
    check(&row)
}

fn check(row: &AuthoredRule) -> Result<(), String> {
    if !bounded_text(&row.name, MAX_NAME_BYTES) {
        return Err(format!(
            "name must contain 1–{MAX_NAME_BYTES} bytes of text"
        ));
    }
    if row.version < 1 {
        return Err("version must be positive".into());
    }
    if !bounded_text(&row.why, MAX_REASON_BYTES) {
        return Err(format!(
            "why must contain 1–{MAX_REASON_BYTES} bytes of text"
        ));
    }
    match row.kind.as_str() {
        "seat-limit-wordings" => {
            if row.reader != "factory-loop" || row.owner_station != "operations" {
                return Err("seat-limit-wordings belongs to the operations factory-loop".into());
            }
            let value =
                SeatLimitWordings::deserialize(&row.value).map_err(|error| error.to_string())?;
            validate_provider("codex", &value.codex)?;
            validate_provider("claude", &value.claude)
        }
        kind => Err(format!("unregistered rule kind: {kind}")),
    }
}

fn bounded_text(text: &str, limit: usize) -> bool {
    text.len() <= limit && !text.trim().is_empty()
}

fn compile(path: &str, pattern: &str) -> Result<Regex, String> {
    if !bounded_text(pattern, MAX_PATTERN_BYTES) {
        return Err(format!(
            "{path} must contain 1–{MAX_PATTERN_BYTES} bytes of text"
        ));
    }
    let regex = RegexBuilder::new(pattern)
        .case_insensitive(true)
        .size_limit(MAX_REGEX_BYTES)
        .build()
        .map_err(|error| format!("{path} does not compile: {error}"))?;
    if regex.is_match("") {
        return Err(format!("{path} matches an empty message"));
    }
    Ok(regex)
}

fn validate_provider(provider: &str, value: &ProviderWordings) -> Result<(), String> {
    let pattern = compile(&format!("{provider}.limit_pattern"), &value.limit_pattern)?;
    if !(1..=MAX_EXAMPLES_PER_PATTERN).contains(&value.limit_examples.len()) {
        return Err(format!(
            "{provider}.limit_examples must contain 1–{MAX_EXAMPLES_PER_PATTERN} messages"
        ));
    }
    for (index, example) in value.limit_examples.iter().enumerate() {
        if !bounded_text(example, MAX_EXAMPLE_BYTES) {
            return Err(format!(
                "{provider}.limit_examples[{index}] is blank or too long"
            ));
        }
        if !pattern.is_match(example) {
            return Err(format!(
                "{provider}.limit_pattern does not match limit example {index}"
            ));
        }
    }
    if let Some(reset) = &value.reset {
        validate_reset(provider, reset, &pattern)?;
    }
    Ok(())
}

fn validate_reset(
    provider: &str,
    reset: &ResetWordings,
    limit_pattern: &Regex,
) -> Result<(), String> {
    let pattern = compile(&format!("{provider}.reset.pattern"), &reset.pattern)?;
    if !pattern.capture_names().any(|name| name == Some("reset")) {
        return Err(format!(
            "{provider}.reset.pattern needs a named reset capture"
        ));
    }
    if !(1..=MAX_EXAMPLES_PER_PATTERN).contains(&reset.examples.len()) {
        return Err(format!(
            "{provider}.reset.examples must contain 1–{MAX_EXAMPLES_PER_PATTERN} messages"
        ));
    }
    for (index, example) in reset.examples.iter().enumerate() {
        if !bounded_text(&example.message, MAX_EXAMPLE_BYTES)
            || !bounded_text(&example.expected, MAX_EXAMPLE_BYTES)
        {
            return Err(format!(
                "{provider}.reset.examples[{index}] has blank or long text"
            ));
        }
        if !limit_pattern.is_match(&example.message) {
            return Err(format!(
                "{provider}.limit_pattern does not match reset example {index}"
            ));
        }
        let extracted = pattern
            .captures(&example.message)
            .and_then(|captures| captures.name("reset"))
            .map(|capture| capture.as_str());
        if extracted != Some(example.expected.as_str()) {
            return Err(format!(
                "{provider}.reset.pattern does not extract reset example {index}"
            ));
        }
    }
    Ok(())
}
