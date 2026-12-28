//! Typed content checks for authored rows (design e41d96c6 D1–D2).

use std::collections::VecDeque;
use std::io::BufRead;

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
/// The last lines of a failed turn in which a limit is looked for.
const TAIL_LINES: usize = 20;
const MAX_RESET_LINE: usize = 4096;
/// Maximum recorded turn output the factory limit readers will classify.
pub const MAX_TURN_BYTES: u64 = 64 * 1024 * 1024;

// Every authored pattern faces the same negative controls, including rows
// published before this check. These diagnostics signal unrelated failures.
const ORDINARY_FAILURE_EXAMPLES: &[&str] = &[
    "ERROR: no rollout found",
    "Error: thread/resume failed",
    "ERROR: TLS handshake failed",
    "API Error: Authentication failed",
    "No conversation found",
    "Not logged in",
];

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
    /// What this provider's CLI adds to [`CLI_ERROR_PREFIXES`].
    own_errors: &'static [&'static str],
    is_claude: bool,
}

pub struct SeatLimitEvidence {
    pub limit: bool,
    pub reset_hints: Vec<String>,
    pub credit_balance_exhausted: bool,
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

    // A clean turn's prose cannot be used as limit evidence. Keep the
    // provider's own error prefixes pinned apart from the configurable
    // rule (backlog dc14d9a8).
    fn own_error_message<'a>(&self, line: &'a str) -> Option<&'a str> {
        CLI_ERROR_PREFIXES
            .iter()
            .chain(self.own_errors)
            .find_map(|prefix| line.strip_prefix(*prefix))
    }

    /// Whether a turn's output says its account is at a limit, and the
    /// reset clauses it printed: from the CLI's own error lines, else,
    /// when the turn failed, from its last [`TAIL_LINES`] lines. One
    /// reader for the factory loop (`boss rule classify-seat-limit`) and
    /// the pool launcher ([`crate::build_pool_launcher`], item 79a3f319).
    pub fn evidence(
        &self,
        output: impl BufRead,
        failed: bool,
    ) -> std::io::Result<(bool, Vec<String>)> {
        let evidence = self.evidence_with_credit_balance(output, failed)?;
        Ok((evidence.limit, evidence.reset_hints))
    }

    /// Read the provider limit and the separate failed-turn credit diagnostic.
    /// The latter is evidence for billing consumers, never a reset prediction.
    pub fn evidence_with_credit_balance(
        &self,
        output: impl BufRead,
        failed: bool,
    ) -> std::io::Result<SeatLimitEvidence> {
        let mut errors = false;
        let mut error_hints = Vec::new();
        let mut tail = VecDeque::with_capacity(TAIL_LINES);
        let mut hints_overflow = false;
        let mut credit_error = false;
        for line in output.split(b'\n') {
            let line = line?;
            let line = String::from_utf8_lossy(&line);
            let own_message = self.own_error_message(&line);
            let own = own_message.is_some();
            if !own && !failed {
                continue;
            }
            // Claude printed a standalone diagnosis on December 18 and
            // added a funding hint on December 24 (acbbf67f).
            let credit_exhausted = failed && self.is_claude && {
                let message = own_message.unwrap_or(&line);
                let diagnosis = message
                    .split_once(" · Add funds: ")
                    .filter(|(_, hint)| !hint.trim().is_empty())
                    .map_or(message, |(diagnosis, _)| diagnosis);
                matches!(
                    diagnosis.trim_end_matches(['.', '\r']),
                    "Credit balance is too low" | "Credit balance too low"
                )
            };
            let matched = self.is_limit(&line);
            let hint = (matched && line.len() <= MAX_RESET_LINE)
                .then(|| self.reset_hint(&line))
                .flatten()
                .filter(|hint| !hint.contains('\0'))
                .map(str::to_owned);
            if own && matched {
                errors = true;
                if let Some(hint) = &hint
                    && !error_hints.contains(hint)
                {
                    if error_hints.len() == TAIL_LINES {
                        hints_overflow = true;
                    } else {
                        error_hints.push(hint.clone());
                    }
                }
            }
            credit_error |= own && credit_exhausted;
            if failed {
                if tail.len() == TAIL_LINES {
                    tail.pop_front();
                }
                tail.push_back((matched, hint, credit_exhausted));
            }
        }
        let credit_balance_exhausted = credit_error || tail.iter().any(|(_, _, credit)| *credit);
        let (limit, reset_hints) = if errors {
            if hints_overflow {
                error_hints.clear();
            }
            (true, error_hints)
        } else {
            (
                tail.iter().any(|(matched, _, _)| *matched),
                tail.into_iter().filter_map(|(_, hint, _)| hint).collect(),
            )
        };
        Ok(SeatLimitEvidence {
            limit,
            reset_hints,
            credit_balance_exhausted,
        })
    }
}

