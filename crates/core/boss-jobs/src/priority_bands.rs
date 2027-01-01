//! The priority band bundle's publish — `infra/platform/priority-bands/`
//! into the `priority_bands` table, insert-if-missing by (name, version)
//! (backlog 9ca42fe5, design 67f17da0 D2; car 2a, 2026-12-06).
//!
//! WHY. Car 1 landed the band files and their one reader
//! (`boss_core::priority`) and listed three things still owed in the
//! directory's README; this is the first: "the `priority_bands` table
//! with its seed and the pin holding it equal to this directory". D2
//! decided the shape — the same seed binary and `--seed-path` the
//! stations use, the same decision table (`crate::bundle_seed`) — so a
//! band edited without a version bump is refused naming the field, a
//! bump publishes the new row and retires the old, and every publish is
//! a `jobs.priority_band.published` fact on the record.
//!
//! WHAT READS THE TABLE: nothing yet, deliberately. Every binary answers
//! from the directory it compiled in, so a band read cannot fail on a
//! database it does not need; the table is the audited record of which
//! band versions went live and when. D3's "the rows come from the
//! table at service start" lands with the number (car 2b). The pin is
//! `tests/the_priority_band_table_is_the_directory_pg.rs`: seeding the
//! tree's directory leaves exactly the compiled registry active.
//!
//! The rows the seed publishes are read through
//! `boss_core::priority::parse_dir`, so the table can never hold a set
//! of bands the reader would refuse — a gap, an overlap, a word that
//! migrates nowhere is a refused boot, not a published row.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use boss_core::priority::{Band, Bands};
use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::bundle_seed::{BundleRegistry, BundleSeedError, Declared, SeedReport, seed_bundle};
use crate::registry::WorkflowStatus;

/// One row of `priority_bands`: a band file as published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PriorityBandSpec {
    pub status: WorkflowStatus,
    pub band: Band,
    pub created_at: DateTime<Utc>,
}

/// One flat object — the band's own keys beside `status` and
/// `created_at` — so the seed's refusal names a band's field (`default`)
/// rather than `band`, and the published fact reads like the file. By
/// hand rather than `#[serde(flatten)]`, which the band's
/// `deny_unknown_fields` forbids
/// (`a-flattened-struct-cannot-deny-unknown-fields`).
impl Serialize for PriorityBandSpec {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::Error;
        let mut row = serde_json::to_value(&self.band).map_err(S::Error::custom)?;
        let o = row
            .as_object_mut()
            .ok_or_else(|| S::Error::custom("a band serialises as an object"))?;
        o.insert(
            "status".into(),
            serde_json::to_value(self.status).map_err(S::Error::custom)?,
        );
        o.insert(
            "created_at".into(),
            serde_json::to_value(self.created_at).map_err(S::Error::custom)?,
        );
        row.serialize(s)
    }
}

