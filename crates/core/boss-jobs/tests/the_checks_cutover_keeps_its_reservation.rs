//! THE CHECK LANE'S MOVE TO w-2 NEVER LENDS ITS CORES TO A BUILDER
//! (backlog 58ee2187, design 1d289a57; the move itself is b1559f5f, worked
//! on 9161d217).
//!
//! Engineering takes 3 vCPU of the utility host w-2 and its `checks` child
//! reserves all 3. The station seed wrote the two rows in two
//! transactions, Engineering first because the child cannot hold what its
//! parent does not. Between them the 3 floated, and a builder's claim
//! reads w-2 as the host of its line with the most room. These tests
//! seed the cutover over the rows as they stood on 2026-12-15 and read,
//! from every tree a reader could see, where a build or review run would
//! find room.

use std::collections::BTreeMap;

use boss_core::actor::ActorId;
use boss_jobs::flow_resources::{Amount, line_levels, room};
use boss_jobs::pools::{PoolCapacity, PoolSpec, load_pools, platform_pools_path};
use boss_jobs::resources::Quantity;
use boss_jobs::seed_loader::load_stations;
use boss_jobs::station_seed::{SeedOutcome, platform_stations_path, seed_stations};
use boss_jobs::station_tree::{host_of, line_of, validate_station_tree};
use boss_jobs::stations::{LinkedStationVersion, StationError, TreeJudge};
use boss_jobs::{InMemoryStations, PgStations, StationRegistry, StationSpec};
use boss_testing::TestDb;
use chrono::{DateTime, Utc};

fn actor() -> ActorId {
    ActorId::Automation("platform-workflow-seed".into())
}

fn at(secs: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_765_000_000 + secs, 0).expect("fixed instant")
}

fn pools() -> Vec<PoolSpec> {
    load_pools(platform_pools_path()).expect("the platform pool bundle parses")
}

/// The shipped tree with `engineering` and `checks` at `version`, holding
/// these shares. A row admitting through a protocol keeps its place and
/// its shares and loses only the declaration: the port judges that against
/// the Workflow registry, which these tests do not need, while the gates'
/// shares of w-1 and w-4 are part of the books they do judge (4d416279).
/// Those stand as they did on 2026-12-15 too: w-4 has had a second bay
/// since (c5bb354b), out of a larger share of Engineering's.
fn tree(version: i32, engineering: &[(&str, i32)], checks: &[(&str, i32)]) -> Vec<StationSpec> {
    let mut rows = load_stations(platform_stations_path()).expect("the bundle parses");
    for s in &mut rows {
        s.admits_with = None;
        let shares = match s.name.as_str() {
            "engineering" => engineering,
            "checks" => checks,
            "gates" => {
                s.allocation.insert("host:w-4".into(), Quantity::from(5));
                continue;
            }
            _ => continue,
        };
        s.version = version;
        s.allocation.retain(|pool, _| host_of(pool).is_none());
        s.borrow_limit.retain(|pool, _| host_of(pool).is_none());
        s.host_budgets.clear();
        for (pool, amount) in shares {
            s.allocation.insert((*pool).into(), Quantity::from(*amount));
            s.borrow_limit.insert((*pool).into(), Quantity::from(0));
        }
    }
    rows
}

/// The rows as GET /api/stations served them on 2026-12-15: engineering
/// v11 and checks v1.
fn standing() -> Vec<StationSpec> {
    tree(1, &[("host:w-1", 23), ("host:w-4", 15)], &[("host:w-4", 5)])
}

/// The approved placement (b1559f5f): checks holds 3 vCPU of w-2 and
/// nothing of w-4, and the builders' float on w-1 and w-4 is unchanged.
fn moved(version: i32) -> Vec<StationSpec> {
    tree(
        version,
        &[("host:w-1", 23), ("host:w-2", 3), ("host:w-4", 10)],
        &[("host:w-2", 3)],
    )
}

