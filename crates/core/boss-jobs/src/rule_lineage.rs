//! Published rule lineage and runtime fallback selection (design e41d96c6 D3–D4).

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Deserialize, PartialEq, Serialize)]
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

/// Identity declared by the component that interprets the rule's value.
pub struct RuntimeRuleIdentity {
    pub name: &'static str,
    pub reader: &'static str,
    pub kind: &'static str,
    pub owner_station: &'static str,
}

/// The caller distinguishes a refused read from a registry outage.
pub enum RuntimeRuleReadError {
    Unavailable,
    Refused,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum RuntimeRuleError {
    #[error("operating-rule registry read was refused")]
    ReadRefused,
    #[error("the compiled default failed operating-rule validation")]
    InvalidCompiledDefault,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeRuleFallback {
    Unavailable,
    NoActiveVersion,
    InvalidActiveVersion,
    RegressedActiveVersion,
    ChangedActiveVersion,
}

impl fmt::Display for RuntimeRuleFallback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unavailable => "registry unavailable",
            Self::NoActiveVersion => "registry returned no active version",
            Self::InvalidActiveVersion => "registry returned an invalid active row",
            Self::RegressedActiveVersion => "registry returned an older active version",
            Self::ChangedActiveVersion => "registry returned a changed row at the cached version",
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum RuntimeRuleSource {
    Live,
    Cached(RuntimeRuleFallback),
    CompiledDefault(RuntimeRuleFallback),
}

#[derive(Debug)]
pub struct RuntimeRule<'a, T> {
    /// Cache only an authorized row selected as `Live`.
    pub row: &'a OperatingRule,
    pub value: T,
    pub source: RuntimeRuleSource,
}

impl<T> fmt::Display for RuntimeRule<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} v{}", self.row.name, self.row.version)?;
        match self.source {
            RuntimeRuleSource::Live => f.write_str(" (live)"),
            RuntimeRuleSource::Cached(reason) => write!(f, " (cached, {reason})"),
            RuntimeRuleSource::CompiledDefault(reason) => {
                write!(f, " (compiled default, {reason})")
            }
        }
    }
}

impl RuntimeRuleIdentity {
    /// Apply one authorized lineage read. The caller owns the cadence, the cache of
    /// previously selected live rows and the versioned default compiled into its reader.
    /// The same typed validator runs on a value from any of those sources.
    pub fn resolve<'a, T>(
        &self,
        lineage: Result<&'a OperatingRuleLineage, RuntimeRuleReadError>,
        cached: Option<&'a OperatingRule>,
        compiled_default: &'a OperatingRule,
        validate: impl Fn(&Value) -> Option<T>,
    ) -> Result<RuntimeRule<'a, T>, RuntimeRuleError> {
        let active = match lineage {
            Ok(lineage) => lineage
                .active
                .as_ref()
                .ok_or(RuntimeRuleFallback::NoActiveVersion),
            Err(RuntimeRuleReadError::Unavailable) => Err(RuntimeRuleFallback::Unavailable),
            Err(RuntimeRuleReadError::Refused) => return Err(RuntimeRuleError::ReadRefused),
        };
        let cached = cached.and_then(|row| self.validated_value(row, &validate));
        let active = active.and_then(|row| {
            let validated = self
                .validated_value(row, &validate)
                .ok_or(RuntimeRuleFallback::InvalidActiveVersion)?;
            match cached.as_ref() {
                Some((known, _)) if row.version < known.version => {
                    Err(RuntimeRuleFallback::RegressedActiveVersion)
                }
                Some((known, _)) if row.version == known.version && row != *known => {
                    Err(RuntimeRuleFallback::ChangedActiveVersion)
                }
                _ => Ok(validated),
            }
        });
        match active {
            Ok((row, value)) => Ok(RuntimeRule {
                row,
                value,
                source: RuntimeRuleSource::Live,
            }),
            Err(reason) => match cached {
                Some((row, value)) => Ok(RuntimeRule {
                    row,
                    value,
                    source: RuntimeRuleSource::Cached(reason),
                }),
                None => {
                    let (row, value) = self
                        .validated_value(compiled_default, &validate)
                        .ok_or(RuntimeRuleError::InvalidCompiledDefault)?;
                    Ok(RuntimeRule {
                        row,
                        value,
                        source: RuntimeRuleSource::CompiledDefault(reason),
                    })
                }
            },
        }
    }

    fn validated_value<'a, T>(
        &self,
        row: &'a OperatingRule,
        validate: &impl Fn(&Value) -> Option<T>,
    ) -> Option<(&'a OperatingRule, T)> {
        if row.name != self.name
            || row.reader != self.reader
            || row.kind != self.kind
            || row.owner_station != self.owner_station
            || row.version < 1
        {
            return None;
        }
        validate(&row.value).map(|value| (row, value))
    }
}

#[cfg(test)]
mod runtime_tests {
    use serde_json::{Value, json};

