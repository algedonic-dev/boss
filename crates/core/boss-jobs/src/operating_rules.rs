//! Typed content checks for authored rows (design e41d96c6 D1–D2).

use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::rule_lineage::{
    OperatingRule, OperatingRuleLineage, RuntimeRule, RuntimeRuleError, RuntimeRuleIdentity,
    RuntimeRuleReadError,
};

#[cfg(feature = "postgres")]
pub(crate) mod postgres;

pub(crate) const MAX_BODY_BYTES: usize = 16 * 1024;
const MAX_NAME_BYTES: usize = 128;
const MAX_REASON_BYTES: usize = 4096;
const MAX_PATTERN_BYTES: usize = 1024;
const MAX_REGEX_BYTES: usize = 256 * 1024;
const MAX_EXAMPLE_BYTES: usize = 1024;
const MAX_EXAMPLES_PER_PATTERN: usize = 16;

const SEAT_LIMIT_WORDINGS: RuntimeRuleIdentity = RuntimeRuleIdentity {
    name: "seat-limit-wordings",
    reader: "factory-loop",
    kind: "seat-limit-wordings",
    owner_station: "operations",
};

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
struct AuthoredSeatLimitWordings {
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

/// Provider patterns compiled by the same checks that accept a published rule.
#[derive(Debug)]
pub struct SeatLimitWordings {
    pub codex: ProviderLimitPattern,
    pub claude: ProviderLimitPattern,
}

#[derive(Debug)]
pub struct ProviderLimitPattern {
    limit: Regex,
    reset: Option<Regex>,
}

impl ProviderLimitPattern {
    pub fn is_limit(&self, message: &str) -> bool {
        self.limit.is_match(message)
    }

    /// Return a reset hint only for a message recognized as a provider limit.
    pub fn reset_hint<'a>(&self, message: &'a str) -> Option<&'a str> {
        if !self.is_limit(message) {
            return None;
        }
        self.reset
            .as_ref()?
            .captures(message)?
            .name("reset")
            .map(|matched| matched.as_str())
    }
}

/// The versioned fallback is pinned to the authored baseline in reader tests.
pub fn compiled_seat_limit_wordings() -> OperatingRule {
    const LIMIT_PATTERN: &str = r"rate[ _-]?limit|usage[ _-]?limit|capacity[ _-]?(limit|unavailable)|at capacity|model capacity|overloaded|too many requests|quota exceeded|currently experiencing high load|\b(weekly|daily|session)[ _-]limit\b|\bhit your ([[:alpha:]]+[[:blank:]]+){0,4}limit\b";
    // Capture the whole clause to keep each prefix tied to its own format.
    const RESET_PATTERN: &str = r"(?P<reset>(?:try again at|resets at)[[:blank:]]+[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z|resets[[:blank:]]+[0-9]{1,2}(?::[0-9]{2})?[ap]m[[:blank:]]+\(UTC\)[[:blank:]]*$)(?:[[:blank:].]|$)";

    OperatingRule {
        name: SEAT_LIMIT_WORDINGS.name.into(),
        version: 1,
        reader: SEAT_LIMIT_WORDINGS.reader.into(),
        kind: SEAT_LIMIT_WORDINGS.kind.into(),
        owner_station: SEAT_LIMIT_WORDINGS.owner_station.into(),
        why: "Preserve the provider limit wording and UTC reset clauses recognized by the factory loop.".into(),
        value: serde_json::json!({
            "codex": {
                "limit_pattern": LIMIT_PATTERN,
                "limit_examples": [
                    "ERROR: stream error: rate limit exceeded; flex capacity unavailable",
                    "ERROR: Your daily limit was reached.",
                    "ERROR: Session limit reached.",
                    "ERROR: Quota exceeded.",
                    "Codex is currently experiencing high load."
                ],
                "reset": {
                    "pattern": RESET_PATTERN,
                    "examples": [
                        {
                            "message": "ERROR: Your daily limit was reached. Try again at 2026-11-30T08:15:00Z.",
                            "expected": "Try again at 2026-11-30T08:15:00Z"
                        },
                        {
                            "message": "ERROR: Usage limit reached · resets 6:20am (UTC)",
                            "expected": "resets 6:20am (UTC)"
                        }
                    ]
                }
            },
            "claude": {
                "limit_pattern": format!("{LIMIT_PATTERN}|limit reached"),
                "limit_examples": [
                    "Claude AI usage limit reached",
                    "You've hit your weekly limit",
                    "API Error: Overloaded",
                    "Limit reached"
                ],
                "reset": {
                    "pattern": RESET_PATTERN,
                    "examples": [
                        {
                            "message": "You've hit your weekly limit · resets 6am (UTC)",
                            "expected": "resets 6am (UTC)"
                        },
                        {
                            "message": "Weekly limit reached. Resets at 2026-11-30T08:15:00Z.",
                            "expected": "Resets at 2026-11-30T08:15:00Z"
                        }
                    ]
                }
            }
        }),
    }
}

