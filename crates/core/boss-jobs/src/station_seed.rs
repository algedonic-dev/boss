//! The platform station bundle's publish — `infra/platform/stations/`
//! into the station registry, insert-if-missing by (name, version).
//!
//! WHY (backlog 393d3234, consolidation H4, car 1 of 4; measured
//! 2026-09-18 on origin/main 1a09f660). Seven migrations were the only
//! home a platform station had. A migration is the wrong home for a
//! registry row: it runs once, so a fresh instance cannot re-declare
//! the row without replaying history (the playground's fresh database
//! inherited 31 example-tenant rule names that way on 2026-09-18); nothing
//! drift-checks it against the live row; and every edit is a contended
//! timestamped file. Dispatcher rules made this move on 2026-09-11
//! (`infra/dispatcher/rules/`) and the Workflow bundle before them
//! (`infra/platform/workflows/`, `boss-platform-workflow-seed`). This
//! is the same move for stations, on the same seed path.
//!
//! The decision table, the report and the refusal live in
//! [`crate::bundle_seed`] since car 2 (step plugins) needed them a
//! second time; this module is the station half of the port — the
//! one read of the lineage and the one write — plus where the bundle is.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::bundle_seed::{BundleRegistry, BundleSeedError, Declared, decide};
use crate::registry::WorkflowStatus;
use crate::seed_loader::{SeedLoaderError, load_stations};
use crate::stations::{StationError, StationRegistry, StationSpec, as_declared_stored, row_order};

pub use crate::bundle_seed::{Refusal, SeedOutcome, SeedReport, SeedRow, differing_fields};

/// The in-tree platform station bundle, resolved from this crate — a
/// DIRECTORY, one `<name>.toml` per station, beside the Workflow
/// bundle `crate::registry::platform_bundle_path` names.
pub fn platform_stations_path() -> &'static str {
    concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../infra/platform/stations"
    )
}

/// The station bundle that sits beside a Workflow bundle directory —
/// `<workflows dir>/../stations`. This is how the seed binary finds
/// it from the one `--seed-path` every launcher already passes
/// (bootstrap-db.sh, oss-quickstart init.sh), so no unit, Dockerfile
/// or script needed an edit to start publishing stations.
pub fn stations_beside(workflows: &Path) -> std::path::PathBuf {
    workflows
        .parent()
        .map(|p| p.join("stations"))
        .unwrap_or_else(|| std::path::PathBuf::from("stations"))
}

/// Load the bundle beside a Workflow bundle directory, or `None` when
/// there is none there — a caller decides what absence means (the
/// seed binary warns; a test asserts).
pub fn load_stations_beside(workflows: &Path) -> Option<Result<Vec<StationSpec>, SeedLoaderError>> {
    let dir = stations_beside(workflows);
    dir.is_dir().then(|| load_stations(&dir))
}

impl Declared for StationSpec {
    fn name(&self) -> &str {
        &self.name
    }
    fn version(&self) -> i32 {
        self.version
    }
    fn status(&self) -> WorkflowStatus {
        self.status
    }
}

#[async_trait]
impl<'a> BundleRegistry for dyn StationRegistry + 'a {
    type Spec = StationSpec;
    type Error = StationError;
    const LABEL: &'static str = "platform-station-seed";
    const BUNDLE: &'static str = "infra/platform/stations/<name>.toml";
    const VERSIONED: bool = true;

    async fn live_versions(&self, name: &str) -> Result<Vec<StationSpec>, StationError> {
        self.list_versions(name).await
    }

    async fn publish_declared(
        &self,
        spec: StationSpec,
        actor: &boss_core::actor::ActorId,
        now: DateTime<Utc>,
    ) -> Result<StationSpec, StationError> {
        StationRegistry::publish_declared(self, spec, actor, now).await
    }
}

pub type StationSeedError = BundleSeedError<StationError>;