impl Declared for PriorityBandSpec {
    fn name(&self) -> &str {
        &self.band.name
    }
    fn version(&self) -> i32 {
        self.band.version
    }
    fn status(&self) -> WorkflowStatus {
        self.status
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PriorityBandError {
    #[error("priority band registry storage: {0}")]
    Storage(String),
    #[error("{0}")]
    Conflict(String),
}

/// The bundle as rows to publish: every band, active, stamped `now`.
pub fn specs_of(bands: &Bands, now: DateTime<Utc>) -> Vec<PriorityBandSpec> {
    bands
        .all()
        .iter()
        .map(|band| PriorityBandSpec {
            status: WorkflowStatus::Active,
            band: band.clone(),
            created_at: now,
        })
        .collect()
}

/// The band bundle beside a Workflow bundle directory —
/// `<workflows dir>/../priority-bands` — found the way the seed binary
/// finds every sibling bundle, from the one `--seed-path`.
pub fn priority_bands_beside(workflows: &Path) -> PathBuf {
    workflows
        .parent()
        .map(|p| p.join("priority-bands"))
        .unwrap_or_else(|| PathBuf::from("priority-bands"))
}

/// The fact a publish records (payload: the row written).
pub fn published_event(
    actor: &boss_core::actor::ActorId,
    spec: &PriorityBandSpec,
) -> boss_core::event::Event {
    let payload =
        boss_core::publisher::inject_actor(serde_json::to_value(spec).unwrap_or_default(), actor);
    boss_core::event::Event::new(
        "jobs",
        crate::events::PRIORITY_BAND_PUBLISHED,
        payload,
        boss_clock_client::wall_now(),
    )
}

pub type PriorityBandSeedError = BundleSeedError<PriorityBandError>;

/// Publish `specs` into `registry` by the decision table in
/// [`crate::bundle_seed`]: classify every row first, refuse whole if
/// any row contradicts its live twin, then write. `dry_run` writes
/// nothing.
pub async fn seed_priority_bands<R: BundleRegistry<Spec = PriorityBandSpec> + ?Sized>(
    registry: &R,
    specs: &[PriorityBandSpec],
    actor: &boss_core::actor::ActorId,
    now: DateTime<Utc>,
    dry_run: bool,
) -> Result<SeedReport, BundleSeedError<R::Error>> {
    seed_bundle(registry, specs, actor, now, dry_run).await
}

/// The in-memory registry: the same decision, for the unit tests here.
#[derive(Debug, Default)]
pub struct InMemoryPriorityBands {
    rows: std::sync::Mutex<Vec<PriorityBandSpec>>,
    events: std::sync::Mutex<Vec<boss_core::event::Event>>,
}

impl InMemoryPriorityBands {
    /// Every active row, lowest floor first.
    pub fn active(&self) -> Vec<PriorityBandSpec> {
        let mut rows: Vec<PriorityBandSpec> = self
            .rows
            .lock()
            .map(|rows| rows.clone())
            .unwrap_or_default()
            .into_iter()
            .filter(|r| r.status == WorkflowStatus::Active)
            .collect();
        rows.sort_by_key(|r| r.band.floor);
        rows
    }

    /// What a publish recorded, in order.
    pub fn recorded_events(&self) -> Vec<boss_core::event::Event> {
        self.events.lock().map(|e| e.clone()).unwrap_or_default()
    }
}

#[async_trait]
impl BundleRegistry for InMemoryPriorityBands {
    type Spec = PriorityBandSpec;
    type Error = PriorityBandError;
    const LABEL: &'static str = "platform-priority-band-seed";
    const BUNDLE: &'static str = "infra/platform/priority-bands/<name>.toml";
    const VERSIONED: bool = true;

    async fn live_versions(&self, name: &str) -> Result<Vec<PriorityBandSpec>, PriorityBandError> {
        let rows = self
            .rows
            .lock()
            .map_err(|e| PriorityBandError::Storage(e.to_string()))?;
        Ok(rows
            .iter()
            .filter(|r| r.band.name == name)
            .cloned()
            .collect())
    }

    async fn publish_declared(
        &self,
        mut spec: PriorityBandSpec,
        actor: &boss_core::actor::ActorId,
        now: DateTime<Utc>,
    ) -> Result<PriorityBandSpec, PriorityBandError> {
        let mut rows = self
            .rows
            .lock()
            .map_err(|e| PriorityBandError::Storage(e.to_string()))?;
        let newest = crate::declared_version::newest(
            rows.iter()
                .filter(|r| r.band.name == spec.band.name)
                .map(|r| r.band.version),
        );
        if spec.band.version <= newest {
            return Err(PriorityBandError::Conflict(
                crate::declared_version::not_above(&spec.band.name, spec.band.version, newest),
            ));
        }
        for row in rows
            .iter_mut()
            .filter(|r| r.band.name == spec.band.name && r.status == WorkflowStatus::Active)
        {
            row.status = WorkflowStatus::Retired;
        }
        spec.status = WorkflowStatus::Active;
        spec.created_at = now;
        rows.push(spec.clone());
        self.events
            .lock()
            .map_err(|e| PriorityBandError::Storage(e.to_string()))?
            .push(published_event(actor, &spec));
        Ok(spec)
    }
}

#[cfg(feature = "postgres")]
pub use pg::PgPriorityBands;

#[cfg(feature = "postgres")]
mod pg {
    use super::*;
    use sqlx::Row;

    fn storage(e: impl std::fmt::Display) -> PriorityBandError {
        PriorityBandError::Storage(e.to_string())
    }

    const COLUMNS: &str = "name, version, status, label, floor, \"default\", meaning, \
         outranks_standard, triggers_escalation, first_dispatch_guard, migrates_from, created_at, \
         expires_after_hours, max_open";

    fn row_of(row: &sqlx::postgres::PgRow) -> Result<PriorityBandSpec, PriorityBandError> {
        let number = |column: &str| -> Result<u16, PriorityBandError> {
            let n: i32 = row.try_get(column).map_err(storage)?;
            u16::try_from(n).map_err(|_| storage(format!("{column} {n} is not a priority")))
        };
        let optional = |column: &str| -> Result<Option<u16>, PriorityBandError> {
            let n: Option<i32> = row.try_get(column).map_err(storage)?;
            n.map(|n| u16::try_from(n).map_err(|_| storage(format!("{column} {n} is not a count"))))
                .transpose()
        };
        let status: String = row.try_get("status").map_err(storage)?;
        let migrates: serde_json::Value = row.try_get("migrates_from").map_err(storage)?;
        Ok(PriorityBandSpec {
            status: status.parse().map_err(storage)?,
            band: Band {
                name: row.try_get("name").map_err(storage)?,
                version: row.try_get("version").map_err(storage)?,
                label: row.try_get("label").map_err(storage)?,
                floor: number("floor")?,
                default: number("default")?,
                meaning: row.try_get("meaning").map_err(storage)?,
                outranks_standard: row.try_get("outranks_standard").map_err(storage)?,
                triggers_escalation: row.try_get("triggers_escalation").map_err(storage)?,
                first_dispatch_guard: row.try_get("first_dispatch_guard").map_err(storage)?,
                expires_after_hours: optional("expires_after_hours")?,
                max_open: optional("max_open")?,
                migrates_from: serde_json::from_value(migrates).map_err(storage)?,
            },
            created_at: row.try_get("created_at").map_err(storage)?,
        })
    }

    /// The `priority_bands` table.
    #[derive(Debug, Clone)]
    pub struct PgPriorityBands {
        pool: sqlx::PgPool,
    }

    impl PgPriorityBands {
        pub fn new(pool: sqlx::PgPool) -> Self {
            Self { pool }
        }

        /// Every active row, lowest floor first.
        pub async fn active(&self) -> Result<Vec<PriorityBandSpec>, PriorityBandError> {
            let rows = sqlx::query(&format!(
                "SELECT {COLUMNS} FROM priority_bands WHERE status = 'active' ORDER BY floor"
            ))
            .fetch_all(&self.pool)
            .await
            .map_err(storage)?;
            rows.iter().map(row_of).collect()
        }
    }

    #[async_trait]
    impl BundleRegistry for PgPriorityBands {
        type Spec = PriorityBandSpec;
        type Error = PriorityBandError;
        const LABEL: &'static str = "platform-priority-band-seed";
        const BUNDLE: &'static str = "infra/platform/priority-bands/<name>.toml";
        const VERSIONED: bool = true;

        async fn live_versions(
            &self,
            name: &str,
        ) -> Result<Vec<PriorityBandSpec>, PriorityBandError> {
            let rows = sqlx::query(&format!(
                "SELECT {COLUMNS} FROM priority_bands WHERE name = $1 ORDER BY version"
            ))
            .bind(name)
            .fetch_all(&self.pool)
            .await
            .map_err(storage)?;
            rows.iter().map(row_of).collect()
        }

        async fn publish_declared(
            &self,
            mut spec: PriorityBandSpec,
            actor: &boss_core::actor::ActorId,
            now: DateTime<Utc>,
        ) -> Result<PriorityBandSpec, PriorityBandError> {
            let mut tx = self.pool.begin().await.map_err(storage)?;
            // The floor, read under the lineage's lock, as every
            // declared registry reads it (`crate::declared_version`).
            let newest = crate::declared_version::lock_and_read_newest(
                &mut tx,
                "priority_bands",
                "name",
                &spec.band.name,
            )
            .await
            .map_err(storage)?;
            if spec.band.version <= newest {
                return Err(PriorityBandError::Conflict(
                    crate::declared_version::not_above(&spec.band.name, spec.band.version, newest),
                ));
            }
            // Retire by name, then insert: the one-active index is
            // enforced per statement, so the order is load-bearing.
            sqlx::query(
                "UPDATE priority_bands SET status = 'retired' \
                 WHERE name = $1 AND status = 'active'",
            )
            .bind(&spec.band.name)
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
            spec.status = WorkflowStatus::Active;
            spec.created_at = now;
            let b = &spec.band;
            sqlx::query(&format!(
                "INSERT INTO priority_bands ({COLUMNS}) \
                 VALUES ($1, $2, 'active', $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)"
            ))
            .bind(&b.name)
            .bind(b.version)
            .bind(&b.label)
            .bind(i32::from(b.floor))
            .bind(i32::from(b.default))
            .bind(&b.meaning)
            .bind(b.outranks_standard)
            .bind(b.triggers_escalation)
            .bind(b.first_dispatch_guard)
            .bind(serde_json::to_value(&b.migrates_from).map_err(storage)?)
            .bind(spec.created_at)
            .bind(b.expires_after_hours.map(i32::from))
            .bind(b.max_open.map(i32::from))
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
            // The row and its fact commit or roll back together.
            boss_events::outbox::record_event_in_tx(&mut tx, &published_event(actor, &spec))
                .await
                .map_err(PriorityBandError::Storage)?;
            tx.commit().await.map_err(storage)?;
            Ok(spec)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle_seed::SeedOutcome;
    use boss_core::actor::ActorId;

    fn actor() -> ActorId {
        ActorId::Automation("platform-workflow-seed".into())
    }

    fn now() -> DateTime<Utc> {
        DateTime::<Utc>::UNIX_EPOCH + chrono::Duration::days(20_000)
    }

    fn tree() -> &'static Bands {
        boss_core::priority::bands().expect("the tree's bands validate")
    }

    /// The pin's in-memory half: the tree's directory, seeded into an
    /// empty registry, leaves exactly the compiled bands active, each a
    /// recorded fact — and a second boot writes nothing.
    #[tokio::test]
    async fn the_directory_seeds_to_exactly_the_compiled_registry() {
        let registry = InMemoryPriorityBands::default();
        let report =
            seed_priority_bands(&registry, &specs_of(tree(), now()), &actor(), now(), false)
                .await
                .expect("seed");
        assert_eq!(report.count(|o| *o == SeedOutcome::Inserted), 3);
        let active: Vec<Band> = registry.active().into_iter().map(|r| r.band).collect();
        assert_eq!(active, tree().all());
        let events = registry.recorded_events();
        assert_eq!(events.len(), 3);
        assert!(
            events
                .iter()
                .all(|e| e.kind == crate::events::PRIORITY_BAND_PUBLISHED)
        );
        let again =
            seed_priority_bands(&registry, &specs_of(tree(), now()), &actor(), now(), false)
                .await
                .expect("second boot");
        assert_eq!(again.count(|o| *o == SeedOutcome::Present), 3);
        assert_eq!(registry.recorded_events().len(), 3, "nothing re-recorded");
    }

    /// The version is the edit path: a band changed without a bump is
    /// refused naming the field, and a bump publishes over the old row.
    #[tokio::test]
    async fn a_band_edited_without_a_version_bump_is_refused_by_field() {
        let registry = InMemoryPriorityBands::default();
        seed_priority_bands(&registry, &specs_of(tree(), now()), &actor(), now(), false)
            .await
            .expect("seed");
        let mut edited = specs_of(tree(), now());
        let high = edited
            .iter_mut()
            .find(|s| s.band.name == "high")
            .expect("high");
        high.band.default = 550;
        let err = seed_priority_bands(&registry, &edited, &actor(), now(), false)
            .await
            .expect_err("refused");
        let text = err.to_string();
        let PriorityBandSeedError::Refused { rows, .. } = err else {
            panic!("want a refusal: {text}");
        };
        assert_eq!(rows[0].fields, vec!["default"]);
        assert!(
            text.contains("infra/platform/priority-bands/<name>.toml"),
            "{text}"
        );
        let high = edited
            .iter_mut()
            .find(|s| s.band.name == "high")
            .expect("high");
        high.band.version = 2;
        let report = seed_priority_bands(&registry, &edited, &actor(), now(), false)
            .await
            .expect("a bump publishes");
        assert_eq!(
            report.count(|o| *o == SeedOutcome::Published { superseded: 1 }),
            1
        );
        let high = registry
            .active()
            .into_iter()
            .find(|r| r.band.name == "high")
            .expect("high");
        assert_eq!((high.band.version, high.band.default), (2, 550));
    }

    #[test]
    fn the_bundle_beside_a_workflows_dir_is_its_sibling() {
        assert_eq!(
            priority_bands_beside(Path::new("infra/platform/workflows")),
            PathBuf::from("infra/platform/priority-bands")
        );
    }
}