/// Interpret the factory loop's operating rule as typed provider patterns.
/// The caller reads the authorized lineage and supplies its existing fallback.
pub fn resolve_seat_limit_wordings<'a>(
    lineage: Result<&'a OperatingRuleLineage, RuntimeRuleReadError>,
    cached: Option<&'a OperatingRule>,
    compiled_default: &'a OperatingRule,
) -> Result<RuntimeRule<'a, SeatLimitWordings>, RuntimeRuleError> {
    SEAT_LIMIT_WORDINGS.resolve(lineage, cached, compiled_default, |value| {
        compile_seat_limit_wordings(value).ok()
    })
}

pub(crate) fn validate(row: Value) -> Result<(), String> {
    let row: AuthoredRule = serde_json::from_value(row).map_err(|error| error.to_string())?;
    check(&row)
}

fn require_unheld(key: &str) -> Result<(), WriteError> {
    if matches!(
        key,
        "seat-standby-roster" | "company-outcomes" | "native-auth-client"
    ) {
        return Err(WriteError::Held(
            "this operating rule requires David's exact-byte passkey approval; the signed publication path is unavailable".into(),
        ));
    }
    Ok(())
}

fn check_for_write(row: &AuthoredRule) -> Result<(), WriteError> {
    require_unheld(&row.kind)?;
    check(row).map_err(WriteError::Invalid)?;
    if serde_json::to_vec(row)
        .map_err(|error| WriteError::Invalid(error.to_string()))?
        .len()
        > MAX_BODY_BYTES
    {
        return Err(WriteError::Invalid(
            "the rule exceeds the authored row size limit".into(),
        ));
    }
    Ok(())
}

pub(crate) fn validate_baseline(row: &Value) -> Result<(), WriteError> {
    let row =
        AuthoredRule::deserialize(row).map_err(|error| WriteError::Invalid(error.to_string()))?;
    require_unheld(&row.name)?;
    check_for_write(&row)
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
        kind if kind == SEAT_LIMIT_WORDINGS.kind => {
            if row.reader != SEAT_LIMIT_WORDINGS.reader
                || row.owner_station != SEAT_LIMIT_WORDINGS.owner_station
            {
                return Err("seat-limit-wordings belongs to the operations factory-loop".into());
            }
            compile_seat_limit_wordings(&row.value).map(|_| ())
        }
        kind => Err(format!("unregistered rule kind: {kind}")),
    }
}

