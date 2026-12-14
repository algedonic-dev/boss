//! THE PIN: the `priority_bands` table holds exactly the band directory
//! (backlog 9ca42fe5, design 67f17da0 D2/D3; car 2a, 2026-12-06) — and
//! the two adapters of its `BundleRegistry` port agree on every case.
//!
//! Car 1's README listed it as owed: "the `priority_bands` table with
//! its seed and the pin holding it equal to this directory". Every
//! binary answers from the directory it compiled in
//! (`boss_core::priority::bands`); the table is what the platform seed
//! publishes from the same directory. Each case seeds the tree's
//! directory through the seed's own path and reads the registry back:
//! the active rows are the compiled bands, field for field, each
//! published as a recorded fact, and a second boot writes nothing. A
//! column the Postgres adapter drops or mangles on the way in or out
//! fails here, naming the band; the in-memory adapter runs the same
//! cases, so the unit-level double cannot drift from the table
//! (`every_port_with_two_adapters_runs_one_suite`).

use boss_core::actor::ActorId;
use boss_core::priority::{Band, Bands, bands};
use boss_jobs::bundle_seed::{BundleRegistry, SeedOutcome};
use boss_jobs::events::PRIORITY_BAND_PUBLISHED;
use boss_jobs::priority_bands::{
    InMemoryPriorityBands, PgPriorityBands, PriorityBandError, PriorityBandSeedError,
    PriorityBandSpec, seed_priority_bands, specs_of,
};
use chrono::{DateTime, Utc};

fn actor() -> ActorId {
    ActorId::Automation("platform-workflow-seed".into())
}

fn now() -> DateTime<Utc> {
    DateTime::<Utc>::UNIX_EPOCH + chrono::Duration::days(20_000)
}

fn tree() -> &'static Bands {
    bands().expect("the tree's bands validate")
}

/// One adapter of the port and what its writes left, read the way each
/// adapter keeps it.
trait World {
    type R: BundleRegistry<Spec = PriorityBandSpec, Error = PriorityBandError>;
    fn registry(&self) -> &Self::R;
    /// Every active band, lowest floor first.
    async fn active(&self) -> Vec<Band>;
    /// The band name of every published fact, in the order recorded.
    async fn facts(&self) -> Vec<String>;
}

struct InMemory(InMemoryPriorityBands);

impl World for InMemory {
    type R = InMemoryPriorityBands;
    fn registry(&self) -> &InMemoryPriorityBands {
        &self.0
    }
    async fn active(&self) -> Vec<Band> {
        self.0.active().into_iter().map(|r| r.band).collect()
    }
    async fn facts(&self) -> Vec<String> {
        self.0
            .recorded_events()
            .into_iter()
            .filter(|e| e.kind == PRIORITY_BAND_PUBLISHED)
            .filter_map(|e| e.payload["name"].as_str().map(str::to_string))
            .collect()
    }
}

struct Postgres {
    registry: PgPriorityBands,
    pool: sqlx::PgPool,
}

impl World for Postgres {
    type R = PgPriorityBands;
    fn registry(&self) -> &PgPriorityBands {
        &self.registry
    }
    async fn active(&self) -> Vec<Band> {
        self.registry
            .active()
            .await
            .expect("read the table")
            .into_iter()
            .map(|r| r.band)
            .collect()
    }
    async fn facts(&self) -> Vec<String> {
        sqlx::query_scalar("SELECT payload->>'name' FROM event_outbox WHERE kind = $1 ORDER BY id")
            .bind(PRIORITY_BAND_PUBLISHED)
            .fetch_all(&self.pool)
            .await
            .expect("read the outbox")
    }
}

boss_testing::adapters_agree! {
    adapters {
        in_memory => (InMemory(InMemoryPriorityBands::default()), ()),
        postgres => {
            let db = boss_testing::TestDb::new().await;
            let world = Postgres {
                registry: PgPriorityBands::new(db.pool.clone()),
                pool: db.pool.clone(),
            };
            (world, db)
        },
    }
    cases {
        the_seeded_registry_is_the_compiled_directory,
        a_band_edited_without_a_version_bump_is_refused_by_field,
        a_version_bump_publishes_over_the_live_band,
    }
}

async fn seed<W: World>(
    w: &W,
    specs: &[PriorityBandSpec],
) -> Result<boss_jobs::bundle_seed::SeedReport, PriorityBandSeedError> {
    seed_priority_bands(w.registry(), specs, &actor(), now(), false).await
}

async fn the_seeded_registry_is_the_compiled_directory<W: World>(w: &W, adapter: &str) {
    let report = seed(w, &specs_of(tree(), now()))
        .await
        .expect("the directory seeds");
    assert_eq!(
        report.count(|o| *o == SeedOutcome::Inserted),
        tree().all().len(),
        "{adapter}: {report}"
    );
    assert_eq!(
        w.active().await,
        tree().all(),
        "{adapter}: the registry is the directory"
    );

    let mut recorded = w.facts().await;
    let mut names: Vec<String> = tree().all().iter().map(|b| b.name.clone()).collect();
    recorded.sort();
    names.sort();
    assert_eq!(recorded, names, "{adapter}: one published fact per band");

    let again = seed(w, &specs_of(tree(), now()))
        .await
        .expect("a second boot");
    assert_eq!(
        again.count(|o| *o == SeedOutcome::Present),
        tree().all().len(),
        "{adapter}: {again}"
    );
    assert_eq!(
        w.facts().await.len(),
        tree().all().len(),
        "{adapter}: nothing re-recorded"
    );
}

/// The version is the edit path: a band changed without a bump is
/// refused naming the field, and nothing is written.
async fn a_band_edited_without_a_version_bump_is_refused_by_field<W: World>(w: &W, adapter: &str) {
    seed(w, &specs_of(tree(), now())).await.expect("seed");
    let mut edited = specs_of(tree(), now());
    let high = edited
        .iter_mut()
        .find(|s| s.band.name == "high")
        .expect("high");
    high.band.default = 550;
    let err = seed(w, &edited).await.expect_err("refused");
    let text = err.to_string();
    let PriorityBandSeedError::Refused { rows, .. } = err else {
        panic!("{adapter}: want a refusal: {text}");
    };
    assert_eq!(rows[0].fields, vec!["default"], "{adapter}");
    assert!(
        text.contains("infra/platform/priority-bands/<name>.toml"),
        "{adapter}: {text}"
    );
    assert_eq!(w.active().await, tree().all(), "{adapter}: nothing written");
}

/// A bump publishes the new row and retires the old in one write.
async fn a_version_bump_publishes_over_the_live_band<W: World>(w: &W, adapter: &str) {
    seed(w, &specs_of(tree(), now())).await.expect("seed");
    let mut bumped = specs_of(tree(), now());
    let high = bumped
        .iter_mut()
        .find(|s| s.band.name == "high")
        .expect("high");
    high.band.version += 1;
    high.band.meaning = "a reworded meaning".into();
    let report = seed(w, &bumped).await.expect("a bump publishes");
    assert_eq!(
        report.count(|o| *o == SeedOutcome::Published { superseded: 1 }),
        1,
        "{adapter}: {report}"
    );
    let live = w
        .active()
        .await
        .into_iter()
        .find(|b| b.name == "high")
        .expect("high");
    assert_eq!(
        (live.version, live.meaning.as_str()),
        (2, "a reworded meaning"),
        "{adapter}"
    );
    let lineage = w
        .registry()
        .live_versions("high")
        .await
        .expect("the lineage");
    assert_eq!(
        lineage.len(),
        2,
        "{adapter}: the old version stays as history"
    );
}
