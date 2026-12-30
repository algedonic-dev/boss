//! One pass of a pool runner over the served record, and the loop that
//! makes them (item 5f7fd06c, part of 2ae53ee2; design 59d3cd97). The
//! runner ([`crate::build_pool_runner`]) decides through seams; its
//! journal and its launcher are filled by files, and nothing filled the
//! two that read the record: what the pool and the feed say now, and what
//! the station answered for an outstanding pull.
//!
//! EACH READ IS MADE WHEN THE RUNNER ASKS FOR IT, never in one snapshot
//! taken before. The runner asks for the feed after it has loaded its
//! journal, and for the ledger after the run whose end it confirms, and
//! those orders are what keep one place from being taken twice. Both
//! adapters are made fresh for each pass, so no answer outlives it.
//!
//! [`drive`] reads the row's switch again before every pass, so a row
//! switched off in the checkout stops a runner that is already going. It
//! starts no process, names no directory and records no account limit:
//! its caller does ([`crate::build_pool_run`]).

use std::cell::RefCell;
use std::ops::ControlFlow;
use std::path::Path;
use std::time::{Duration, Instant};

use chrono::{DateTime, TimeDelta, Utc};
use serde_json::Value;
use uuid::Uuid;

use crate::build_pool_observe::{self, Reads};
use crate::build_pool_pause::Pause;
use crate::build_pool_plan::PoolIdentity;
use crate::build_pool_runner::{
    Answer, JournalStore, Launch, NotOn, Observe, ObservedPool, Runner, RunnerRow, Settle, Tick,
};
use crate::build_pool_settle::{Judged, Served, ServedSettle};
use crate::station_feed::FeedReading;

/// Open work-sessions asked for at a time.
const PAGE: usize = 100;

/// The served record, as the runner's own account reads it.
pub trait Doors {
    /// What `GET path` answered, or why it could not be asked.
    fn get(&self, path: &str) -> Result<Served, String>;
    fn now(&self) -> DateTime<Utc>;
}

/// What one pass did, and why each read it could not use was not used.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Pass {
    pub tick: Tick,
    pub unread: Vec<String>,
}

/// Why [`drive`] stopped.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Stopped {
    /// The row is off, gone or unreadable in the checkout.
    NotOn(NotOn),
    /// The row names another account, agent, CLI or login home than the
    /// one this runner, its journal and its ledger were opened for.
    RowChanged,
    /// The caller asked.
    Asked,
}

/// One pass of `runner` over `doors`.
pub fn pass(
    runner: &mut Runner,
    doors: &impl Doors,
    store: &mut impl JournalStore,
    launch: &mut impl Launch,
) -> Pass {
    let row = runner.row().clone();
    // Made before the tick, so its start bounds every read it makes.
    let mut settle = DoorSettle {
        doors,
        pass: ServedSettle::default(),
    };
    let mut observe = DoorObserve::new(doors, &row);
    let tick = runner.tick(&mut observe, store, &mut settle, launch);
    Pass {
        tick,
        unread: observe.unread.into_inner(),
    }
}

/// Make passes until the row in `root` is no longer this runner's to run,
/// or `after` breaks. `after` is given each pass and the wait owed before
/// the next, and does the waiting.
pub fn drive(
    root: &Path,
    runner: &mut Runner,
    doors: &impl Doors,
    store: &mut impl JournalStore,
    launch: &mut impl Launch,
    pause: Pause,
    mut after: impl FnMut(&Pass, Duration) -> ControlFlow<()>,
) -> Stopped {
    let mut last = None;
    loop {
        match Runner::from_checkout(root, &runner.row().pool) {
            Err(why) => return Stopped::NotOn(why),
            Ok(now) if now.row() != runner.row() => return Stopped::RowChanged,
            Ok(_) => {}
        }
        let done = pass(runner, doors, store, launch);
        let wait = pause.after(&done.tick, last);
        last = Some(wait);
        if after(&done, wait).is_break() {
            return Stopped::Asked;
        }
    }
}

struct DoorSettle<'d, D> {
    doors: &'d D,
    pass: ServedSettle,
}

impl<D: Doors> Settle for DoorSettle<'_, D> {
    fn receipt<'a>(
        &mut self,
        owner: PoolIdentity<'a>,
        attempt: u64,
        request: Uuid,
        end_observed_at: Option<Instant>,
    ) -> Answer<'a> {
        // Each path is asked once: its answer, or why it had none, is kept.
        while let Judged::Read(path) = self.pass.judge(owner, attempt, request) {
            let answer = self.doors.get(&path);
            self.pass.record(path, answer);
        }
        self.pass.receipt(owner, attempt, request, end_observed_at)
    }
}

struct DoorObserve<'d, D> {
    doors: &'d D,
    row: &'d RunnerRow,
    /// Read once and used by more than one question of the same pass.
    capacity: Option<Result<Value, String>>,
    agents: Option<Result<Value, String>>,
    stations: Option<Result<Value, String>>,
    unread: RefCell<Vec<String>>,
}