/// Per station where a run's worker is claimed, and per host its line may
/// draw on, the vCPU one more claim would find there with nothing running:
/// the numbers the claim door places a worker by. A host with no room is
/// left out, since no claim is placed on it.
fn worker_room(rows: &[StationSpec], pools: &[PoolSpec]) -> BTreeMap<(String, String), String> {
    let mut out = BTreeMap::new();
    for name in ["build", "review"] {
        let id = row(rows, name).id.as_deref();
        let line = line_of(rows, id);
        let hosts: Vec<&String> = line[..line.len() - 1]
            .iter()
            .flat_map(|s| s.allocation.keys())
            .filter(|pool| host_of(pool).is_some())
            .collect();
        assert!(!hosts.is_empty(), "{name}'s line reserves a host");
        for pool in hosts {
            let free = room(&line_levels(rows, id, pool, &capacity(pools, pool), &[]).unwrap())
                .unwrap_or_else(|e| panic!("{name} on {pool}: {e}"));
            if !free.is_zero() {
                out.insert((name.to_string(), pool.clone()), free.to_string());
            }
        }
    }
    out
}

fn capacity(pools: &[PoolSpec], name: &str) -> Amount {
    match &pools.iter().find(|p| p.name == name).expect(name).capacity {
        PoolCapacity::Configured { amount } => amount.amount().unwrap(),
        PoolCapacity::Unknown {} => panic!("{name} declares no capacity"),
    }
}

fn row<'a>(rows: &'a [StationSpec], name: &str) -> &'a StationSpec {
    rows.iter()
        .find(|s| s.name == name)
        .unwrap_or_else(|| panic!("a row named {name}"))
}

fn versions(rows: &[StationSpec]) -> (i32, i32) {
    (
        row(rows, "engineering").version,
        row(rows, "checks").version,
    )
}

/// The in-memory registry, keeping the tree each committed write left:
/// every tree a reader could have seen.
struct Watched {
    inner: InMemoryStations,
    seen: std::sync::Mutex<Vec<Vec<StationSpec>>>,
}

impl Watched {
    async fn over(rows: &[StationSpec]) -> Self {
        let inner = InMemoryStations::new();
        seed_stations(&inner, rows, &pools(), &actor(), at(0), false)
            .await
            .expect("the standing rows publish");
        Self {
            inner,
            seen: Default::default(),
        }
    }
    async fn look(&self) {
        let rows = self.inner.list_active().await.expect("the live rows");
        self.seen.lock().unwrap().push(rows);
    }
    async fn live(&self) -> Vec<StationSpec> {
        self.inner.list_active().await.expect("the live rows")
    }
}

#[async_trait::async_trait]
impl StationRegistry for Watched {
    async fn get_active(&self, name: &str) -> Result<StationSpec, StationError> {
        self.inner.get_active(name).await
    }
    async fn get_version(&self, name: &str, version: i32) -> Result<StationSpec, StationError> {
        self.inner.get_version(name, version).await
    }
    async fn list_active(&self) -> Result<Vec<StationSpec>, StationError> {
        self.inner.list_active().await
    }
    async fn list_versions(&self, name: &str) -> Result<Vec<StationSpec>, StationError> {
        self.inner.list_versions(name).await
    }
    async fn create_draft(
        &self,
        spec: StationSpec,
        actor: &ActorId,
        now: DateTime<Utc>,
    ) -> Result<StationSpec, StationError> {
        self.inner.create_draft(spec, actor, now).await
    }
    async fn publish(
        &self,
        name: &str,
        actor: &ActorId,
        now: DateTime<Utc>,
    ) -> Result<StationSpec, StationError> {
        self.inner.publish(name, actor, now).await
    }
    async fn retire(
        &self,
        name: &str,
        actor: &ActorId,
        now: DateTime<Utc>,
    ) -> Result<(), StationError> {
        self.inner.retire(name, actor, now).await
    }
    async fn publish_declared(
        &self,
        spec: StationSpec,
        actor: &ActorId,
        now: DateTime<Utc>,
    ) -> Result<StationSpec, StationError> {
        let written = self.inner.publish_declared(spec, actor, now).await;
        self.look().await;
        written
    }
    async fn publish_declared_judged(
        &self,
        spec: StationSpec,
        actor: &ActorId,
        now: DateTime<Utc>,
        judge: &TreeJudge<'_>,
    ) -> Result<StationSpec, StationError> {
        let written = self
            .inner
            .publish_declared_judged(spec, actor, now, judge)
            .await;
        self.look().await;
        written
    }
    async fn publish_linked_pair_judged(
        &self,
        changes: [LinkedStationVersion; 2],
        actor: &ActorId,
        now: DateTime<Utc>,
        judge: &TreeJudge<'_>,
    ) -> Result<[StationSpec; 2], StationError> {
        let written = self
            .inner
            .publish_linked_pair_judged(changes, actor, now, judge)
            .await;
        self.look().await;
        written
    }
}

