use serde::Deserialize;
use std::num::NonZeroU16;

const REGISTRY: &str = include_str!("../data/company-outcomes.toml");
const NO_PROTOCOL_EVIDENCE: &str = "      Qualifying protocol mapping unavailable";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    outcome: Vec<Outcome>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Outcome {
    slug: String,
    title: String,
    rank: u32,
    owners: Vec<String>,
    protocol_evidence: Option<ProtocolEvidence>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProtocolEvidence {
    #[serde(deserialize_with = "deserialize_protocol_kinds")]
    protocols: Vec<String>,
    observation_days: NonZeroU16,
}

fn deserialize_protocol_kinds<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<String>, D::Error> {
    let kinds = Vec::<String>::deserialize(deserializer)?;
    if kinds.is_empty() {
        return Err(serde::de::Error::custom(
            "must list at least one protocol kind",
        ));
    }
    if kinds.iter().any(|kind| kind.trim().is_empty()) {
        return Err(serde::de::Error::custom(
            "must not contain a blank protocol kind",
        ));
    }
    Ok(kinds)
}

pub(crate) fn validate_slug(slug: &str) -> anyhow::Result<()> {
    if slug == boss_jobs::COMPANY_OUTCOME_UPKEEP {
        return Ok(());
    }
    let registry: Registry = toml::from_str(REGISTRY)
        .map_err(|error| anyhow::anyhow!("cannot read the company outcomes registry: {error}"))?;
    if registry.outcome.iter().any(|row| row.slug == slug) {
        return Ok(());
    }
    let known = registry
        .outcome
        .iter()
        .map(|row| row.slug.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    anyhow::bail!(
        "unknown company outcome `{slug}`; choose {known} or {}",
        boss_jobs::COMPANY_OUTCOME_UPKEEP
    )
}

pub(crate) fn section() -> Vec<String> {
    let registry = match toml::from_str(REGISTRY) {
        Ok(registry) => registry,
        Err(error) => return vec![format!("  COMPANY OUTCOMES — unread: {error}")],
    };
    render_section(registry)
}

fn render_section(mut registry: Registry) -> Vec<String> {
    registry.outcome.sort_by_key(|row| row.rank);
    let mut lines = vec!["  COMPANY OUTCOMES".to_string()];
    for row in registry.outcome {
        lines.push(format!(
            "    {}. {} [{}] ({})",
            row.rank,
            row.title,
            row.slug,
            row.owners.join(", ")
        ));
        // This is the declared criterion (ca40acd4 D1), before any run evidence is read.
        lines.push(match row.protocol_evidence {
            Some(evidence) => format!(
                "      Count runs closed with no step completed by a person in a {}-day window for {}",
                evidence.observation_days,
                evidence
                    .protocols
                    .iter()
                    .map(|kind| kind.escape_debug().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            None => NO_PROTOCOL_EVIDENCE.to_string(),
        });
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    const WITH_PROTOCOL_EVIDENCE: &str = r#"
[[outcome]]
slug = "sample-outcome"
title = "Sample outcome"
rank = 1
owners = ["engineering"]

[outcome.protocol_evidence]
protocols = ["sample-first", "sample-second"]
observation_days = 7
"#;

    #[test]
    fn mapped_outcome_shows_the_protocols_window_and_declared_criterion() {
        let registry = toml::from_str(WITH_PROTOCOL_EVIDENCE).unwrap();
        assert_eq!(
            render_section(registry)[2],
            "      Count runs closed with no step completed by a person in a 7-day window for sample-first, sample-second"
        );
    }

    #[test]
    fn empty_mapping_is_rejected() {
        let empty = WITH_PROTOCOL_EVIDENCE.replace("[\"sample-first\", \"sample-second\"]", "[]");
        let error = toml::from_str::<Registry>(&empty)
            .err()
            .expect("an empty protocol list must fail to parse");
        assert!(
            error
                .message()
                .contains("must list at least one protocol kind")
        );
    }

    #[test]
    fn partly_blank_mapping_is_rejected() {
        let partly_blank = WITH_PROTOCOL_EVIDENCE.replace("\"sample-second\"", "\" \"");
        let error = toml::from_str::<Registry>(&partly_blank)
            .err()
            .expect("a blank protocol kind must fail to parse");
        assert!(
            error
                .message()
                .contains("must not contain a blank protocol kind")
        );
    }

    #[test]
    fn zero_observation_window_is_rejected() {
        let zero_window =
            WITH_PROTOCOL_EVIDENCE.replace("observation_days = 7", "observation_days = 0");
        assert!(toml::from_str::<Registry>(&zero_window).is_err());
    }

    #[test]
    fn unmapped_outcome_shows_an_unavailable_mapping() {
        let (without_mapping, _) = WITH_PROTOCOL_EVIDENCE
            .split_once("[outcome.protocol_evidence]")
            .unwrap();
        let registry = toml::from_str(without_mapping).unwrap();
        assert_eq!(
            render_section(registry).as_slice(),
            [
                "  COMPANY OUTCOMES",
                "    1. Sample outcome [sample-outcome] (engineering)",
                "      Qualifying protocol mapping unavailable",
            ],
        );
    }

    #[test]
    fn embedded_registry_is_readable() {
        assert_eq!(
            section().first().map(String::as_str),
            Some("  COMPANY OUTCOMES"),
        );
    }
}