impl<'d, D: Doors> DoorObserve<'d, D> {
    fn new(doors: &'d D, row: &'d RunnerRow) -> Self {
        Self {
            doors,
            row,
            capacity: None,
            agents: None,
            stations: None,
            unread: RefCell::default(),
        }
    }

    fn capacity(&mut self) -> Result<Value, String> {
        let doors = self.doors;
        self.capacity
            .get_or_insert_with(|| json(doors, "/api/claims/capacity"))
            .clone()
    }

    fn agents(&mut self) -> Result<Value, String> {
        let doors = self.doors;
        self.agents
            .get_or_insert_with(|| {
                let agents = json(doors, "/api/agents")?;
                let listed = agents["data"].as_array().map_or(0, Vec::len);
                if agents["total"].as_u64() != Some(listed as u64) {
                    return Err(format!(
                        "/api/agents listed {listed} agents of a total it did not match"
                    ));
                }
                Ok(agents)
            })
            .clone()
    }

    fn stations(&mut self) -> Result<Value, String> {
        let doors = self.doors;
        self.stations
            .get_or_insert_with(|| json(doors, "/api/stations"))
            .clone()
    }

    fn seen_pool(&mut self) -> Result<ObservedPool, String> {
        let (capacity, agents) = (self.capacity()?, self.agents()?);
        let sessions = open_sessions(self.doors)?;
        build_pool_observe::observe_pool(
            self.row,
            &Reads {
                capacity: &capacity,
                agents: &agents,
                sessions: &sessions,
                load: &Value::Null,
                stations: &Value::Null,
                now: self.doors.now(),
            },
        )
    }

    fn reserved(&mut self) -> Result<usize, String> {
        let (capacity, agents, stations) = (self.capacity()?, self.agents()?, self.stations()?);
        build_pool_observe::reserved(
            self.row,
            &Reads {
                capacity: &capacity,
                agents: &agents,
                sessions: &[],
                load: &Value::Null,
                stations: &stations,
                now: self.doors.now(),
            },
        )
    }

    /// `read`, with why it cannot be used kept for the pass's report.
    fn said<T>(&self, what: &str, read: Result<T, String>) -> Option<T> {
        read.map_err(|why| self.unread.borrow_mut().push(format!("{what}: {why}")))
            .ok()
    }
}

impl<D: Doors> Observe for DoorObserve<'_, D> {
    fn pool(&mut self) -> Option<ObservedPool> {
        let read = self.seen_pool();
        self.said("the pool", read)
    }

    /// Never kept: every question is a new read.
    fn feed(&mut self) -> Option<FeedReading> {
        let read = json(self.doors, "/api/stations/load")
            .and_then(|load| build_pool_observe::build_feed(&load));
        self.said("the feed", read)
    }

    fn reserved_robots(&mut self) -> Option<usize> {
        let read = self.reserved();
        self.said("the build station's reservation", read)
    }

    fn resend_interval(&mut self) -> Result<TimeDelta, String> {
        build_pool_observe::resend_interval(&self.stations()?)
    }

    fn now(&mut self) -> DateTime<Utc> {
        self.doors.now()
    }
}

fn json(doors: &impl Doors, path: &str) -> Result<Value, String> {
    let served = doors
        .get(path)
        .map_err(|why| format!("{path} could not be read: {why}"))?;
    if served.status != 200 {
        return Err(format!(
            "{path} answered {}: {}",
            served.status, served.body
        ));
    }
    serde_json::from_str(&served.body).map_err(|error| format!("{path} served no JSON: {error}"))
}

/// Every open work-session. A list whose total moves while it is read, or
/// that serves a session twice, may have left one out, and the one left
/// out may be the account's rest.
pub(crate) fn open_sessions(doors: &impl Doors) -> Result<Vec<Value>, String> {
    let mut rows: Vec<Value> = Vec::new();
    let mut total = None;
    loop {
        let path = format!(
            "/api/jobs?kind=work-session&status=open&limit={PAGE}&offset={}",
            rows.len()
        );
        let page = json(doors, &path)?;
        let says = page["total"]
            .as_u64()
            .ok_or_else(|| format!("{path} says no total"))?;
        if *total.get_or_insert(says) != says {
            return Err("the open work-sessions changed while they were read".into());
        }
        let listed = page["data"]
            .as_array()
            .ok_or_else(|| format!("{path} lists no sessions"))?;
        for session in listed {
            if session["id"].is_null() || rows.iter().any(|seen| seen["id"] == session["id"]) {
                return Err(format!("{path} serves a session twice or with no id"));
            }
            rows.push(session.clone());
        }
        if rows.len() as u64 == says {
            return Ok(rows);
        }
        if listed.is_empty() || rows.len() as u64 > says {
            return Err(format!(
                "{} open work-sessions were served of a total of {says}",
                rows.len()
            ));
        }
    }
}

#[cfg(test)]
#[path = "build_pool_pass_tests.rs"]
mod tests;
