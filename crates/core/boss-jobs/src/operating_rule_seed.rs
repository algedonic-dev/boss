//! Platform operating-rule baselines (design e41d96c6 D3).

use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use boss_core::actor::ActorId;
use boss_core::publisher::EventStamp;
use serde_json::Value;

use crate::JobsRepository;
use crate::operating_rules::{MAX_BODY_BYTES, Mutation, validate_baseline};
use crate::rule_lineage::{OperatingRule, OperatingRuleLineage};
use crate::seed_loader::bundle_files;

#[derive(Debug, PartialEq, Eq)]
enum SeedPlan {
    Publish,
    Present,
    Behind(i32),
    Inactive(i32),
}

fn seed_plan(row: &OperatingRule, live: &OperatingRuleLineage) -> Result<SeedPlan> {
    let newest = live.versions.first().map_or(0, |version| version.version);
    if let Some(active) = &live.active {
        if row.version < active.version {
            return Ok(SeedPlan::Behind(active.version));
        }
        if row.version == active.version {
            if row != active {
                bail!(
                    "active v{} differs from its baseline at the same version",
                    row.version
                );
            }
            return Ok(SeedPlan::Present);
        }
        if active.version != newest {
            bail!("newest v{newest} is not active; resolve that lineage before seeding");
        }
        if row.reader != active.reader
            || row.kind != active.kind
            || row.owner_station != active.owner_station
        {
            bail!("the baseline changes the active rule's identity");
        }
    } else if newest != 0 {
        return Ok(SeedPlan::Inactive(newest));
    }
    // A fresh instance has no v1 to follow, so it takes the file's version.
    if newest != 0 && newest.checked_add(1) != Some(row.version) {
        bail!(
            "baseline v{} is not the next version after v{newest}",
            row.version
        );
    }
    Ok(SeedPlan::Publish)
}

/// Resolve the optional baseline beside the workflow bundle. An explicit path
/// still goes through the normal directory loader and must be readable.
pub fn baseline_dir(workflows: &Path, explicit: Option<&Path>) -> Result<Option<PathBuf>> {
    if let Some(path) = explicit {
        return Ok(Some(path.to_owned()));
    }
    if !workflows.is_dir() {
        return Ok(None);
    }
    let path = workflows.with_file_name("rules");
    if path
        .try_exists()
        .with_context(|| format!("reading {}", path.display()))?
    {
        Ok(Some(path))
    } else {
        Ok(None)
    }
}

/// Load flat authored TOML rows through the same typed validator used by the
/// operating-rule write door. Validate the whole bundle before any write.
pub fn load_baselines(dir: &Path) -> Result<Vec<OperatingRule>> {
    bundle_files(dir)?
        .into_iter()
        .map(|path| load_baseline(&path).with_context(|| format!("reading {}", path.display())))
        .collect()
}

/// Read and validate one bounded authored rule file for its declared name.
pub fn load_baseline(path: &Path) -> Result<OperatingRule> {
    let mut text = String::new();
    std::fs::File::open(path)?
        .take(MAX_BODY_BYTES as u64 + 1)
        .read_to_string(&mut text)?;
    parse_baseline(path, &text)
}

/// Validate authored baseline bytes read from a repository snapshot.
pub fn parse_baseline(path: &Path, text: &str) -> Result<OperatingRule> {
    check_baseline_size(text)?;
    let row = serde_json::to_value(toml::from_str::<toml::Table>(text)?)?;
    validate_baseline(&row)?;
    let row: OperatingRule = serde_json::from_value(row)?;
    if path.file_stem().and_then(|name| name.to_str()) != Some(row.name.as_str()) {
        bail!("the file must be named {}.toml", row.name);
    }
    Ok(row)
}

/// Render a validated rule as a proposed baseline without writing it.
pub fn render_baseline(row: &OperatingRule) -> Result<String> {
    validate_baseline(&serde_json::to_value(row)?)?;
    let text = toml::to_string_pretty(row)?;
    check_baseline_size(&text)?;
    Ok(text)
}

fn check_baseline_size(text: &str) -> Result<()> {
    if text.len() > MAX_BODY_BYTES {
        bail!("the rule exceeds the authored row size limit");
    }
    Ok(())
}

