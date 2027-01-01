//! The pool runner beside an agent's own account pool (item 2ae53ee2,
//! evidence_20261216T0000Z): ticks over the bodies the doors serve, with
//! an `account:` row that is there, full, unreadable, or comes and goes
//! while a pull is outstanding. The launcher records and starts nothing.

use boss_jobs::build_pool_observe::{Reads, build_feed, observe_pool, reserved};
use boss_jobs::build_pool_plan::Hold;
use boss_jobs::build_pool_runner::{
    Launch, Observe, ObservedPool, RUNNERS_FILE, RobotCommand, RobotExit, Runner, RunnerRow, Tick,
};
use boss_jobs::build_pool_settle::{Served, ServedSettle};
use boss_jobs::build_pool_store::FileJournalStore;
use boss_jobs::station_feed::FeedReading;
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

const AGENT: &str = "agent-codex";
const LOGIN: &str = "codex@example.invalid";
const CLASS: &str = "robots:sol";
const ACCOUNT: &str = "account:openai:codex-1";
const INSTANCE: &str = "https://jobs.example.invalid";
const NOW: &str = "2026-12-16T06:00:00Z";

fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

/// What the doors answer now. A run is charged in the pool `charged`
/// names, or has handed its building off when `ended`.
struct World {
    /// The account row, `None` when no row names the agent.
    account: Option<Value>,
    charged: Option<&'static str>,
    ended: bool,
    class_capacity: &'static str,
}

fn pool(name: &str, amount: &str, held: usize, draws: &[&str]) -> Value {
    json!({"pool_key": name, "held": held.to_string(), "unavailable": null, "pool": {
        "name": name, "version": 1, "status": "active", "unit": "slot", "kind": "flow",
        "shape": "capacity", "capacity": {"state": "configured", "amount": amount},
        "draws": draws, "created_at": NOW}})
}

impl World {
    fn new(account: Option<Value>) -> Self {
        Self {
            account,
            charged: None,
            ended: false,
            class_capacity: "8",
        }
    }

    fn capacity(&self) -> Value {
        let on_class = usize::from(self.charged == Some(CLASS));
        let mut pools = vec![pool(CLASS, self.class_capacity, on_class, &[])];
        pools.extend(self.account.clone());
        let claims: Vec<Value> = self
            .charged
            .iter()
            .map(|pool| {
                json!({"run": id(4), "claim": {"job_id": id(4), "step_id": id(5),
                    "allocations": [{"pool": pool, "amount": "1"}]}})
            })
            .collect();
        json!({"basis": "current-reservation-ledger", "complete": true,
            "read_finished_at": NOW, "total_claims": claims.len(), "claims": claims,
            "total_pools": pools.len(), "pools": pools})
    }

    fn agents(&self) -> Value {
        json!({"total": 1, "data": [{"id": AGENT, "aliases": [LOGIN], "model_class": "sol"}]})
    }

    fn load(&self) -> Value {
        let runs: Vec<Value> = self
            .charged
            .iter()
            .map(|_| json!({"run": id(4), "station": "build"}))
            .collect();
        json!({"data": [{"station": "gates", "feed": {
            "limit": 6, "count": runs.len(), "room": 6 - runs.len(), "may_start": true,
            "fed_by": ["build"], "runs": runs, "depth": 0, "depth_read": "fixture",
            "unread": [], "read_at": NOW}}]})
    }

    /// Build reserves two robots in each pool.
    fn stations(&self) -> Value {
        json!({"total": 1, "data": [{"name": "build", "status": "active",
            "allocation": {(CLASS): "2", (ACCOUNT): "2"}}]})
    }