/// The prefixes that begin a provider CLI's OWN error line, which a clean
/// turn's work never starts with: codex prints `ERROR: ` or `Error: `.
/// Only such a line is limit evidence on a turn that exited 0, so these
/// stay fixed apart from the configurable rule below. The factory loop
/// spells the same prefixes as `err_re` for when the reader gives no
/// decision; boss-testing's the_factory_loop_reads_limits_with_the_compiled_words
/// holds the two equal (backlog dc14d9a8; CLAUDE.md §9a).
pub const CLI_ERROR_PREFIXES: &[&str] = &["ERROR: ", "Error: "];

/// What Claude Code -p adds to [`CLI_ERROR_PREFIXES`]: `API Error: ` for a
/// refused model call and, measured on 2.1.326, the bare `No conversation
/// found with session ID:` and `Not logged in` lines.
pub const CLAUDE_CLI_ERROR_PREFIXES: &[&str] =
    &["API Error: ", "No conversation found", "Not logged in"];

/// The versioned fallback is pinned to the authored baseline in reader
/// tests, and to the factory loop's own copies of these words (`limit_re`
/// and `reported_limit_reset`) by boss-testing's
/// the_factory_loop_reads_limits_with_the_compiled_words (backlog dc14d9a8).
pub fn compiled_seat_limit_wordings() -> OperatingRule {
    const LIMIT_PATTERN: &str = r"rate[ _-]?limit|usage[ _-]?limit|capacity[ _-]?(limit|unavailable)|at capacity|model capacity|overloaded|too many requests|quota exceeded|currently experiencing high load|\b(weekly|daily|session)[ _-]limit\b|\bhit your ([[:alpha:]]+[[:blank:]]+){0,4}limit\b";
    // Capture the whole clause to keep each prefix tied to its own format.
    // v2 adds the dated clause, "resets Dec 7, 6am (UTC)", which Claude's
    // CLI printed from 2026-12-04 and v1 captured nothing from, so the loop
    // recorded no reset (backlog 2d79f0f3, review 869da83a B1). The loop's
    // shell, not this pattern, judges whether the date is real.
    const RESET_PATTERN: &str = r"(?P<reset>(?:try again at|resets at)[[:blank:]]+[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z|resets[[:blank:]]+[0-9]{1,2}(?::[0-9]{2})?[ap]m[[:blank:]]+\(UTC\)[[:blank:]]*$|resets[[:blank:]]+[a-z]{3,9}\.?[[:blank:]]+[0-9]{1,2},?[[:blank:]]+[0-9]{1,2}(?::[0-9]{2})?[ap]m[[:blank:]]+\(UTC\)[[:blank:]]*$)(?:[[:blank:].]|$)";

    OperatingRule {
        name: SEAT_LIMIT_WORDINGS.name.into(),
        version: 2,
        reader: SEAT_LIMIT_WORDINGS.reader.into(),
        kind: SEAT_LIMIT_WORDINGS.kind.into(),
        owner_station: SEAT_LIMIT_WORDINGS.owner_station.into(),
        why: "Preserve the provider limit wording and UTC reset clauses recognized by the factory loop. v2 captures the dated clause Claude's CLI printed from 2026-12-04, resets Dec 7, 6am (UTC), which v1 handed the loop as no reset (backlog 2d79f0f3).".into(),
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
                            "message": "You've hit your weekly limit · resets Dec 7, 6am (UTC)",
                            "expected": "resets Dec 7, 6am (UTC)"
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

fn parse_authored<'de>(row: impl serde::Deserializer<'de>) -> Result<AuthoredRule, String> {
    serde_path_to_error::deserialize(row).map_err(|error| error.to_string())
}

pub(crate) fn validate(row: Value) -> Result<(), String> {
    let row = parse_authored(row)?;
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
    let row = parse_authored(row).map_err(WriteError::Invalid)?;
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
    let value: AuthoredSeatLimitWordings =
        serde_path_to_error::deserialize(value).map_err(|error| {
            if error.path().iter().len() == 0 {
                format!("value: {}", error.inner())
            } else {
                format!("value.{}: {}", error.path(), error.inner())
            }
        })?;
    Ok(SeatLimitWordings {
        codex: validate_provider("codex", &value.codex, &[])?,
        claude: validate_provider("claude", &value.claude, CLAUDE_CLI_ERROR_PREFIXES)?,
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
    own_errors: &'static [&'static str],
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
    for example in ORDINARY_FAILURE_EXAMPLES {
        if pattern.is_match(example) {
            return Err(format!(
                "{provider}.limit_pattern matches ordinary failure example {example:?}"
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
        own_errors,
        is_claude: provider == "claude",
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
    fn authored_rule_shape_errors_name_the_field_path() {
        let draft = serde_json::to_value(compiled_seat_limit_wordings()).unwrap();

        let mut malformed = draft.clone();
        malformed["version"] = json!("v2");
        for error in [
            validate(malformed.clone()).unwrap_err(),
            validate_baseline(&malformed).unwrap_err().to_string(),
        ] {
            assert!(error.starts_with("version: "), "{error}");
        }

        let mut malformed = draft.clone();
        malformed["value"]["claude"]["reset"]["examples"][0]["expected"] = json!(false);
        let error = validate(malformed).unwrap_err();
        assert!(
            error.starts_with("value.claude.reset.examples[0].expected: "),
            "{error}"
        );

        for provider in ["codex", "claude"] {
            let mut malformed = draft.clone();
            malformed["value"][provider]
                .as_object_mut()
                .unwrap()
                .remove("limit_examples");
            let error = validate(malformed).unwrap_err();
            assert_eq!(
                error,
                format!("value.{provider}: missing field `limit_examples`")
            );
        }
    }

    #[test]
    fn authored_limit_patterns_reject_ordinary_provider_failures() {
        let draft = serde_json::to_value(compiled_seat_limit_wordings()).unwrap();
        for provider in ["codex", "claude"] {
            let mut broad = draft.clone();
            broad["value"][provider]["limit_pattern"] = json!(".");
            let problem = format!("{provider}.limit_pattern matches ordinary failure");

            for error in [
                validate(broad.clone()).unwrap_err(),
                validate_baseline(&broad).unwrap_err().to_string(),
            ] {
                assert!(error.starts_with(&problem), "{error}");
            }
        }
    }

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
        assert_eq!(default.version, 2);
    }

    #[test]
    fn claude_credit_exhaustion_recognizes_the_add_funds_diagnostic() {
        let default = compiled_seat_limit_wordings();
        let rule =
            resolve_seat_limit_wordings(Err(RuntimeRuleReadError::Unavailable), None, &default)
                .unwrap();
        let diagnostic = "Credit balance is too low · Add funds: https://example.invalid/billing";

        for output in [
            diagnostic.to_owned(),
            format!("API Error: {diagnostic}\n{}", "line\n".repeat(TAIL_LINES)),
        ] {
            let evidence = rule
                .value
                .claude
                .evidence_with_credit_balance(output.as_bytes(), true)
                .unwrap();
            assert!(evidence.credit_balance_exhausted, "{output}");
            assert!(!evidence.limit);
            assert!(evidence.reset_hints.is_empty());
        }

        for (provider, output, failed) in [
            (&rule.value.claude, diagnostic, false),
            (&rule.value.codex, diagnostic, true),
            (
                &rule.value.claude,
                "I saw Credit balance is too low · Add funds: https://example.invalid/billing",
                true,
            ),
            (
                &rule.value.claude,
                "Credit balance is too low · Add funds: ",
                true,
            ),
            (
                &rule.value.claude,
                "Credit balance is too low · see the instructions",
                true,
            ),
        ] {
            let evidence = provider
                .evidence_with_credit_balance(output.as_bytes(), failed)
                .unwrap();
            assert!(!evidence.credit_balance_exhausted, "{output}");
        }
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

    /// Backlog 2d79f0f3, review 869da83a B1 (2026-12-04): Claude B's CLI
    /// printed "You've hit your weekly limit · resets Dec 7, 6am (UTC)" on
    /// every turn from 08:35Z, and v1's reset pattern captured nothing from
    /// it. The loop reads a reset only out of the hints this pattern hands
    /// it, so no note, beat or alarm carried one. v2 captures the dated
    /// clause whole; the loop's shell judges the date itself.
    #[test]
    fn seat_limit_v2_captures_the_dated_reset_clause() {
        let default = compiled_seat_limit_wordings();
        assert_eq!(default.version, 2);
        let rule =
            resolve_seat_limit_wordings(Err(RuntimeRuleReadError::Unavailable), None, &default)
                .unwrap();
        for provider in [&rule.value.codex, &rule.value.claude] {
            assert_eq!(
                provider.reset_hint("You've hit your weekly limit · resets Dec 7, 6am (UTC)"),
                Some("resets Dec 7, 6am (UTC)")
            );
            assert_eq!(
                provider.reset_hint("Weekly limit reached · resets September 30, 11:45pm (UTC)"),
                Some("resets September 30, 11:45pm (UTC)")
            );
            for wording in [
                "Weekly limit reached · resets Dec 7, 6am (PST)",
                "Weekly limit reached · resets Dec 7 (UTC)",
                "Weekly limit reached · resets at Dec 7, 6am (UTC)",
                "Weekly limit reached · resets Dec 7, 6am (UTC) for now",
            ] {
                assert_eq!(provider.reset_hint(wording), None, "{wording}");
            }
        }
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