/// Apply eligible rows through the audited publisher. The writer rechecks the
/// version under its lineage lock, so a concurrent edit cannot be overwritten.
pub async fn seed_baselines(
    registry: &dyn JobsRepository,
    rows: &[OperatingRule],
    actor: &ActorId,
    dry_run: bool,
) -> Result<()> {
    let mut planned = Vec::with_capacity(rows.len());
    for row in rows {
        let authored = serde_json::to_value(row)?;
        validate_baseline(&authored).with_context(|| format!("validating {}", row.name))?;
        let live = registry
            .operating_rule_lineage(&row.name, None)
            .await
            .with_context(|| format!("reading {} lineage", row.name))?;
        let plan = seed_plan(row, &live).with_context(|| format!("planning {}", row.name))?;
        planned.push((row, authored, plan));
    }

    for (row, authored, plan) in planned {
        let outcome = match plan {
            SeedPlan::Publish if dry_run => "would publish".into(),
            SeedPlan::Publish => {
                publish_baseline(registry, row, authored, actor).await?;
                "published".into()
            }
            SeedPlan::Present => "already active".into(),
            SeedPlan::Behind(live) => {
                format!("behind the live lineage (v{live} active), untouched")
            }
            SeedPlan::Inactive(newest) => {
                format!("no active version (newest v{newest}), untouched")
            }
        };
        println!(
            "platform-operating-rule-seed: {} v{}: {outcome}",
            row.name, row.version
        );
    }
    Ok(())
}

async fn publish_baseline(
    registry: &dyn JobsRepository,
    row: &OperatingRule,
    authored: Value,
    actor: &ActorId,
) -> Result<()> {
    let stamp = EventStamp::new("jobs", actor.clone());
    registry
        .write_operating_rule(&row.name, Mutation::Publish(authored), &stamp)
        .await
        .with_context(|| format!("publishing {} v{}", row.name, row.version))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rule_lineage::OperatingRuleVersion;
    use serde_json::json;

    fn row(version: i32, wording: &str) -> OperatingRule {
        OperatingRule {
            name: "seat-limit-wordings".into(),
            version,
            reader: "factory-loop".into(),
            kind: "seat-limit-wordings".into(),
            owner_station: "operations".into(),
            value: json!({"example": wording}),
            why: "baseline".into(),
        }
    }

    fn lineage(active: Option<OperatingRule>) -> OperatingRuleLineage {
        let versions = active
            .iter()
            .map(|row| OperatingRuleVersion {
                version: row.version,
                status: "active".into(),
            })
            .collect();
        OperatingRuleLineage {
            active,
            versions,
            next_before: None,
        }
    }

    #[test]
    fn baseline_seeding_only_advances_contiguous_versions() {
        let empty = lineage(None);
        assert_eq!(
            seed_plan(&row(1, "rate limit"), &empty).unwrap(),
            SeedPlan::Publish
        );
        assert_eq!(
            seed_plan(&row(2, "rate limit"), &empty).unwrap(),
            SeedPlan::Publish
        );

        let live = lineage(Some(row(2, "live edit")));
        assert_eq!(
            seed_plan(&row(1, "rate limit"), &live).unwrap(),
            SeedPlan::Behind(2)
        );
        assert_eq!(
            seed_plan(&row(2, "live edit"), &live).unwrap(),
            SeedPlan::Present
        );
        assert!(seed_plan(&row(2, "different bytes"), &live).is_err());
        assert_eq!(
            seed_plan(&row(3, "authored update"), &live).unwrap(),
            SeedPlan::Publish
        );
        assert!(seed_plan(&row(4, "skips v3"), &live).is_err());
    }

    /// The files this tree ships, into the store a new instance starts with
    /// (backlog 599745b4), and once more, which changes nothing.
    #[cfg(feature = "postgres")]
    #[tokio::test]
    async fn a_fresh_instance_takes_every_authored_rule_at_its_own_version() {
        let db = boss_testing::TestDb::new().await;
        let registry = crate::PgJobs::new(db.pool.clone());
        let rows = load_baselines(&boss_testing::repo_root().join("infra/platform/rules")).unwrap();
        assert!(!rows.is_empty(), "the tree ships rules");
        let actor = ActorId::automation("platform-seed");
        for _ in 0..2 {
            seed_baselines(&registry, &rows, &actor, false)
                .await
                .unwrap();
        }
        for row in &rows {
            let live = registry
                .operating_rule_lineage(&row.name, None)
                .await
                .unwrap();
            assert_eq!(live.active.as_ref(), Some(row));
            assert_eq!(live.versions.len(), 1, "{}", row.name);
        }
    }

    #[test]
    fn baseline_seeding_preserves_unpublished_and_retired_lineages() {
        let mut live = lineage(Some(row(1, "rate limit")));
        live.versions.insert(
            0,
            OperatingRuleVersion {
                version: 2,
                status: "draft".into(),
            },
        );
        assert!(seed_plan(&row(2, "draft conflict"), &live).is_err());
        live.active = None;
        live.versions[0].status = "retired".into();
        assert_eq!(
            seed_plan(&row(3, "authored update"), &live).unwrap(),
            SeedPlan::Inactive(2)
        );
    }
}