/// Publish `specs` into `registry` by the decision table in
/// [`crate::bundle_seed`]. Classifies every row first and refuses
/// whole if any row contradicts its live twin; then finds the order of
/// the rows it writes against the rows active now ([`publish_order`]) —
/// a bundle no order can publish whole is refused before the first
/// write — and writes them in it, each judged again at its own write.
/// `dry_run` reports what would be written and writes nothing.
///
/// THE PLAN IS A PLAN; THE WRITE IS WHAT IS JUDGED (review a6433bff
/// B1). The order is found against one read of the active rows, and
/// each row publishes in a transaction of its own, so a station another
/// writer publishes after that read — valid when it lands — can make a
/// write the order placed next break the books: a parent's planned
/// shrink committed after a new child drew on what it was giving up,
/// and nothing judged it again. So the seed writes each row through
/// [`StationRegistry::publish_declared_judged`], which reads the active
/// tree under the one lock every declared station write takes and
/// judges the write against it by the rule the order was found by. A
/// write refused there stops the seed, and its error names the rows of
/// this seed already standing before it. Every tree a reader can see
/// stays whole, whoever else writes.
///
/// This is why the station seed writes its own rows rather than through
/// [`crate::bundle_seed::seed_bundle`]: the decision table, the report
/// and the refusal are still that module's, and only the write differs.
pub async fn seed_stations(
    registry: &dyn StationRegistry,
    specs: &[StationSpec],
    actor: &boss_core::actor::ActorId,
    now: DateTime<Utc>,
    dry_run: bool,
) -> Result<SeedReport, StationSeedError> {
    let seed = <dyn StationRegistry as BundleRegistry>::LABEL;
    let registry_error = |row: String, error| BundleSeedError::Registry { seed, row, error };
    let live = registry
        .list_active()
        .await
        .map_err(|e| registry_error("(the active rows, read for the publish order)".into(), e))?;
    // The decision table, row by row, as seed_bundle reads it: only the
    // rows it inserts or publishes change what a reader sees, and a row
    // contradicting its live twin refuses the bundle before any write,
    // every such row named at once.
    let mut writes = Vec::new();
    let mut kept = Vec::new();
    let mut refusals = Vec::new();
    for spec in specs {
        let versions = registry
            .list_versions(&spec.name)
            .await
            .map_err(|e| registry_error(spec.name.clone(), e))?;
        match decide(&versions, spec, true) {
            Ok(outcome @ (SeedOutcome::Inserted | SeedOutcome::Published { .. })) => {
                writes.push((spec.clone(), outcome))
            }
            Ok(outcome) => kept.push((spec.clone(), outcome)),
            Err(refusal) => refusals.push(refusal),
        }
    }
    if !refusals.is_empty() {
        return Err(BundleSeedError::Refused {
            seed,
            bundle: <dyn StationRegistry as BundleRegistry>::BUNDLE,
            rows: refusals,
        });
    }
    // Each write judged as the row the adapter will store for it.
    let rows: Vec<StationSpec> = writes
        .iter()
        .map(|(s, _)| as_declared_stored(s.clone(), now))
        .collect();
    let books = Books::for_bundle(&live, &rows);
    let order = books.order(&live, &rows)?;
    let ordered: Vec<(StationSpec, SeedOutcome)> =
        order.iter().map(|i| writes[*i].clone()).collect();
    let report = SeedReport {
        label: seed,
        dry_run,
        rows: ordered
            .iter()
            .chain(&kept)
            .map(|(spec, outcome)| SeedRow {
                name: spec.name.clone(),
                version: Some(spec.version),
                outcome: outcome.clone(),
            })
            .collect(),
    };
    if dry_run {
        return Ok(report);
    }
    let mut standing: Vec<String> = Vec::new();
    for ((spec, _), judged) in ordered.into_iter().zip(order.iter().map(|i| &rows[*i])) {
        let row = format!("{}@v{}", spec.name, spec.version);
        let judge = |before: &[StationSpec]| match books.new_break(&refs(before), judged) {
            Some(why) => Err(why),
            None => Ok(()),
        };
        registry
            .publish_declared_judged(spec, actor, now, &judge)
            .await
            .map_err(|error| registry_error(standing_before(&row, &standing), error))?;
        standing.push(row);
    }
    Ok(report)
}

/// A failed write's row, named with what this seed left standing before
/// it — a seed that stops part way says what landed.
fn standing_before(row: &str, standing: &[String]) -> String {
    if standing.is_empty() {
        format!("{row} (no row of this seed written before it)")
    } else {
        format!(
            "{row} (this seed's rows written before it, standing: {})",
            standing.join(", ")
        )
    }
}

/// The order the seed writes a station bundle in, so that the tree a
/// reader sees BETWEEN two rows' transactions keeps its books (backlog
/// 713cf842, review 6030e188 B1). Each row publishes alone, and a claim
/// reads whatever is active in between: Estate v3 holding host:w-1 9
/// from an Operations still at v3 holding none was a snapshot whose
/// books refuse every host:w-1 claim as line-unreadable, and one a seed
/// stopped between the two rows would have left standing.
///
/// THE ORDER IS FOUND, NOT RANKED (review 315c3aba B1). The first rule
/// ranked each row by its own amounts and its destination parent, and a
/// station moving to a new parent with the same allocation is both a
/// release (its old parent's books) and a draw (its new parent's) that a
/// rank of one row cannot see: Operations giving up 9 went first while
/// its Estate, moving to Engineering with the same 9, still held them
/// from it. So the seed plays the writes forward over the live rows, and
/// a write may come next only if the tree after it breaks nothing
/// [`breaks`] judges that the tree just before it did not already break
/// — every id names one station, every parent named exists, every line
/// reaches the one root, and per parent and pool the children hold no
/// more than the parent does. That
/// covers moves, resizes, and a row that grows one pool while giving up
/// another, in any mix. The same rule judges each write again when it is
/// written ([`seed_stations`]).
///
/// THE SEARCH IS COMPLETE (review a6433bff B2). The order that rule
/// first found committed to the first row that fitted and never tried
/// another, so a bundle with an order could be refused: three children
/// of the root going from (2,0) (0,0) (0,2) to (0,1) (2,0) (2,0) in two
/// pools fit B first and then neither A nor C, while C, A, B keeps the
/// books throughout. Which rows are written decides the tree, whatever
/// order they were written in, so whether a write may come next depends
/// only on that set: the search is depth-first over the sets, trying
/// rows in the bundle's order, and remembers every set it has proven a
/// dead end. A bundle with an order is published in the first one found;
/// one without is refused only after every reachable set was tried.
/// That is exponential in the worst case, so it judges at most
/// [`ORDER_SEARCH_BOUND`] writes; a search that stops there refuses too,
/// saying it did not prove that no order exists.
///
/// A refused bundle is refused before anything is written, naming where
/// the search got furthest: the rows left there and what the first of
/// them would break. Such an edit publishes as two bundle versions, the
/// one that lets go first. A tree already broken before the seed began
/// is not made the seed's to judge; what it holds still may not get a
/// new break. The root holds each pool whole, and its capacity is the
/// pool registry's, which this seed does not read, so the root's
/// children are held to the larger of what they hold now and after the
/// bundle: both trees passed the capacity rule, and nothing between them
/// may exceed both.
pub fn publish_order(
    live: &[StationSpec],
    writes: &[StationSpec],
) -> Result<Vec<StationSpec>, StationSeedError> {
    let stored: Vec<StationSpec> = writes
        .iter()
        .map(|s| as_declared_stored(s.clone(), s.created_at))
        .collect();
    let order = Books::for_bundle(live, &stored).order(live, &stored)?;
    Ok(order.into_iter().map(|i| writes[i].clone()).collect())
}