    /// The doors' answers for `request`, whose claim run 4 holds; or none
    /// selected when the station never saw it.
    fn settle(&self, request: Uuid, selected: bool) -> ServedSettle {
        let claimed = json!({"id": id(3), "job_id": id(2), "status": "active",
            "assignee_id": AGENT});
        let original = json!({"version": 2, "event_id": id(9), "request_id": request,
            "actor": AGENT, "station": {"name": "build"},
            "selected": {"job_id": id(2), "step_id": id(3)}, "claimed_step": claimed,
            "selected_at": NOW});
        let (run, building) = (id(4), id(5));
        let building_status = if self.ended { "completed" } else { "active" };
        let mut settle = ServedSettle::default();
        let mut put = |path: String, status: u16, body: Value| {
            let body = body.to_string();
            settle.record(path, Ok(Served { status, body }));
        };
        let door = format!("/api/stations/claims/{request}");
        if !selected {
            put(door, 404, json!({"request_id": request, "receipt": null}));
            return settle;
        }
        put(door, 200, original.clone());
        put(
            format!("/api/jobs/{}", id(2)),
            200,
            json!({"id": id(2), "steps": [{"id": id(3), "metadata": {"agent_run": run}}]}),
        );
        put(
            format!("/api/jobs/{run}"),
            200,
            json!({"id": run, "kind": "agent-run", "status": "open", "metadata": {
                "packet": id(2), "agent": LOGIN, "claim_receipt": claimed,
                "selected_by": {"next": {"receipt_json": original.to_string()}}},
                "steps": [{"id": building, "spec_slug": "building", "status": building_status}]}),
        );
        put("/api/agents".into(), 200, self.agents());
        put("/api/claims/capacity".into(), 200, self.capacity());
        put("/api/stations/load".into(), 200, self.load());
        settle
    }
}

/// The record read as a tick loop reads it.
struct Seen<'w> {
    world: &'w World,
    row: RunnerRow,
}

fn now() -> DateTime<Utc> {
    NOW.parse().unwrap()
}

impl Seen<'_> {
    fn read<T>(&self, of: impl Fn(&RunnerRow, &Reads<'_>) -> Result<T, String>) -> Option<T> {
        let world = self.world;
        let reads = Reads {
            capacity: &world.capacity(),
            agents: &world.agents(),
            sessions: &[json!({"id": id(8), "metadata": {"actor": AGENT,
                "factory_turn": {"phase": "end", "outcome": "clean"}}})],
            load: &world.load(),
            stations: &world.stations(),
            now: now(),
        };
        of(&self.row, &reads).ok()
    }
}

impl Observe for Seen<'_> {
    fn pool(&mut self) -> Option<ObservedPool> {
        self.read(observe_pool)
    }
    fn feed(&mut self) -> Option<FeedReading> {
        self.read(|_, reads| build_feed(reads.load))
    }
    fn reserved_robots(&mut self) -> Option<usize> {
        self.read(reserved)
    }
    fn resend_interval(&mut self) -> Result<TimeDelta, String> {
        boss_jobs::build_pool_observe::resend_interval(&self.world.stations())
    }
    fn now(&mut self) -> DateTime<Utc> {
        now()
    }
}

#[derive(Default)]
struct Started(Vec<RobotCommand>);

impl Launch for Started {
    fn launch(&mut self, robot: &RobotCommand) -> Result<(), String> {
        self.0.push(robot.clone());
        Ok(())
    }
    fn exited(&mut self) -> Vec<RobotExit> {
        Vec::new()
    }
    fn running(&mut self, _: u64) -> bool {
        false
    }
    fn seen_running(&mut self, _: u64) -> Result<bool, String> {
        Ok(false)
    }
    fn holds_starts(&mut self) -> Result<bool, String> {
        Ok(!self.0.is_empty())
    }
}

/// One runner, its journal on disk and the robots it was asked for.
struct Bench {
    dir: tempfile::TempDir,
    runner: Runner,
    started: Started,
}

impl Bench {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(RUNNERS_FILE);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let line = format!("{CLASS} {LOGIN} {AGENT} codex /fixture/home on\n");
        std::fs::write(file, line).unwrap();
        boss_testing::git::land_on_main(dir.path());
        FileJournalStore::create(dir.path(), INSTANCE).unwrap();
        let runner = Runner::from_checkout_of(dir.path(), dir.path(), CLASS).unwrap();
        Self {
            dir,
            runner,
            started: Started::default(),
        }
    }

    fn tick(&mut self, world: &World, selected: bool) -> Tick {
        let row = self.runner.row().clone();
        let mut settle = match self.started.0.last() {
            Some(robot) => world.settle(robot.request, selected),
            None => ServedSettle::default(),
        };
        let mut store = FileJournalStore::new(self.dir.path(), INSTANCE, row.identity());
        let mut seen = Seen { world, row };
        self.runner
            .tick(&mut seen, &mut store, &mut settle, &mut self.started)
    }

    /// A pull outstanding, started while `world` was the record.
    fn pending(world: &World) -> Self {
        let mut bench = Self::new();
        let tick = bench.tick(world, true);
        assert!(matches!(tick, Tick::Started { .. }), "{tick:?}");
        bench
    }
}

