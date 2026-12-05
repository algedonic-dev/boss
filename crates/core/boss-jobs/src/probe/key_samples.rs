//! Literal filter-key diagnostics for the audited job-list readers (04cc6bab D1–D6).
//! The probe is inspected as text. Only the caller reads records.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Lexed, lexed_bytes, shell_words};

pub const KEY_SAMPLE_ROWS: usize = 40;
const MAX_KINDS: usize = 4;
const MAX_KEYS: usize = 24;
const MAX_NAME_BYTES: usize = 64;
const MAX_PROBE_BYTES: usize = 32 * 1024;

static COMMAND: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r#"(?m)(?:^|[|;&(])[ \t]*(?:[a-zA-Z0-9_./-]+/)?(boss-sor-read|boss-api|jq)[ \t]+"#)
        .ok()
});
static FILTER_KEY: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r#"(?:\bhas\s*\(\s*"([a-zA-Z_][a-zA-Z0-9_-]*)"\s*\))|(?:\."([a-zA-Z_][a-zA-Z0-9_-]*)")|(?:\.([a-zA-Z_][a-zA-Z0-9_]*))|(?:"(?:[^"\\]|\\.)*")"#,
    )
    .ok()
});

/// A named filter key absent from the sample, or an unread sample
/// (no key and zero rows). Record field values never leave the reader.
#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct KeySampleFinding {
    pub kind: String,
    pub key: Option<String>,
    pub sampled: usize,
}

fn is_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_BYTES
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn literal_commands(probe: &str) -> Vec<(&str, Vec<String>)> {
    let Some(pattern) = COMMAND.as_ref().filter(|_| probe.len() <= MAX_PROBE_BYTES) else {
        return Vec::new();
    };
    let lexed = lexed_bytes(probe);
    pattern
        .captures_iter(probe)
        .filter_map(|matched| {
            let command = matched.get(1)?;
            if lexed.get(command.start()) != Some(&Lexed::Bare) {
                return None;
            }
            let start = matched.get(0)?.end();
            let end = probe[start..]
                .bytes()
                .enumerate()
                .find(|(i, b)| match lexed[start + i] {
                    Lexed::Quoted => false,
                    Lexed::Comment => true,
                    Lexed::Bare => matches!(b, b'|' | b'&' | b';' | b'(' | b')' | b'\n'),
                })
                .map_or(probe.len(), |(i, _)| start + i);
            Some((command.as_str(), shell_words(&probe[start..end])))
        })
        .collect()
}

/// Identify the literal job-list kinds to sample, independently of
/// shell variables or the query's filters. Only read the two published
/// record doors, with a fixed cap on distinct kinds per probe.
pub fn record_kinds_read(probe: &str) -> Vec<String> {
    let mut kinds = BTreeSet::new();
    for (command, args) in literal_commands(probe) {
        let path = match (command, args.as_slice()) {
            ("boss-sor-read", [path, ..]) => path,
            ("boss-api", [method, path, ..]) if method == "GET" => path,
            _ => continue,
        };
        if let Some(query) = path.strip_prefix("/api/jobs?")
            && let Some(kind) = query
                .split('&')
                .find_map(|param| param.strip_prefix("kind="))
                .filter(|kind| is_name(kind))
        {
            kinds.insert(kind.to_string());
            if kinds.len() == MAX_KINDS {
                break;
            }
        }
    }
    kinds.into_iter().collect()
}

fn jq_program(args: &[String]) -> Option<&str> {
    let mut words = args.iter().map(String::as_str);
    while let Some(arg) = words.next() {
        match arg {
            "-f" | "--from-file" | "--args" | "--jsonargs" => return None,
            "--arg" | "--argjson" | "--slurpfile" | "--rawfile" => {
                words.next()?;
                words.next()?;
            }
            "--indent" | "-L" => {
                words.next()?;
            }
            flag if flag.starts_with('-') => {}
            program => return Some(program),
        }
    }
    None
}

/// Report what a bounded sample says about the literal keys in a probe.
/// This only checks key presence anywhere in well-formed rows, including
/// null values. It cannot establish a path or guarantee future shape.
pub fn unproduced_keys(probe: &str, samples: &[(&str, &Value)]) -> Vec<KeySampleFinding> {
    let Some(pattern) = FILTER_KEY.as_ref() else {
        return Vec::new();
    };
    let kinds = record_kinds_read(probe);
    let keys: BTreeSet<_> = literal_commands(probe)
        .into_iter()
        .filter(|(command, _)| *command == "jq")
        .filter_map(|(_, args)| jq_program(&args).map(str::to_owned))
        .flat_map(|program| {
            pattern
                .captures_iter(&program)
                .filter_map(|m| (1..=3).find_map(|i| m.get(i)))
                .map(|key| key.as_str().to_string())
                .filter(|key| is_name(key))
                .collect::<Vec<_>>()
        })
        .collect();
    let keys: Vec<_> = keys.into_iter().take(MAX_KEYS).collect();
    let mut findings = Vec::new();
    for kind in kinds {
        let envelope = samples
            .iter()
            .find(|(name, _)| *name == kind)
            .and_then(|(_, value)| value.as_object());
        let rows = envelope
            .and_then(|value| value.get("data")?.as_array())
            .filter(|rows| {
                !rows.is_empty() && rows.iter().take(KEY_SAMPLE_ROWS).all(Value::is_object)
            });
        let Some(rows) = rows else {
            findings.push(KeySampleFinding {
                kind,
                key: None,
                sampled: 0,
            });
            continue;
        };
        let sampled = rows.len().min(KEY_SAMPLE_ROWS);
        let mut absent: BTreeSet<_> = keys
            .iter()
            .filter(|key| !envelope.is_some_and(|object| object.contains_key(key.as_str())))
            .collect();
        let mut pending: Vec<_> = rows.iter().take(sampled).collect();
        while let Some(value) = pending.pop() {
            match value {
                Value::Object(map) => {
                    absent.retain(|key| !map.contains_key(key.as_str()));
                    pending.extend(map.values());
                }
                Value::Array(items) => pending.extend(items),
                _ => {}
            }
            if absent.is_empty() {
                break;
            }
        }
        findings.extend(absent.into_iter().map(|key| KeySampleFinding {
            kind: kind.clone(),
            key: Some(key.clone()),
            sampled,
        }));
    }
    findings
}

/// Validate the bounded diagnostic stamped on the gate before copying
/// it to a car. An explicit empty array clears an earlier warning.
pub fn key_sample_stamp(value: &Value) -> Option<Value> {
    let rows = value.as_array()?;
    if rows.len() > MAX_KINDS * MAX_KEYS {
        return None;
    }
    if rows.is_empty() {
        return Some(Value::Null);
    }
    let findings: Vec<KeySampleFinding> = serde_json::from_value(value.clone()).ok()?;
    findings
        .iter()
        .all(|row| {
            is_name(&row.kind)
                && match &row.key {
                    Some(key) => is_name(key) && (1..=KEY_SAMPLE_ROWS).contains(&row.sampled),
                    None => row.sampled == 0,
                }
        })
        .then(|| value.clone())
}