/// How many writes [`publish_order`] judges before it stops searching.
/// A bundle with an order the first-fit walk finds judges at most n·(n+1)/2
/// for n rows written — 435 for the 29-row platform bundle into an empty
/// registry — so the bound is met only by backtracking.
pub const ORDER_SEARCH_BOUND: usize = 20_000;

/// The rule a seed holds every tree between two of its writes to: no
/// write adds a break the tree before it did not have, with the root's
/// children held to `root_bound`.
struct Books {
    root_bound: BTreeMap<String, Amount>,
}

impl Books {
    fn for_bundle(live: &[StationSpec], writes: &[StationSpec]) -> Self {
        let live = refs(live);
        let end = writes.iter().fold(live.clone(), |rows, s| with(&rows, s));
        Self {
            root_bound: larger_of(root_holds(&live), root_holds(&end)),
        }
    }

    /// What writing `spec` over `before` breaks that `before` did not.
    fn new_break(&self, before: &[&StationSpec], spec: &StationSpec) -> Option<String> {
        self.new_break_over(&breaks(before, &self.root_bound), before, spec)
    }

    /// [`Self::new_break`], with `before`'s own breaks already read.
    fn new_break_over(
        &self,
        was: &BTreeMap<String, String>,
        before: &[&StationSpec],
        spec: &StationSpec,
    ) -> Option<String> {
        breaks(&with(before, spec), &self.root_bound)
            .into_iter()
            .find(|(key, _)| !was.contains_key(key))
            .map(|(_, why)| why)
    }

    /// The indices of `writes` in an order every step of which keeps the
    /// books, or the refusal saying how far the search got.
    fn order(
        &self,
        live: &[StationSpec],
        writes: &[StationSpec],
    ) -> Result<Vec<usize>, StationSeedError> {
        let mut search = Search {
            books: self,
            writes,
            dead: HashSet::new(),
            judged: 0,
            stopped: false,
            furthest: None,
        };
        let mut written = vec![false; writes.len()];
        let mut order = Vec::with_capacity(writes.len());
        if search.walk(&refs(live), &mut written, &mut order) {
            return Ok(order);
        }
        let (rows, why) = search
            .furthest
            .map(|(_, rows, why)| (rows, why))
            .unwrap_or_else(|| (writes.iter().map(label).collect(), String::new()));
        Err(BundleSeedError::Unordered {
            seed: <dyn StationRegistry as BundleRegistry>::LABEL,
            bundle: <dyn StationRegistry as BundleRegistry>::BUNDLE,
            rows,
            why,
            stopped_after: search.stopped.then_some(search.judged),
        })
    }
}

/// The depth-first search [`publish_order`] describes.
struct Search<'a> {
    books: &'a Books,
    writes: &'a [StationSpec],
    /// Sets of written rows from which no order finishes.
    dead: HashSet<Vec<bool>>,
    judged: usize,
    stopped: bool,
    /// The deepest dead end: how many rows were written there, the rows
    /// left (the one that broke first, first), and what it broke.
    furthest: Option<(usize, Vec<String>, String)>,
}