fn own(amount: &str, held: usize) -> Option<Value> {
    Some(pool(ACCOUNT, amount, held, &[AGENT]))
}

#[test]
fn a_runner_starts_on_the_room_of_the_pool_its_agent_draws() {
    // No row: the class pool's room, as before.
    Bench::pending(&World::new(None));
    let mut full = World::new(None);
    full.class_capacity = "0";
    assert_eq!(
        Bench::new().tick(&full, true),
        Tick::Held(Hold::AccountFull)
    );
    // A row: its own room, whatever the class pool holds.
    full.account = own("3", 1);
    Bench::pending(&full);
    let account_full = World::new(own("3", 3));
    assert_eq!(
        Bench::new().tick(&account_full, true),
        Tick::Held(Hold::AccountFull)
    );
}

#[test]
fn a_row_that_is_ambiguous_or_unreadable_starts_nothing() {
    let mut unreadable = own("3", 0);
    unreadable.as_mut().unwrap()["pool"] = Value::Null;
    let mut shared = own("3", 0);
    shared.as_mut().unwrap()["pool"]["draws"] = json!([AGENT, "agent-claude"]);
    for account in [unreadable, shared] {
        let mut bench = Bench::new();
        let world = World::new(account);
        assert_eq!(bench.tick(&world, true), Tick::ReservationUnread);
        assert!(bench.started.0.is_empty());
        // Nor is a pull the station never received sent again.
        let mut bench = Bench::pending(&World::new(None));
        assert_eq!(bench.tick(&world, false), Tick::Held(Hold::AccountUnread));
        assert_eq!(bench.started.0.len(), 1);
    }
}

/// The claim met the row first: its slot is the account's, and the next
/// pull is judged on that pool.
#[test]
fn a_row_that_appears_before_the_claim_accounts_it_there() {
    let mut bench = Bench::pending(&World::new(None));
    let mut world = World::new(own("1", 1));
    world.charged = Some(ACCOUNT);
    let tick = bench.tick(&world, true);
    assert!(matches!(tick, Tick::Settled { .. }), "{tick:?}");
    assert_eq!(bench.tick(&world, true), Tick::Held(Hold::AccountFull));
    assert_eq!(bench.started.0.len(), 1);
}

/// The claim drew one pool and the agent now draws the other, whose count
/// does not show it: the pull stands until that run's building ends.
#[test]
fn a_claim_in_the_pool_the_agent_left_holds_the_pull_until_it_ends() {
    // The row a retired pool leaves behind while a claim is still on it.
    let mut retired = pool(ACCOUNT, "3", 1, &[]);
    retired["pool"] = Value::Null;
    for (before, during, charged, after) in [
        (None, own("3", 0), CLASS, own("3", 0)),
        (own("3", 0), Some(retired), ACCOUNT, None),
    ] {
        let mut bench = Bench::pending(&World::new(before));
        let mut world = World::new(during);
        world.charged = Some(charged);
        for _ in 0..2 {
            let tick = bench.tick(&world, true);
            assert!(
                matches!(tick, Tick::Unsettled { .. }),
                "{charged}: {tick:?}"
            );
        }
        assert_eq!(bench.started.0.len(), 1, "{charged}");
        let mut world = World::new(after);
        world.ended = true;
        let tick = bench.tick(&world, true);
        assert!(matches!(tick, Tick::Settled { .. }), "{charged}: {tick:?}");
        let tick = bench.tick(&world, true);
        assert!(matches!(tick, Tick::Started { .. }), "{charged}: {tick:?}");
    }
}