    use super::*;

    const KEY: RuntimeRuleIdentity = RuntimeRuleIdentity {
        name: "runtime-test",
        reader: "runtime-test-reader",
        kind: "test-threshold",
        owner_station: "operations",
    };

    fn row(version: i32, threshold: u64) -> OperatingRule {
        OperatingRule {
            name: KEY.name.into(),
            version,
            reader: KEY.reader.into(),
            kind: KEY.kind.into(),
            owner_station: KEY.owner_station.into(),
            value: json!({"threshold": threshold}),
            why: "test threshold".into(),
        }
    }

    fn lineage(active: Option<OperatingRule>) -> OperatingRuleLineage {
        OperatingRuleLineage {
            active,
            versions: Vec::new(),
            next_before: None,
        }
    }

    fn threshold(value: &Value) -> Option<u64> {
        value["threshold"].as_u64().filter(|number| *number <= 4)
    }

    #[test]
    fn runtime_uses_validated_live_rule_with_its_version() {
        let live = lineage(Some(row(3, 4)));
        let cached = row(2, 2);
        let default = row(1, 1);
        let decision = KEY
            .resolve(Ok(&live), Some(&cached), &default, threshold)
            .unwrap();
        assert_eq!(decision.source, RuntimeRuleSource::Live);
        assert_eq!(decision.value, 4);
        assert!(std::ptr::eq(decision.row, live.active.as_ref().unwrap()));
        assert_eq!(decision.to_string(), "runtime-test v3 (live)");
    }

    #[test]
    fn runtime_uses_cache_during_outage_with_reason_and_version() {
        let cached = row(3, 2);
        let default = row(1, 1);
        let decision = KEY
            .resolve(
                Err(RuntimeRuleReadError::Unavailable),
                Some(&cached),
                &default,
                threshold,
            )
            .unwrap();
        assert_eq!(
            decision.source,
            RuntimeRuleSource::Cached(RuntimeRuleFallback::Unavailable)
        );
        assert_eq!(decision.value, 2);
        assert_eq!(
            decision.to_string(),
            "runtime-test v3 (cached, registry unavailable)"
        );
    }

    #[test]
    fn runtime_loudly_uses_default_when_no_active_or_usable_cache_exists() {
        let vacant = lineage(None);
        let wrong_reader = OperatingRule {
            reader: "foreign-reader".into(),
            ..row(3, 3)
        };
        let wrong_owner = OperatingRule {
            owner_station: "foreign-owner".into(),
            ..row(3, 3)
        };
        let default = row(1, 1);
        for cached in [row(0, 3), row(3, 5), wrong_reader, wrong_owner] {
            let decision = KEY
                .resolve(Ok(&vacant), Some(&cached), &default, threshold)
                .unwrap();
            assert_eq!(
                decision.source,
                RuntimeRuleSource::CompiledDefault(RuntimeRuleFallback::NoActiveVersion)
            );
            assert_eq!(decision.value, 1);
            assert_eq!(
                decision.to_string(),
                "runtime-test v1 (compiled default, registry returned no active version)"
            );
        }
    }

    #[test]
    fn runtime_refuses_unknown_identity_bad_value_and_stale_lineage() {
        use RuntimeRuleFallback::*;
        let cached = row(3, 3);
        let default = row(1, 1);
        let wrong_name = OperatingRule {
            name: "foreign-name".into(),
            ..row(4, 4)
        };
        let wrong_kind = OperatingRule {
            kind: "foreign-kind".into(),
            ..row(4, 4)
        };
        for (active, expected) in [
            (wrong_name, InvalidActiveVersion),
            (wrong_kind, InvalidActiveVersion),
            (row(0, 4), InvalidActiveVersion),
            (row(4, 5), InvalidActiveVersion),
            (row(2, 4), RegressedActiveVersion),
            (row(3, 4), ChangedActiveVersion),
        ] {
            let live = lineage(Some(active));
            let decision = KEY
                .resolve(Ok(&live), Some(&cached), &default, threshold)
                .unwrap();
            assert_eq!(decision.source, RuntimeRuleSource::Cached(expected));
            assert_eq!(decision.value, 3);
        }
    }

    #[test]
    fn runtime_returns_refusal_without_using_cache_or_default() {
        let cached = row(3, 2);
        let default = row(1, 1);
        assert_eq!(
            KEY.resolve(
                Err(RuntimeRuleReadError::Refused),
                Some(&cached),
                &default,
                threshold
            )
            .unwrap_err(),
            RuntimeRuleError::ReadRefused
        );
    }

    #[test]
    fn runtime_reports_an_unusable_compiled_default() {
        let bad_default = row(1, 8);
        assert_eq!(
            KEY.resolve(
                Err(RuntimeRuleReadError::Unavailable),
                None,
                &bad_default,
                threshold
            )
            .unwrap_err(),
            RuntimeRuleError::InvalidCompiledDefault
        );
    }
}
