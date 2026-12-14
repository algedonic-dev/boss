use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use boss_jobs::operating_rules::{
    CLAUDE_CLI_ERROR_PREFIXES, CLI_ERROR_PREFIXES, SeatLimitWordings, compiled_seat_limit_wordings,
    resolve_seat_limit_wordings,
};
use boss_jobs::rule_lineage::{
    OperatingRule, OperatingRuleLineage, RuntimeRuleError, RuntimeRuleReadError, RuntimeRuleSource,
};
use clap::ValueEnum;
use reqwest::{Method, StatusCode};
use serde::Serialize;

use crate::steps::Wire;

const TAIL_LINES: usize = 20;
const MAX_TURN_BYTES: u64 = 64 * 1024 * 1024;
const MAX_CACHE_BYTES: u64 = 32 * 1024;
const MAX_LINEAGE_BYTES: usize = 64 * 1024;
const MAX_RESET_LINE: usize = 4096;

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum Provider {
    Codex,
    Claude,
}

impl Provider {
    // A clean turn's prose cannot be used as limit evidence. Keep the
    // provider's own error prefixes pinned apart from the configurable rule;
    // they are defined once in boss-jobs, where the factory loop's `err_re`
    // is held to them (backlog dc14d9a8).
    fn owns_error(self, line: &str) -> bool {
        let added: &[&str] = match self {
            Self::Codex => &[],
            Self::Claude => CLAUDE_CLI_ERROR_PREFIXES,
        };
        CLI_ERROR_PREFIXES
            .iter()
            .chain(added)
            .any(|prefix| line.starts_with(prefix))
    }
}

#[derive(Serialize)]
struct Decision<'a> {
    rule: String,
    limit: bool,
    reset_hints: Vec<String>,
    // Only a validated, authorized live row establishes the cache. The
    // resolver can return that same row on a later unavailable read.
    cache: Option<&'a OperatingRule>,
}

pub(crate) async fn classify(provider: Provider, exit_code: u8, turn_output: &Path) -> Result<()> {
    let mut raw_cache = Vec::new();
    std::io::stdin()
        .take(MAX_CACHE_BYTES + 1)
        .read_to_end(&mut raw_cache)?;
    let cache = (raw_cache.len() as u64 <= MAX_CACHE_BYTES)
        .then(|| serde_json::from_slice::<OperatingRule>(&raw_cache).ok())
        .flatten();
    let compiled = compiled_seat_limit_wordings();
    let lineage = match Wire::live() {
        Ok(wire) => read_lineage(&wire, &compiled.name).await,
        // An invalid caller or deployment configuration cannot validate the
        // parent process's cache.
        Err(_) => Err(RuntimeRuleReadError::Refused),
    };
    let file = File::open(turn_output).context("reading the current factory turn")?;
    ensure!(
        file.metadata()?.len() <= MAX_TURN_BYTES,
        "factory turn exceeds the limit classifier's input bound"
    );
    let decision = decide(
        lineage.as_ref().map_err(|error| match error {
            RuntimeRuleReadError::Unavailable => RuntimeRuleReadError::Unavailable,
            RuntimeRuleReadError::Refused => RuntimeRuleReadError::Refused,
        }),
        cache.as_ref(),
        &compiled,
        provider,
        exit_code,
        BufReader::new(file),
    )?;
    println!("{}", serde_json::to_string(&decision)?);
    Ok(())
}

fn decide<'a>(
    lineage: std::result::Result<&'a OperatingRuleLineage, RuntimeRuleReadError>,
    cache: Option<&'a OperatingRule>,
    compiled: &'a OperatingRule,
    provider: Provider,
    exit_code: u8,
    turn_output: impl BufRead,
) -> Result<Decision<'a>> {
    let (rule, named) = match resolve_seat_limit_wordings(lineage, cache, compiled) {
        Ok(rule) => {
            let named = rule.to_string();
            (rule, named)
        }
        // A refusal clears the last good row, but the compiled default needs
        // no authorization, so the turn is still read with it and nothing is
        // cached (review 250b8289 B1, 2026-12-02). Emitting no limit here
        // made a limit the turn ended on with exit 0 read as a clean turn.
        Err(RuntimeRuleError::ReadRefused) => (
            resolve_seat_limit_wordings(Err(RuntimeRuleReadError::Unavailable), None, compiled)?,
            format!(
                "{} v{} (compiled default, read refused)",
                compiled.name, compiled.version
            ),
        ),
        // No usable rule at all: fail, and the loop reads the turn with its
        // own compiled words rather than calling it clean.
        Err(error) => return Err(error.into()),
    };
    let (limit, reset_hints) = evidence(turn_output, provider, exit_code != 0, &rule.value)?;
    Ok(Decision {
        rule: named,
        limit,
        reset_hints,
        cache: (!matches!(rule.source, RuntimeRuleSource::CompiledDefault(_))).then_some(rule.row),
    })
}

