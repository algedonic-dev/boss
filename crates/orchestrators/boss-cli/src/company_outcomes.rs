use serde::Deserialize;

const REGISTRY: &str = include_str!("../data/company-outcomes.toml");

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
}

pub(crate) fn section() -> Vec<String> {
    let mut registry: Registry = match toml::from_str(REGISTRY) {
        Ok(registry) => registry,
        Err(error) => return vec![format!("  COMPANY OUTCOMES — unread: {error}")],
    };
    registry.outcome.sort_by_key(|row| row.rank);
    let mut lines = vec!["  COMPANY OUTCOMES".to_string()];
    lines.extend(registry.outcome.into_iter().map(|row| {
        format!(
            "    {}. {} [{}] ({})",
            row.rank,
            row.title,
            row.slug,
            row.owners.join(", ")
        )
    }));
    lines
}