/// The move and the way back. Every tree a reader could see holds its
/// books, and gives a build or review run the same hosts and the same
/// room as before the move: w-2 is never one of them.
#[tokio::test]
async fn no_committed_tree_lends_the_checks_share_to_a_worker() {
    let pools = pools();
    let room = worker_room(&standing(), &pools);
    // Controls: the reader finds both build hosts, and it does see the
    // exposure when a tree has one — Engineering's new row beside the old
    // checks row is the tree this car removes.
    let hosts: Vec<&str> = room
        .keys()
        .filter(|(station, _)| station == "build")
        .map(|(_, pool)| pool.as_str())
        .collect();
    assert_eq!(hosts, ["host:w-1", "host:w-4"], "{room:?}");
    let mut between = moved(2);
    between.retain(|s| s.name != "checks");
    between.push(row(&standing(), "checks").clone());
    assert_eq!(
        worker_room(&between, &pools)
            .get(&("build".to_string(), "host:w-2".to_string()))
            .map(String::as_str),
        Some("3"),
        "the tree between the two rows lends w-2 to a builder"
    );

    let registry = Watched::over(&standing()).await;
    let mut back = standing();
    for s in &mut back {
        if s.name == "engineering" || s.name == "checks" {
            s.version = 3;
        }
    }
    for (after, secs) in [(moved(2), 60), (back, 120)] {
        assert_eq!(validate_station_tree(&after, &pools), Vec::<String>::new());
        registry.seen.lock().unwrap().clear();
        seed_stations(&registry, &after, &pools, &actor(), at(secs), false)
            .await
            .expect("the move publishes");
        let seen = registry.seen.lock().unwrap().clone();
        assert!(!seen.is_empty(), "the seed wrote");
        for rows in &seen {
            assert_eq!(validate_station_tree(rows, &pools), Vec::<String>::new());
            assert_eq!(worker_room(rows, &pools), room, "{:?}", versions(rows));
        }
        assert_eq!(versions(&registry.live().await), versions(&after));
    }
}

/// A seed run again after the move writes nothing, and one that finds
/// Engineering's row already published (by a seed older than this one)
/// finishes with the checks row alone.
#[tokio::test]
async fn a_second_seed_is_silent_and_a_half_made_move_is_finished() {
    let pools = pools();
    let registry = Watched::over(&standing()).await;
    registry
        .inner
        .publish_declared(row(&moved(2), "engineering").clone(), &actor(), at(30))
        .await
        .expect("the parent's row lands alone");
    let report = seed_stations(&registry, &moved(2), &pools, &actor(), at(60), false)
        .await
        .expect("the rest of the move publishes");
    assert_eq!(
        report.count(|o| matches!(o, SeedOutcome::Published { .. })),
        1,
        "{report}"
    );
    assert_eq!(versions(&registry.live().await), (2, 2));
    let written = registry.inner.recorded_events().len();
    let again = seed_stations(&registry, &moved(2), &pools, &actor(), at(90), false)
        .await
        .expect("a second seed is no failure");
    assert_eq!(
        again.count(|o| matches!(o, SeedOutcome::Published { .. })),
        0
    );
    assert_eq!(registry.inner.recorded_events().len(), written);
}