impl<'a> Search<'a> {
    fn walk(
        &mut self,
        tree: &[&'a StationSpec],
        written: &mut [bool],
        order: &mut Vec<usize>,
    ) -> bool {
        if order.len() == self.writes.len() {
            return true;
        }
        if self.dead.contains(&*written) {
            return false;
        }
        let was = breaks(tree, &self.books.root_bound);
        let mut refused: Option<(usize, String)> = None;
        let writes = self.writes;
        for (i, spec) in writes.iter().enumerate() {
            if written[i] {
                continue;
            }
            if self.judged >= ORDER_SEARCH_BOUND {
                self.stopped = true;
                return false;
            }
            self.judged += 1;
            if let Some(why) = self.books.new_break_over(&was, tree, spec) {
                refused.get_or_insert((i, why));
                continue;
            }
            written[i] = true;
            order.push(i);
            if self.walk(&with(tree, spec), written, order) {
                return true;
            }
            order.pop();
            written[i] = false;
            if self.stopped {
                return false;
            }
        }
        if let Some((first, why)) = refused
            && self
                .furthest
                .as_ref()
                .is_none_or(|(depth, ..)| order.len() > *depth)
        {
            let rows = std::iter::once(first)
                .chain((0..writes.len()).filter(|j| !written[*j] && *j != first))
                .map(|j| label(&writes[j]))
                .collect();
            self.furthest = Some((order.len(), rows, why));
        }
        self.dead.insert(written.to_vec());
        false
    }
}

fn label(spec: &StationSpec) -> String {
    format!("{}@v{}", spec.name, spec.version)
}

fn refs(rows: &[StationSpec]) -> Vec<&StationSpec> {
    rows.iter().collect()
}

/// `rows` with `spec` written: its name's row replaced, or added. The
/// order this leaves decides nothing — [`tree_of`] reads every tree in
/// the registry's own row order.
fn with<'a>(rows: &[&'a StationSpec], spec: &'a StationSpec) -> Vec<&'a StationSpec> {
    rows.iter()
        .copied()
        .filter(|r| r.name != spec.name)
        .chain(std::iter::once(spec))
        .collect()
}

/// The rows of `rows` that stand in the tree, in the order the registry
/// hands them back ([`crate::stations::row_order`]).
///
/// THE TREE A WRITE IS JUDGED IN IS THE TREE THE REGISTRY WILL HOLD, IN
/// ITS ORDER (review 062313bc B1). Where an id is already shared, the
/// order decides which holder a child's parent is: every reader takes the
/// first ([`crate::station_tree::by_id`]), in the adapters' order. The
/// candidate once kept the order it was built in — the written row
/// appended last — so with Alpha and Beta both at X and Child naming X, a
/// write moving Alpha under Child resolved X to Beta, saw every line reach
/// the root, and committed a cycle the registry, reading X as Alpha,
/// holds. Judged in the one order, the judged tree is the read one: a set
/// of rows, whatever order a caller built or handed it in.
fn tree_of<'a>(rows: &[&'a StationSpec]) -> Vec<&'a StationSpec> {
    let mut tree: Vec<&StationSpec> = rows
        .iter()
        .copied()
        .filter(|s| crate::station_tree::stands_in_the_tree(s))
        .collect();
    tree.sort_by(|a, b| row_order(a, b));
    tree
}

type Amount = crate::flow_resources::Amount;

/// Per pool, what the one root's children hold together in `rows`. Empty
/// without exactly one root, and an amount that does not parse counts
/// nothing here: [`breaks`] names it.
fn root_holds(rows: &[&StationSpec]) -> BTreeMap<String, Amount> {
    let tree = tree_of(rows);
    let mut roots = tree.iter().filter(|r| r.parent.is_none());
    let (Some(root), None) = (roots.next(), roots.next()) else {
        return BTreeMap::new();
    };
    let mut held: BTreeMap<String, Vec<Amount>> = BTreeMap::new();
    for child in tree
        .iter()
        .filter(|c| c.parent.is_some() && c.parent == root.id)
    {
        for (pool, q) in &child.allocation {
            if let Ok(amount) = q.amount() {
                held.entry(pool.clone()).or_default().push(amount);
            }
        }
    }
    held.into_iter()
        .filter_map(|(pool, amounts)| Amount::sum(amounts.iter()).ok().map(|s| (pool, s)))
        .collect()
}

fn larger_of(a: BTreeMap<String, Amount>, b: BTreeMap<String, Amount>) -> BTreeMap<String, Amount> {
    b.into_iter().fold(a, |mut out, (pool, amount)| {
        let larger = match out.remove(&pool) {
            Some(held) if held > amount => held,
            _ => amount,
        };
        out.insert(pool, larger);
        out
    })
}