async fn read_lineage(
    wire: &Wire,
    name: &str,
) -> std::result::Result<OperatingRuleLineage, RuntimeRuleReadError> {
    let path = super::show_path(name, None);
    // The turn's relaunch must keep working through a jobs rollout.
    let response = tokio::time::timeout(
        Duration::from_secs(5),
        wire.call_answering(Method::GET, &path, None),
    )
    .await;
    match response {
        Ok(Ok((status, body))) if status.is_success() && body.len() <= MAX_LINEAGE_BYTES => {
            serde_json::from_slice(&body).map_err(|_| RuntimeRuleReadError::Unavailable)
        }
        Ok(Ok((status, _)))
            if status.is_server_error()
                || status.is_success()
                || status == StatusCode::NOT_FOUND
                || status == StatusCode::TOO_MANY_REQUESTS =>
        {
            Err(RuntimeRuleReadError::Unavailable)
        }
        Err(_) => Err(RuntimeRuleReadError::Unavailable),
        Ok(Err(error)) if error.downcast_ref::<reqwest::Error>().is_some() => {
            Err(RuntimeRuleReadError::Unavailable)
        }
        Ok(_) => Err(RuntimeRuleReadError::Refused),
    }
}

fn evidence(
    output: impl BufRead,
    provider: Provider,
    failed: bool,
    rule: &SeatLimitWordings,
) -> std::io::Result<(bool, Vec<String>)> {
    let pattern = match provider {
        Provider::Codex => &rule.codex,
        Provider::Claude => &rule.claude,
    };
    let mut errors = false;
    let mut error_hints = Vec::new();
    let mut tail = VecDeque::with_capacity(TAIL_LINES);
    let mut hints_overflow = false;
    for line in output.split(b'\n') {
        let line = line?;
        let line = String::from_utf8_lossy(&line);
        let own = provider.owns_error(&line);
        if !own && !failed {
            continue;
        }
        let matched = pattern.is_limit(&line);
        let hint = (matched && line.len() <= MAX_RESET_LINE)
            .then(|| pattern.reset_hint(&line))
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
        if failed {
            if tail.len() == TAIL_LINES {
                tail.pop_front();
            }
            tail.push_back((matched, hint));
        }
    }
    if errors {
        if hints_overflow {
            error_hints.clear();
        }
        return Ok((true, error_hints));
    }
    Ok((
        tail.iter().any(|(matched, _)| *matched),
        tail.into_iter().filter_map(|(_, hint)| hint).collect(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn authorization_refusal_never_uses_a_previously_read_row() {
        let (wire, pending) = super::super::tests::serve([(
            Method::GET,
            "/api/rules/seat%2Dlimit%2Dwordings",
            serde_json::Value::Null,
            StatusCode::FORBIDDEN,
            json!({"error": "explicit policy refusal"}),
        )])
        .await;
        let result = read_lineage(&wire, "seat-limit-wordings").await;
        assert!(matches!(result, Err(RuntimeRuleReadError::Refused)));
        assert!(pending.lock().unwrap().is_empty());
        let mut cached = compiled_seat_limit_wordings();
        cached.version = 2;
        assert!(matches!(
            resolve_seat_limit_wordings(
                Err(RuntimeRuleReadError::Refused),
                Some(&cached),
                &compiled_seat_limit_wordings(),
            ),
            Err(boss_jobs::rule_lineage::RuntimeRuleError::ReadRefused)
        ));
    }

    /// Review 250b8289 B1 (2026-12-02): a refused read cleared limit
    /// recognition entirely, so a limit the turn ended on with exit 0 read
    /// as a clean turn. The compiled default needs no authorization: the
    /// refusal clears the last good row and the turn is still read.
    #[test]
    fn a_refused_read_still_classifies_the_turn_with_the_compiled_default() {
        let compiled = compiled_seat_limit_wordings();
        let mut cached = compiled_seat_limit_wordings();
        cached.version = 2;
        let read = |output: &'static str| {
            decide(
                Err(RuntimeRuleReadError::Refused),
                Some(&cached),
                &compiled,
                Provider::Codex,
                0,
                output.as_bytes(),
            )
            .unwrap()
        };
        let limited = read("ERROR: You've hit your usage limit.\n");
        assert_eq!(
            limited.rule,
            "seat-limit-wordings v2 (compiled default, read refused)"
        );
        assert!(limited.limit);
        assert!(limited.cache.is_none(), "a refusal caches nothing");
        let clean = read("we discussed the rate limit in this turn\n");
        assert!(!clean.limit, "a clean turn's prose is still not evidence");
        assert!(clean.cache.is_none());
    }

    /// Review 869da83a B1 on car 3c1420ad (backlog 2d79f0f3, 2026-12-04):
    /// the loop reads a reset only out of this decision's hints, and v1
    /// answered `"reset_hints":[]` for the line Claude B's CLI printed on
    /// every failed turn from 08:35Z, so nothing on the record carried the
    /// reset. The compiled default is the authored baseline the registry
    /// seeds as the live row, so it answers what the live reader will.
    #[test]
    fn the_dated_weekly_line_hands_the_loop_its_reset_clause() {
        let compiled = compiled_seat_limit_wordings();
        let decision = decide(
            Err(RuntimeRuleReadError::Unavailable),
            None,
            &compiled,
            Provider::Claude,
            1,
            "working\nYou've hit your weekly limit · resets Dec 7, 6am (UTC)\n".as_bytes(),
        )
        .unwrap();
        assert!(decision.limit);
        assert_eq!(decision.reset_hints, ["resets Dec 7, 6am (UTC)"]);
    }

    #[test]
    fn published_pattern_cannot_use_clean_turn_prose_as_error_evidence() {
        let compiled = compiled_seat_limit_wordings();
        let mut active = compiled_seat_limit_wordings();
        active.version = 2;
        active.value["codex"] = json!({
            "limit_pattern": "allocation paused",
            "limit_examples": ["Allocation paused"]
        });
        let lineage = OperatingRuleLineage {
            active: Some(active),
            versions: Vec::new(),
            next_before: None,
        };
        let selected = resolve_seat_limit_wordings(Ok(&lineage), None, &compiled).unwrap();
        assert_eq!(selected.to_string(), "seat-limit-wordings v2 (live)");
        let read = |output: &'static str, failed| {
            evidence(output.as_bytes(), Provider::Codex, failed, &selected.value)
                .unwrap()
                .0
        };
        assert!(read("ERROR: Allocation paused\n", false));
        assert!(!read(
            "we discussed allocation paused in this turn\n",
            false
        ));
        assert!(!read("ERROR: rate limit exceeded\n", true));
    }

    #[test]
    fn provider_errors_win_and_failed_tails_are_bounded() {
        let compiled = compiled_seat_limit_wordings();
        let selected =
            resolve_seat_limit_wordings(Err(RuntimeRuleReadError::Unavailable), None, &compiled)
                .unwrap();
        let read = |output: &str| {
            evidence(output.as_bytes(), Provider::Claude, true, &selected.value).unwrap()
        };
        let mixed = "API Error: Rate limit exceeded · resets 6am (UTC)\n\
                     You've hit your weekly limit · resets 7am (UTC)\n";
        assert_eq!(read(mixed), (true, vec!["resets 6am (UTC)".into()]));
        let prefix = "You've hit your weekly limit · resets 7am (UTC)\n";
        assert_eq!(
            read(&format!("{prefix}{}", "line\n".repeat(19))),
            (true, vec!["resets 7am (UTC)".into()])
        );
        assert_eq!(
            read(&format!("{prefix}{}", "line\n".repeat(20))),
            (false, Vec::new())
        );
    }
}