/// The pair is judged against the live pools, and answers only for what it
/// adds: w-2 with 2 vCPU refuses it, and so does a registry that answers
/// no pools; a fault another row already has does not.
#[tokio::test]
async fn the_pair_is_judged_against_the_live_pools_for_what_it_adds() {
    let mut small = pools();
    for p in &mut small {
        if p.name == "host:w-2" {
            p.capacity = PoolCapacity::Configured {
                amount: Quantity::from(2),
            };
        }
    }
    for (pools, why) in [
        (small, "more than its capacity"),
        (Vec::new(), "no active pool"),
    ] {
        let registry = Watched::over(&standing()).await;
        let written = registry.inner.recorded_events().len();
        let err = seed_stations(&registry, &moved(2), &pools, &actor(), at(60), false)
            .await
            .expect_err("the pools refuse the pair")
            .to_string();
        assert!(err.contains("host:w-2"), "{why}: {err}");
        assert!(
            err.contains("engineering@v2 and checks@v2")
                || err.contains("checks@v2 and engineering@v2"),
            "the refusal names both rows: {err}"
        );
        assert_eq!(versions(&registry.live().await), (1, 1), "{err}");
        assert_eq!(registry.inner.recorded_events().len(), written, "{err}");
    }

    let registry = Watched::over(&standing()).await;
    let mut faulty = row(&standing(), "finance").clone();
    faulty.version += 1;
    faulty
        .allocation
        .insert("pool-nobody-declares".into(), Quantity::from(1));
    registry
        .inner
        .publish_declared(faulty, &actor(), at(30))
        .await
        .expect("the fault stands before the seed");
    let mut after = moved(2);
    after.retain(|s| s.name != "finance");
    seed_stations(&registry, &after, &pools(), &actor(), at(60), false)
        .await
        .expect("a fault already standing is not the pair's");
    assert_eq!(versions(&registry.live().await), (2, 2));
}

/// The port writes two rows. A move that hands Engineering's new share to
/// two children, or whose parent changes its own parent, has no write that
/// keeps every share, so it is refused before anything is written.
#[tokio::test]
async fn a_move_of_more_than_a_pair_is_refused_before_any_write() {
    let pools = pools();
    let mut shared = moved(2);
    let gates = shared
        .iter_mut()
        .find(|s| s.name == "gates")
        .expect("gates");
    gates.version += 1;
    gates
        .allocation
        .insert("host:w-2".into(), Quantity::from(1));
    for (name, held) in [("engineering", 3), ("checks", 2)] {
        let s = shared.iter_mut().find(|s| s.name == name).expect(name);
        s.allocation.insert("host:w-2".into(), Quantity::from(held));
    }
    let operations = row(&shared, "operations").id.clone();
    let mut reparented = moved(2);
    // Operations holds its own shares and every one Engineering brings,
    // read off the row: a pool Engineering reserves later (its account
    // pools since v13, backlog e97cb864) is no line to add here.
    let brought = row(&reparented, "engineering").allocation.clone();
    for s in &mut reparented {
        if s.name == "engineering" {
            s.parent = operations.clone();
        }
        if s.name == "operations" {
            s.version += 1;
            for (pool, share) in &brought {
                let own = match s.allocation.get(pool) {
                    Some(own) => own.amount().unwrap(),
                    None => Amount::zero(),
                };
                let held = own.checked_add(&share.amount().unwrap()).unwrap();
                s.allocation
                    .insert(pool.clone(), Quantity::parse(&held.to_string()).unwrap());
            }
        }
    }
    for (after, names) in [
        (shared, vec!["engineering@v2", "checks@v2", "gates@v"]),
        (reparented, vec!["engineering@v2", "checks@v2"]),
    ] {
        assert_eq!(validate_station_tree(&after, &pools), Vec::<String>::new());
        for dry_run in [true, false] {
            let registry = Watched::over(&standing()).await;
            let err = seed_stations(&registry, &after, &pools, &actor(), at(60), dry_run)
                .await
                .expect_err("no pair carries it")
                .to_string();
            for name in &names {
                assert!(err.contains(name), "the refusal names {name}: {err}");
            }
            assert!(registry.seen.lock().unwrap().is_empty(), "{err}");
            assert_eq!(versions(&registry.live().await), (1, 1));
        }
    }
}