/// What keeps a reader of `rows` from a whole tree, keyed by what it is
/// about (a station's line, a parent's books in one pool) so the same
/// break is the same key whatever amounts it carries; the value says it
/// in words. The rules are [`crate::station_tree::validate_station_tree`]'s
/// that a claim's line and books read ([`crate::flow_resources::books`]),
/// with the root's capacity read as `root_bound`.
///
/// AN ID NAMES ONE STATION, judged by the validator's own rule
/// ([`crate::station_tree::shared_ids`], review 97b55cfe B1). This map
/// once keyed the rows by id, so a second active row at an id replaced
/// the first and the collision was never a break: the order could write
/// a new station at an id before the row leaving it moved, and a write
/// accepted an id another writer had just published. The key names the
/// id and its holders, sorted, so a collision the tree already had stays
/// the tree's, and one more holder is a new break.
///
/// A LINE GOES WHERE EVERY READER SAYS IT GOES (review 062313bc B1): the
/// tree is read in the registry's row order ([`tree_of`]), its ids
/// resolved by [`crate::station_tree::by_id`] and its lines walked by the
/// validator's own [`crate::station_tree::chain`], so a collision the
/// tree already holds resolves here to the holder every reader takes.
fn breaks(
    rows: &[&StationSpec],
    root_bound: &BTreeMap<String, Amount>,
) -> BTreeMap<String, String> {
    let tree = tree_of(rows);
    let ids = crate::station_tree::by_id(&tree);
    let mut out = BTreeMap::new();
    for shared in crate::station_tree::shared_ids(&tree) {
        let mut names = shared.names.clone();
        names.sort_unstable();
        out.insert(
            format!("id {} {}", shared.id, names.join(",")),
            shared.to_string(),
        );
    }
    let roots = tree.iter().filter(|r| r.parent.is_none()).count();
    if roots != 1 && !tree.is_empty() {
        out.insert(
            "roots".to_string(),
            format!("a tree of {roots} roots, where it holds one"),
        );
    }
    // Each line by the validator's own walk over the same resolution
    // (review 062313bc B1), so the seed and the tree's rules cannot
    // disagree about where a line goes.
    for row in &tree {
        match crate::station_tree::chain(row, &ids) {
            Ok(_) => {}
            Err((walked, None)) => {
                let parent = walked
                    .last()
                    .and_then(|s| s.parent.as_deref())
                    .unwrap_or_default();
                out.insert(
                    format!("line {}", row.name),
                    format!(
                        "`{}` under `{parent}`, which no active row declares as its id",
                        row.name
                    ),
                );
            }
            Err((_, Some(_))) => {
                out.insert(
                    format!("line {}", row.name),
                    format!("`{}` in a cycle that never reaches the root", row.name),
                );
            }
        }
    }
    for parent in &tree {
        let Some(id) = parent.id.as_deref() else {
            continue;
        };
        let children: Vec<&StationSpec> = tree
            .iter()
            .copied()
            .filter(|c| c.parent.as_deref() == Some(id))
            .collect();
        let pools: std::collections::BTreeSet<&str> = children
            .iter()
            .flat_map(|c| c.allocation.keys().map(String::as_str))
            .collect();
        for pool in pools {
            if let Err(why) = books_hold(parent, &children, pool, root_bound) {
                out.insert(format!("books {} {pool}", parent.name), why);
            }
        }
    }
    out
}