fn compile_seat_limit_wordings(value: &Value) -> Result<SeatLimitWordings, String> {
    let value = AuthoredSeatLimitWordings::deserialize(value).map_err(|error| error.to_string())?;
    Ok(SeatLimitWordings {
        codex: validate_provider("codex", &value.codex)?,
        claude: validate_provider("claude", &value.claude)?,
    })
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

fn validate_provider(
    provider: &str,
    value: &ProviderWordings,
) -> Result<ProviderLimitPattern, String> {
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
    let reset = value
        .reset
        .as_ref()
        .map(|reset| validate_reset(provider, reset, &pattern))
        .transpose()?;
    Ok(ProviderLimitPattern {
        limit: pattern,
        reset,
    })
}

fn validate_reset(
    provider: &str,
    reset: &ResetWordings,
    limit_pattern: &Regex,
) -> Result<Regex, String> {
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
    Ok(pattern)
}

#[cfg(test)]
mod reader_tests {
    use serde_json::json;

    use super::*;
    use crate::rule_lineage::{RuntimeRuleFallback, RuntimeRuleSource};

    #[test]
    fn seat_limit_default_matches_the_authored_baseline() {
        let baseline =
            boss_testing::repo_root().join("infra/platform/rules/seat-limit-wordings.toml");
        let text = std::fs::read_to_string(baseline).unwrap();
        let authored: toml::Table = toml::from_str(&text).unwrap();
        let authored = serde_json::to_value(authored).unwrap();
        validate(authored.clone()).unwrap();

        let default = compiled_seat_limit_wordings();
        assert_eq!(serde_json::to_value(&default).unwrap(), authored);
        assert_eq!(default.version, 1);
    }

    #[test]
    fn seat_limit_default_preserves_provider_wordings_and_reset_clauses() {
        let default = compiled_seat_limit_wordings();
        let rule =
            resolve_seat_limit_wordings(Err(RuntimeRuleReadError::Unavailable), None, &default)
                .unwrap();
        assert_eq!(
            rule.source,
            RuntimeRuleSource::CompiledDefault(RuntimeRuleFallback::Unavailable)
        );
        for provider in [&rule.value.codex, &rule.value.claude] {
            for wording in [
                "RATE_LIMIT exceeded",
                "flex capacity unavailable",
                "at capacity",
                "model capacity",
                "server overloaded",
                "too many requests",
                "quota exceeded",
                "currently experiencing high load",
                "session-limit reached",
                "You've hit your weekly limit",
            ] {
                assert!(provider.is_limit(wording), "{wording}");
            }
            assert_eq!(
                provider.reset_hint("Daily limit. Try again at 2026-11-30T08:15:00Z."),
                Some("Try again at 2026-11-30T08:15:00Z")
            );
            assert_eq!(
                provider.reset_hint("You've hit your weekly limit · resets 6:20am (UTC)"),
                Some("resets 6:20am (UTC)")
            );
            for wording in [
                "resets 6am (UTC)",
                "Daily limit. Try again at 6am (UTC)",
                "Daily limit. Resets 6am (PST)",
                "Daily limit. Resets at 2026-11-30T08:15:00Zextra",
            ] {
                assert_eq!(provider.reset_hint(wording), None, "{wording}");
            }
        }
        assert!(rule.value.claude.is_limit("Limit reached"));
        assert!(!rule.value.codex.is_limit("Limit reached"));
        assert!(!rule.value.claude.is_limit("The seat resumed successfully"));
    }

    fn row(version: i32) -> OperatingRule {
        OperatingRule {
            name: "seat-limit-wordings".into(),
            version,
            reader: "factory-loop".into(),
            kind: "seat-limit-wordings".into(),
            owner_station: "operations".into(),
            value: json!({
                "codex": {
                    "limit_pattern": "rate limit",
                    "limit_examples": ["Rate limit reached"]
                },
                "claude": {
                    "limit_pattern": "weekly limit",
                    "limit_examples": ["Weekly limit reached"],
                    "reset": {
                        "pattern": "resets (?<reset>[0-9]{2}:[0-9]{2} UTC)",
                        "examples": [{
                            "message": "Weekly limit reached, resets 06:00 UTC",
                            "expected": "06:00 UTC"
                        }]
                    }
                }
            }),
            why: "test fixture".into(),
        }
    }

    #[test]
    fn seat_limit_reader_uses_validated_provider_patterns_from_the_live_row() {
        let default = row(1);
        let lineage = OperatingRuleLineage {
            active: Some(row(2)),
            versions: Vec::new(),
            next_before: None,
        };
        let rule = resolve_seat_limit_wordings(Ok(&lineage), None, &default).unwrap();
        assert_eq!(rule.source, RuntimeRuleSource::Live);
        assert_eq!(rule.row.version, 2);
        assert!(rule.value.codex.is_limit("RATE LIMIT reached"));
        assert!(!rule.value.codex.is_limit("Weekly limit reached"));
        assert_eq!(
            rule.value
                .claude
                .reset_hint("Weekly limit reached, resets 06:00 UTC"),
            Some("06:00 UTC")
        );
        assert_eq!(rule.value.claude.reset_hint("resets 06:00 UTC"), None);
    }

    #[test]
    fn seat_limit_reader_uses_shared_validation_and_distinguishes_refusal() {
        let default = row(1);
        let cached = row(2);
        let mut bad = row(3);
        bad.value["claude"]["reset"]["pattern"] = json!("resets [0-9]{2}:[0-9]{2} UTC");
        assert!(validate(serde_json::to_value(&bad).unwrap()).is_err());
        let lineage = OperatingRuleLineage {
            active: Some(bad),
            versions: Vec::new(),
            next_before: None,
        };
        let rule = resolve_seat_limit_wordings(Ok(&lineage), Some(&cached), &default).unwrap();
        assert_eq!(
            rule.source,
            RuntimeRuleSource::Cached(RuntimeRuleFallback::InvalidActiveVersion)
        );
        let rule =
            resolve_seat_limit_wordings(Err(RuntimeRuleReadError::Unavailable), None, &default)
                .unwrap();
        assert_eq!(
            rule.source,
            RuntimeRuleSource::CompiledDefault(RuntimeRuleFallback::Unavailable)
        );
        assert!(matches!(
            resolve_seat_limit_wordings(
                Err(RuntimeRuleReadError::Refused),
                Some(&cached),
                &default
            ),
            Err(RuntimeRuleError::ReadRefused)
        ));
    }
}