async fn outbox(db: &TestDb) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM event_outbox")
        .fetch_one(&db.pool)
        .await
        .expect("count the outbox")
}

/// On the real adapter: a failure on the second row leaves neither row and
/// no event, the retry publishes both, and while the second row is being
/// written a reader on another connection still finds the room it found
/// before.
#[tokio::test(flavor = "multi_thread")]
async fn postgres_publishes_both_rows_or_neither_and_hides_the_write_until_it_commits() {
    let db = TestDb::new().await;
    let pools = pools();
    let registry = PgStations::new(db.pool.clone());
    sqlx::query("DELETE FROM stations")
        .execute(&db.pool)
        .await
        .expect("empty the stations table");
    seed_stations(&registry, &standing(), &pools, &actor(), at(0), false)
        .await
        .expect("the standing rows publish");
    let room = worker_room(&standing(), &pools);
    let before = outbox(&db).await;

    sqlx::raw_sql(
        "CREATE FUNCTION fail_checks() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           RAISE EXCEPTION 'injected checks write failure';
         END
         $$;
         CREATE TRIGGER fail_checks BEFORE INSERT ON stations
         FOR EACH ROW WHEN (NEW.name = 'checks') EXECUTE FUNCTION fail_checks()",
    )
    .execute(&db.pool)
    .await
    .expect("inject the failure");
    let err = seed_stations(&registry, &moved(2), &pools, &actor(), at(60), false)
        .await
        .expect_err("the second row fails")
        .to_string();
    assert!(err.contains("injected checks write failure"), "{err}");
    let live = registry.list_active().await.expect("the live rows");
    assert_eq!(versions(&live), (1, 1), "{err}");
    assert_eq!(worker_room(&live, &pools), room);
    assert_eq!(outbox(&db).await, before);

    // The retry, held at its second row by an advisory lock.
    sqlx::raw_sql(
        "DROP TRIGGER fail_checks ON stations;
         CREATE FUNCTION pause_checks() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           PERFORM pg_advisory_xact_lock(58, 2187);
           RETURN NEW;
         END
         $$;
         CREATE TRIGGER pause_checks BEFORE INSERT ON stations
         FOR EACH ROW WHEN (NEW.name = 'checks') EXECUTE FUNCTION pause_checks()",
    )
    .execute(&db.pool)
    .await
    .expect("replace the failure with a pause");
    let mut pause = db.pool.begin().await.expect("the pause");
    sqlx::query("SELECT pg_advisory_xact_lock(58, 2187)")
        .execute(&mut *pause)
        .await
        .expect("take the pause");
    let seed = tokio::spawn({
        let (pool, pools) = (db.pool.clone(), pools.clone());
        async move {
            seed_stations(
                &PgStations::new(pool),
                &moved(2),
                &pools,
                &actor(),
                at(90),
                false,
            )
            .await
        }
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_locks
             WHERE database = (SELECT oid FROM pg_database WHERE datname = current_database())
               AND locktype = 'advisory' AND classid = 58 AND objid = 2187 AND NOT granted)",
        )
        .fetch_one(&db.pool)
        .await
        .expect("read the lock waiters");
        if waiting {
            break;
        }
        assert!(
            !seed.is_finished() && std::time::Instant::now() < deadline,
            "the seed reaches its second row"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let during = registry.list_active().await.expect("the live rows");
    pause.rollback().await.expect("release the pause");
    assert_eq!(versions(&during), (1, 1));
    assert_eq!(worker_room(&during, &pools), room);
    seed.await
        .expect("the seed runs")
        .expect("the retry publishes");
    let live = registry.list_active().await.expect("the live rows");
    assert_eq!(versions(&live), (2, 2));
    assert_eq!(worker_room(&live, &pools), room);
    assert_eq!(outbox(&db).await, before + 2, "one event for each row");

    seed_stations(&registry, &moved(2), &pools, &actor(), at(120), false)
        .await
        .expect("a seed of the rows already live");
    assert_eq!(outbox(&db).await, before + 2);
}