/// `parent`'s books in `pool`: its children hold no more than it does.
fn books_hold(
    parent: &StationSpec,
    children: &[&StationSpec],
    pool: &str,
    root_bound: &BTreeMap<String, Amount>,
) -> Result<(), String> {
    let amounts = children
        .iter()
        .filter_map(|c| c.allocation.get(pool))
        .map(|q| q.amount())
        .collect::<Result<Vec<_>, _>>()?;
    let sum = Amount::sum(amounts.iter())?;
    let held = if parent.parent.is_none() {
        root_bound.get(pool).cloned().unwrap_or_else(Amount::zero)
    } else {
        match parent.allocation.get(pool) {
            Some(q) => q.amount()?,
            None => {
                return Err(format!(
                    "stations holding `{pool}` from `{}`, which holds none of it",
                    parent.name
                ));
            }
        }
    };
    if sum > held {
        return Err(format!(
            "the stations in `{}` holding {sum} of `{pool}`, more than the {held} it holds",
            parent.name
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::station_queue::StationPredicate;
    use crate::stations::{InMemoryStations, StationKind};
    use boss_core::actor::ActorId;

    fn actor() -> ActorId {
        ActorId::Automation("platform-workflow-seed".into())
    }

    fn now() -> DateTime<Utc> {
        DateTime::<Utc>::UNIX_EPOCH + chrono::Duration::days(20_000)
    }

    fn spec(name: &str, version: i32) -> StationSpec {
        let mut s = StationSpec::draft(
            name,
            format!("Station {name}"),
            StationKind::Group,
            StationPredicate {
                kind: Some("ship-a-change".into()),
                ..Default::default()
            },
            now(),
        );
        s.version = version;
        s.status = crate::registry::WorkflowStatus::Active;
        s
    }

    async fn seeded(specs: &[StationSpec]) -> InMemoryStations {
        let registry = InMemoryStations::new();
        seed_stations(&registry, specs, &actor(), now(), false)
            .await
            .expect("seed into an empty registry");
        registry
    }

    #[tokio::test]
    async fn an_empty_registry_gets_every_row_at_its_declared_version() {
        let registry = InMemoryStations::new();
        let report = seed_stations(
            &registry,
            &[spec("dock", 3), spec("repair", 1)],
            &actor(),
            now(),
            false,
        )
        .await
        .expect("seed");
        assert_eq!(report.count(|o| *o == SeedOutcome::Inserted), 2);
        let dock = registry.get_active("dock").await.expect("dock active");
        assert_eq!(dock.version, 3, "the DECLARED version lands, not max+1");
        assert_eq!(
            registry
                .list_versions("dock")
                .await
                .expect("versions")
                .len(),
            1,
            "no synthetic history below the declared version"
        );
        assert_eq!(
            registry.recorded_events().len(),
            2,
            "one jobs.station.published per row written"
        );
    }

    #[tokio::test]
    async fn a_second_run_is_a_no_op_that_records_nothing() {
        let registry = seeded(&[spec("dock", 3)]).await;
        let before = registry.recorded_events().len();
        let report = seed_stations(&registry, &[spec("dock", 3)], &actor(), now(), false)
            .await
            .expect("seed");
        assert_eq!(report.rows[0].outcome, SeedOutcome::Present);
        assert_eq!(registry.recorded_events().len(), before);
    }

    #[tokio::test]
    async fn a_row_edited_without_a_version_bump_is_refused_by_field() {
        let registry = seeded(&[spec("dock", 3), spec("repair", 1)]).await;
        let mut edited = spec("dock", 3);
        edited.title = "Renamed".into();
        let mut also = spec("repair", 1);
        also.discipline = vec![crate::station_queue::DisciplineKey::Age];
        let err = seed_stations(&registry, &[edited, also], &actor(), now(), false)
            .await
            .expect_err("refused");
        let StationSeedError::Refused { rows: refusals, .. } = err else {
            panic!("expected a refusal");
        };
        assert_eq!(refusals.len(), 2, "every offending row is named at once");
        assert_eq!(refusals[0].name, "dock");
        assert_eq!(refusals[0].fields, vec!["title"]);
        assert_eq!(refusals[1].fields, vec!["discipline"]);
        assert_eq!(
            registry.get_active("dock").await.expect("dock").title,
            "Station dock",
            "a refused seed writes nothing"
        );
    }

    #[tokio::test]
    async fn a_version_bump_publishes_over_the_lower_live_row() {
        let registry = seeded(&[spec("dock", 3)]).await;
        let bumped = spec("dock", 4);
        let report = seed_stations(&registry, &[bumped], &actor(), now(), false)
            .await
            .expect("seed");
        assert_eq!(
            report.rows[0].outcome,
            SeedOutcome::Published { superseded: 3 }
        );
        assert_eq!(registry.get_active("dock").await.expect("dock").version, 4);
        assert_eq!(
            registry
                .get_version("dock", 3)
                .await
                .expect("v3 is history")
                .status,
            crate::registry::WorkflowStatus::Retired
        );
    }

    #[tokio::test]
    async fn a_live_lineage_ahead_of_the_bundle_is_left_alone() {
        // An operator published v4 through the API after the bundle
        // seeded v3: v3 is retired live, v4 active.
        let registry = seeded(&[spec("dock", 3)]).await;
        let mut v4 = spec("dock", 4);
        v4.title = "Operator's dock".into();
        registry
            .publish_declared(v4, &actor(), now())
            .await
            .expect("operator publish");
        // The bundle still says v3 — and the operator's v4 is
        // NOT what v3 said. Neither a refusal nor a rewrite.
        let mut bundle_v3 = spec("dock", 3);
        bundle_v3.title = "Bundle says something else".into();
        let report = seed_stations(&registry, &[bundle_v3], &actor(), now(), false)
            .await
            .expect("an operator's later version is not the bundle's problem");
        assert_eq!(
            report.rows[0].outcome,
            SeedOutcome::Superseded { live_active: 4 }
        );
        assert_eq!(
            registry.get_active("dock").await.expect("dock").title,
            "Operator's dock"
        );
    }

    /// The Workflow seed's 12:42Z revert (backlog 8b2eaff2), on the
    /// versioned table: an operator retires a station and the bundle
    /// — at the retired version OR a version the registry never held
    /// — must not bring it back. Present means any version.
    #[tokio::test]
    async fn a_retired_lineage_is_left_retired_whatever_the_bundle_declares() {
        let registry = seeded(&[spec("dock", 3)]).await;
        registry
            .retire("dock", &actor(), now())
            .await
            .expect("the operator's retire");
        let before = registry.recorded_events().len();
        let report = seed_stations(&registry, &[spec("dock", 3)], &actor(), now(), false)
            .await
            .expect("seed");
        assert_eq!(report.rows[0].outcome, SeedOutcome::Retired { newest: 3 });
        let report = seed_stations(&registry, &[spec("dock", 4)], &actor(), now(), false)
            .await
            .expect("seed");
        assert_eq!(
            report.rows[0].outcome,
            SeedOutcome::Retired { newest: 3 },
            "a version bump in the bundle is not a re-activation either: {report}"
        );
        assert!(
            report.to_string().contains("dock@v4: retired (left alone)"),
            "{report}"
        );
        assert!(registry.get_active("dock").await.is_err());
        assert_eq!(registry.recorded_events().len(), before, "nothing written");
    }

    #[tokio::test]
    async fn a_bundle_behind_a_live_version_it_never_declared_is_left_alone() {
        let registry = seeded(&[spec("dock", 5)]).await;
        let report = seed_stations(&registry, &[spec("dock", 3)], &actor(), now(), false)
            .await
            .expect("seed");
        assert_eq!(
            report.rows[0].outcome,
            SeedOutcome::Behind { live_active: 5 }
        );
        assert_eq!(registry.get_active("dock").await.expect("dock").version, 5);
    }

    #[tokio::test]
    async fn a_dry_run_reports_and_writes_nothing() {
        let registry = InMemoryStations::new();
        let report = seed_stations(&registry, &[spec("dock", 3)], &actor(), now(), true)
            .await
            .expect("dry run");
        assert_eq!(report.rows[0].outcome, SeedOutcome::Inserted);
        assert!(report.to_string().contains("WOULD be inserted"), "{report}");
        assert!(registry.list_active().await.expect("list").is_empty());
    }

    /// A tree row: `name` under `parent` (by id), holding `(p, q)` of
    /// pools `p` and `q`, a zero left undeclared.
    fn holding(name: &str, version: i32, parent: Option<&str>, p: i32, q: i32) -> StationSpec {
        let mut s = spec(name, version);
        s.id = Some(format!("id-{name}"));
        s.parent = parent.map(|p| format!("id-{p}"));
        // A tree row declares its mode, which the adapters' viability
        // gate holds every write to.
        s.mode = Some(crate::stations::StationMode::Standing);
        for (pool, amount) in [("p", p), ("q", q)] {
            if amount > 0 {
                s.allocation
                    .insert(pool.into(), crate::resources::Quantity::from(amount));
            }
        }
        s
    }

    /// REVIEW a6433bff B2, the reviewer's own counterexample. Three
    /// children of the root and two pools; in bundle order A, B, C their
    /// allocations go from A=(2,0) B=(0,0) C=(0,2) to A=(0,1) B=(2,0)
    /// C=(2,0), so the root's children are held to (4,2). B is the first
    /// row that fits, and after it neither A (2,3) nor C (6,0) does — a
    /// planner that commits to its first fit refuses a bundle C, A, B
    /// publishes whole: (4,0), (2,1), (4,1).
    #[test]
    fn an_order_exists_past_a_first_fit_that_dead_ends() {
        let live = vec![
            holding("root", 1, None, 0, 0),
            holding("a", 1, Some("root"), 2, 0),
            holding("b", 1, Some("root"), 0, 0),
            holding("c", 1, Some("root"), 0, 2),
        ];
        let writes = vec![
            holding("a", 2, Some("root"), 0, 1),
            holding("b", 2, Some("root"), 2, 0),
            holding("c", 2, Some("root"), 2, 0),
        ];
        let order = publish_order(&live, &writes).expect("C, A, B publishes whole");
        let names: Vec<&str> = order.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["c", "a", "b"]);
    }

    /// A parent and its child trading pool p for pool q together have no
    /// order: the child cannot draw q before its parent holds it, and the
    /// parent cannot give p up while its child holds it. Alone, every
    /// order is tried and the refusal says so. Beside twenty new rows any
    /// order admits, the sets of written rows number 2^20, the search
    /// stops at its bound, and the refusal says it did not prove that
    /// none exists — refused either way, and nothing written.
    #[test]
    fn a_refusal_says_whether_every_order_was_tried() {
        let live = vec![
            holding("root", 1, None, 0, 0),
            holding("parent", 1, Some("root"), 1, 0),
            holding("child", 1, Some("parent"), 1, 0),
        ];
        let trade = vec![
            holding("parent", 2, Some("root"), 0, 1),
            holding("child", 2, Some("parent"), 0, 1),
        ];
        let err = publish_order(&live, &trade).expect_err("no order trades both");
        let StationSeedError::Unordered {
            rows,
            stopped_after,
            ..
        } = &err
        else {
            panic!("expected Unordered: {err}");
        };
        assert_eq!(*stopped_after, None, "two rows are searched whole: {err}");
        assert_eq!(rows.len(), 2, "{err}");
        assert!(err.to_string().contains("every order"), "{err}");

        let leaves: Vec<StationSpec> = (0..20)
            .map(|i| holding(&format!("leaf-{i:02}"), 1, Some("root"), 0, 0))
            .chain(trade)
            .collect();
        let err = publish_order(&live, &leaves).expect_err("still no order");
        let StationSeedError::Unordered { stopped_after, .. } = &err else {
            panic!("expected Unordered: {err}");
        };
        assert_eq!(*stopped_after, Some(ORDER_SEARCH_BOUND), "{err}");
        assert!(err.to_string().contains("did not prove"), "{err}");
    }

    /// REVIEW 97b55cfe B1, the reviewer's own counterexample. The root
    /// stands with Alpha under it at id X; the bundle declares a new
    /// sibling Beta at X and then Alpha again at Y. The tree before and
    /// the tree after each give every id to one station, and the books
    /// hold throughout — but Beta written first leaves Alpha and Beta
    /// both active at X until Alpha's move lands, and a seed stopped
    /// there leaves it standing. The tree validator refuses that tree,
    /// so the order may not write it: Alpha moves off X first.
    #[test]
    fn an_id_two_stations_hold_is_a_break_no_order_writes() {
        let at = |name: &str, version: i32, id: &str| {
            let mut s = holding(name, version, Some("root"), 0, 0);
            s.id = Some(id.into());
            s
        };
        let live = vec![holding("root", 1, None, 0, 0), at("alpha", 1, "id-x")];
        let writes = vec![at("beta", 1, "id-x"), at("alpha", 2, "id-y")];
        let tree =
            |rows: Vec<&StationSpec>| -> Vec<StationSpec> { rows.into_iter().cloned().collect() };
        let end = writes.iter().fold(refs(&live), |rows, s| with(&rows, s));
        let valid = crate::station_tree::validate_station_tree;
        assert_eq!(valid(&live, &[]), Vec::<String>::new(), "the live tree");
        assert_eq!(valid(&tree(end), &[]), Vec::<String>::new(), "the end");

        let order = publish_order(&live, &writes).expect("Alpha moves, then Beta lands");
        let names: Vec<&str> = order.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["alpha", "beta"]);
        let first = tree(with(&refs(&live), &order[0]));
        assert_eq!(
            valid(&first, &[]),
            Vec::<String>::new(),
            "the tree after the first planned write"
        );
    }

    /// The reviewer's tree of review 062313bc B1: the root, Alpha and
    /// Beta both at id X under it (a collision the registry already
    /// holds), and Child at Y naming X. Alpha sorts before Beta, so every
    /// reader of the registry resolves X to Alpha.
    fn a_tree_with_an_id_two_stations_hold() -> Vec<StationSpec> {
        let at = |name: &str, id: &str, parent: &str| {
            let mut s = holding(name, 1, None, 0, 0);
            s.id = Some(id.into());
            s.parent = Some(parent.into());
            s
        };
        vec![
            holding("root", 1, None, 0, 0),
            at("alpha", "id-x", "id-root"),
            at("beta", "id-x", "id-root"),
            at("child", "id-y", "id-x"),
        ]
    }

    /// Alpha moved under Child: X is Alpha, so Alpha and Child stand in
    /// a cycle.
    fn alpha_under_child() -> StationSpec {
        let mut alpha = holding("alpha", 2, None, 0, 0);
        alpha.id = Some("id-x".into());
        alpha.parent = Some("id-y".into());
        alpha
    }

    /// REVIEW 062313bc B1, the reviewer's own counterexample, through the
    /// real seed and the real adapter. The tree already holds X twice;
    /// the seed's write keeps that collision exactly as it was, and makes
    /// Alpha name Y. The candidate it judged appended Alpha after Beta, so
    /// X resolved to Beta there and every line reached the root — while
    /// the registry lists Alpha first, X is Alpha, and the write commits a
    /// cycle the validator refuses. The tree a write is judged in is the
    /// tree the registry will hold, in the order the registry holds it.
    #[tokio::test]
    async fn a_write_beside_an_id_two_stations_hold_is_judged_in_the_registrys_order() {
        let registry = InMemoryStations::new();
        for row in a_tree_with_an_id_two_stations_hold() {
            registry
                .publish_declared(row, &actor(), now())
                .await
                .expect("the collision the registry already holds");
        }
        let valid = crate::station_tree::validate_station_tree;
        let live = registry.list_active().await.expect("list");
        assert_eq!(
            valid(&live, &[]),
            vec!["station id `id-x` is declared by `alpha` and `beta`; an id names one station"],
            "the tree before: the collision, and every line reaches the root"
        );
        let err = seed_stations(&registry, &[alpha_under_child()], &actor(), now(), false)
            .await
            .expect_err("Alpha under Child is a cycle in the registry's own reading");
        assert!(err.to_string().contains("cycle"), "{err}");
        let live = registry.list_active().await.expect("list");
        assert_eq!(valid(&live, &[]).len(), 1, "nothing written: {live:?}");
        assert_eq!(
            registry.get_active("alpha").await.expect("alpha").version,
            1
        );
    }

    /// The planner judges a tree as a SET of rows: the order a caller
    /// hands the live rows in is not the order the registry holds them
    /// in, so it decides nothing. Reversed, the reviewer's tree still
    /// resolves X to Alpha.
    #[test]
    fn the_order_the_live_rows_are_handed_in_decides_nothing() {
        let live = a_tree_with_an_id_two_stations_hold();
        let reversed: Vec<StationSpec> = live.iter().rev().cloned().collect();
        for rows in [&live, &reversed] {
            let err =
                publish_order(rows, &[alpha_under_child()]).expect_err("a cycle in either order");
            assert!(err.to_string().contains("cycle"), "{err}");
        }
    }

    /// A declared write stores its row ACTIVE whatever status the spec
    /// carries (both adapters set it), so the seed judges the row as it
    /// will be stored. A row declared `draft` at an id Alpha holds was
    /// left out of the candidate tree as not standing in it, and then
    /// written active beside Alpha.
    #[tokio::test]
    async fn a_row_is_judged_as_the_active_row_it_is_written_as() {
        let registry = seeded(&[
            holding("root", 1, None, 0, 0),
            holding("alpha", 1, Some("root"), 0, 0),
        ])
        .await;
        let mut beta = holding("beta", 1, Some("root"), 0, 0);
        beta.id = Some("id-alpha".into());
        beta.status = crate::registry::WorkflowStatus::Draft;
        let err = seed_stations(&registry, &[beta], &actor(), now(), false)
            .await
            .expect_err("Beta would be written active at Alpha's id");
        assert!(err.to_string().contains("id-alpha"), "{err}");
        assert!(registry.get_active("beta").await.is_err());
    }

    #[test]
    fn created_at_is_not_part_of_the_declaration() {
        let a = spec("dock", 3);
        let mut b = spec("dock", 3);
        b.created_at = now() + chrono::Duration::hours(1);
        assert!(differing_fields(&a, &b).is_empty());
    }

    #[test]
    fn the_bundle_beside_a_workflows_dir_is_its_sibling() {
        assert_eq!(
            stations_beside(Path::new("infra/platform/workflows")),
            std::path::PathBuf::from("infra/platform/stations")
        );
    }
}
