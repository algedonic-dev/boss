//! What the record says now, read for the pool runner (item 2ae53ee2,
//! the launch door; design 59d3cd97 D2-D4). The runner
//! ([`crate::build_pool_runner`]) landed deciding only, through an
//! [`Observe`](crate::build_pool_runner::Observe) seam nothing filled, so
//! nobody could read what a switched-on runner would do: on 2026-12-11
//! at 14:53Z 2 of 14 robot slots were building while the yard read "a
//! builder may start", and no reader said whether the runner would have
//! started one. These are that seam's readers, over bodies three served
//! doors already answer, and [`plan`] is one tick's decision on them:
//!
//! - the pool: `GET /api/claims/capacity`, which pool the row's agent
//!   draws now, its class's or its own account's
//!   ([`crate::build_pool_draw`]), and the claim ledger's own room there
//!   (the capacity configured on the pool row, `held` by its claims);
//! - the owner: `GET /api/agents`, the registry naming the row's agent,
//!   the row's account among its aliases, and the pool its model class's;
//! - the account: each open work-session's `factory_turn` end beat, the
//!   seat-rest record 59d3cd97 D3 names (a turn that failed, with the
//!   reset its CLI reported; infra/dev/factory-loop.sh `heartbeat`);
//! - the feed: `GET /api/stations/load`, the one constraint whose feed
//!   names `build` in `fed_by`;
//! - the target: `GET /api/stations`, the robots the build station's live
//!   row reserves in the pool the agent draws ([`crate::build_pool_reservation`],
//!   item b261d5c1), the runner's `max_workers`.
//!
//! No number here is this module's: capacity, held, limit, room and the
//! reservation are the record's. A read that cannot be used is an `Err`
//! naming why, which [`plan`] hands `decide` as an unread observation,
//! never as a pool with room; an unread reservation is no target, so no
//! decision ([`crate::build_pool_runner::Tick::ReservationUnread`]).

use chrono::{DateTime, TimeDelta, Utc};
use serde_json::Value;

use crate::build_pool_draw::drawn_pool;
use crate::build_pool_limit;
use crate::build_pool_plan::{Decision, Pool, PoolIdentity, PreviousPull, decide};
use crate::build_pool_reservation::{active_station, reserved_robots};
use crate::build_pool_runner::{ObservedPool, RunnerRow};
use crate::role_standby::Availability;
use crate::station_feed::FeedReading;

/// The station a robot pulls at ([`crate::build_pool_runner::Runner::robot`]).
pub const STATION: &str = "build";

/// The bodies one pass reads, each as its door answered it.
#[derive(Clone, Copy, Debug)]
pub struct Reads<'a> {
    /// `GET /api/claims/capacity`.
    pub capacity: &'a Value,
    /// `GET /api/agents`.
    pub agents: &'a Value,
    /// Every open work-session, paged whole by the caller.
    pub sessions: &'a [Value],
    /// `GET /api/stations/load`.
    pub load: &'a Value,
    /// `GET /api/stations`.
    pub stations: &'a Value,
    pub now: DateTime<Utc>,
}

/// One row's tick, judged on [`Reads`] with no pull outstanding.
#[derive(Clone, Debug)]
pub struct Plan {
    pub pool: Result<ObservedPool, String>,
    pub feed: Result<FeedReading, String>,
    /// The pool the row's agent draws now ([`drawn_pool`]).
    pub draws: Result<String, String>,
    /// The robots the build station reserves in that pool.
    pub reserved: Result<usize, String>,
    /// `None` when the reservation is unread: the runner has no target
    /// and decides nothing ([`crate::build_pool_runner::Tick::ReservationUnread`]).
    pub decision: Option<Decision>,
}

/// What one tick of `row`'s runner, switched on, would decide on `reads`:
/// the landed policy ([`decide`]) with the build station's reservation in
/// the pool the agent draws as its bound and [`PreviousPull::Reconciled`], because
/// no runner has run and so no pull of one is outstanding. It starts,
/// reserves and writes nothing.
pub fn plan(row: &RunnerRow, reads: &Reads<'_>) -> Plan {
    let pool = observe_pool(row, reads);
    let feed = build_feed(reads.load);
    let reserved = reserved(row, reads);
    let seen = pool.as_ref().ok().map(|seen| Pool {
        owner: PoolIdentity {
            account: &seen.account,
            agent: &seen.agent,
            pool: &seen.pool,
        },
        capacity: seen.capacity,
        occupied: seen.occupied,
        availability: seen.availability,
    });
    let decision = reserved.as_ref().ok().map(|&max_workers| {
        decide(
            row.identity(),
            max_workers,
            seen.as_ref(),
            feed.as_ref().ok(),
            PreviousPull::Reconciled,
            reads.now,
        )
    });
    Plan {
        pool,
        feed,
        draws: drawn_pool(reads.agents, reads.capacity, &row.agent),
        reserved,
        decision,
    }
}

/// The most robots the row's runner keeps: what the build station
/// reserves in the pool its agent draws. A pool that cannot be told is an
/// unread reservation, never the class pool's.
pub fn reserved(row: &RunnerRow, reads: &Reads<'_>) -> Result<usize, String> {
    let pool = drawn_pool(reads.agents, reads.capacity, &row.agent)?;
    reserved_robots(reads.stations, STATION, &pool)
}

/// The build station's live Empty recheck interval also spaces sends
/// of an outstanding request. An unread or undeclared interval holds.
pub fn resend_interval(stations: &Value) -> Result<TimeDelta, String> {
    active_station(stations, STATION)?["empty_recheck_minutes"]
        .as_i64()
        .filter(|minutes| (1..=i64::from(i32::MAX)).contains(minutes))
        .map(TimeDelta::minutes)
        .ok_or_else(|| format!("{STATION}'s row has no valid empty_recheck_minutes"))
}

/// The row's pool as the record serves it: the owner the registry
/// confirms, the ledger's room in the pool its agent draws and the
/// account's seat-rest availability. It answers under the row's own name
/// whichever pool that is: the name is the journal's identity, which a
/// published account row must not change under an outstanding pull.
pub fn observe_pool(row: &RunnerRow, reads: &Reads<'_>) -> Result<ObservedPool, String> {
    registry_confirms(reads.agents, row)?;
    let drawn = drawn_pool(reads.agents, reads.capacity, &row.agent)?;
    let (capacity, occupied, read_at) = pool_room(reads.capacity, &drawn)?;
    let availability = seat_availability(reads.sessions, row, reads.now)?;
    Ok(ObservedPool {
        account: row.account.clone(),
        agent: row.agent.clone(),
        pool: row.pool.clone(),
        capacity,
        occupied,
        availability,
        read_at,
    })
}

/// The ledger's room for `pool`: its configured capacity, how many units
/// its claims hold, and when the ledger was read. A fractional hold rounds
/// up and a fractional capacity down, so part of a unit is never room.
pub fn pool_room(capacity: &Value, pool: &str) -> Result<(usize, usize, DateTime<Utc>), String> {
    if capacity["basis"] != "current-reservation-ledger" || capacity["complete"] != true {
        return Err("the capacity read is not a complete reservation ledger".into());
    }
    let read_at = capacity["read_finished_at"]
        .as_str()
        .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
        .ok_or("the capacity read names no read_finished_at")?
        .with_timezone(&Utc);
    let rows: Vec<&Value> = capacity["pools"]
        .as_array()
        .ok_or("the capacity read lists no pools")?
        .iter()
        .filter(|row| row["pool_key"] == pool)
        .collect();
    let [row] = rows[..] else {
        return Err(format!(
            "the capacity read lists {} rows for {pool}",
            rows.len()
        ));
    };
    if let Some(why) = row["unavailable"].as_str() {
        return Err(format!("{pool} is unavailable on the ledger: {why}"));
    }
    let configured = &row["pool"]["capacity"];
    if configured["state"] != "configured" {
        return Err(format!("{pool} has no configured capacity"));
    }
    let total = amount(&configured["amount"])
        .ok_or_else(|| format!("{pool}'s capacity is not an amount"))?;
    let held = amount(&row["held"]).ok_or_else(|| format!("{pool}'s held is not an amount"))?;
    Ok((total.floor() as usize, held.ceil() as usize, read_at))
}

/// A served amount: a decimal string or a number, finite and not negative.
fn amount(value: &Value) -> Option<f64> {
    let amount = match value {
        Value::String(text) => text.parse::<f64>().ok()?,
        other => other.as_f64()?,
    };
    (amount.is_finite() && amount >= 0.0).then_some(amount)
}

/// The registry names the row's agent, the row's account among that
/// agent's aliases, and the row's pool as its model class's robots pool:
/// the name the row is filed under, whichever pool the agent draws.
/// A row the registry does not confirm has no owner to plan for.
pub fn registry_confirms(agents: &Value, row: &RunnerRow) -> Result<(), String> {
    let agent = agents["data"]
        .as_array()
        .ok_or("the agents read lists no agents")?
        .iter()
        .find(|agent| agent["id"] == row.agent.as_str())
        .ok_or_else(|| format!("the agents registry names no {}", row.agent))?;
    let aliases = agent["aliases"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if !aliases.iter().any(|alias| *alias == row.account.as_str()) {
        return Err(format!(
            "the agents registry does not give {} the account {}",
            row.agent, row.account
        ));
    }
    let class = agent["model_class"]
        .as_str()
        .ok_or_else(|| format!("the agents registry gives {} no model class", row.agent))?;
    if row.pool != format!("robots:{class}") {
        return Err(format!(
            "{} is of model class {class}, not {}'s",
            row.agent, row.pool
        ));
    }
    Ok(())
}

/// `row`'s account's open work-sessions, held under its login or its
/// agent's id. None is no record of the account, never an idle one.
pub(crate) fn seats<'a>(sessions: &'a [Value], row: &RunnerRow) -> Result<Vec<&'a Value>, String> {
    let seats: Vec<&Value> = sessions
        .iter()
        .filter(|session| {
            let actor = &session["metadata"]["actor"];
            *actor == row.account.as_str() || *actor == row.agent.as_str()
        })
        .collect();
    if seats.is_empty() {
        return Err(format!(
            "no open work-session of {} carries its seat-rest record",
            row.account
        ));
    }
    Ok(seats)
}

/// The account's availability off the seat-rest record (59d3cd97 D3:
/// "a run that hits the account's limit records it ... and its pool
/// closes until the limit lifts"): every open work-session the account
/// or its agent holds, by its supervisor's last beat. A failed turn whose
/// reset is still ahead rests the account until it. A failed turn with
/// no reset is a stop nobody dated, and no open session is no record of
/// the account: both are unread, never available. A pool robot's limit
/// stands beside the seats' own beats ([`crate::build_pool_limit`]).
pub fn seat_availability(
    sessions: &[Value],
    row: &RunnerRow,
    now: DateTime<Utc>,
) -> Result<Availability, String> {
    let seats = seats(sessions, row)?;
    let mut until = build_pool_limit::resting(&seats, now)?;
    for seat in seats {
        let turn = &seat["metadata"]["factory_turn"];
        if turn["phase"] != "end" || turn["outcome"] != "failed" {
            continue;
        }
        let id = seat["id"].as_str().unwrap_or("?");
        let id = id.get(..8).unwrap_or(id);
        let reset = turn["resets_at"]
            .as_str()
            .ok_or_else(|| format!("seat {id}'s last turn failed with no reset reported"))?;
        let reset = DateTime::parse_from_rfc3339(reset)
            .map_err(|e| format!("seat {id}'s reset {reset} cannot be read: {e}"))?
            .with_timezone(&Utc);
        if reset > now {
            until = Some(until.map_or(reset, |seen| seen.max(reset)));
        }
    }
    Ok(
        until.map_or(Availability::Available, |until| Availability::Resting {
            until,
        }),
    )
}

/// The feed of the one constraint the build station feeds, as the load
/// read serves it; `decide` checks its accounting before trusting it.
pub fn build_feed(load: &Value) -> Result<FeedReading, String> {
    let feeds: Vec<&Value> = load["data"]
        .as_array()
        .ok_or("the station load lists no stations")?
        .iter()
        .map(|row| &row["feed"])
        .filter(|feed| {
            feed["fed_by"]
                .as_array()
                .is_some_and(|by| by.iter().any(|name| *name == STATION))
        })
        .collect();
    let [feed] = feeds[..] else {
        return Err(format!(
            "{} stations' feeds name {STATION} as feeding them, not one",
            feeds.len()
        ));
    };
    serde_json::from_value(feed.clone()).map_err(|e| format!("the feed served cannot be read: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build_pool_draw::tests::{ledger, served};
    use crate::build_pool_plan::Hold;
    use crate::build_pool_runner::{Cli, Switch};
    use serde_json::json;

    const NOW: &str = "2026-12-11T15:00:00Z";

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(NOW)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn row() -> RunnerRow {
        RunnerRow {
            pool: "robots:sol".into(),
            account: "codex@algedonic.dev".into(),
            agent: "agent-codex".into(),
            cli: Cli::Codex,
            home: "/work/home/.codex".into(),
            switch: Switch::Off,
        }
    }

    /// `GET /api/stations` with build's live row reserving `reserved` of
    /// robots:sol.
    fn stations(reserved: usize) -> Value {
        json!({"total": 1, "data": [
            {"name": "build", "status": "active",
             "allocation": {"robots:sol": reserved.to_string(), "robots:opus": "0"}},
        ]})
    }

    fn capacity(amount: &str, held: &str) -> Value {
        ledger(&[
            served("robots:opus", "6", "6", &[]),
            served("robots:sol", amount, held, &[]),
        ])
    }

    fn agents(class: &str) -> Value {
        json!({"total": 1, "data": [
            {"id": "agent-codex", "aliases": ["codex@algedonic.dev"], "model_class": class},
        ]})
    }

    fn seat(turn: Value) -> Vec<Value> {
        vec![json!({"id": "05b08868-0000-0000-0000-000000000000",
                    "metadata": {"actor": "agent-codex", "factory_turn": turn}})]
    }

    fn clean() -> Vec<Value> {
        seat(json!({"phase": "end", "outcome": "clean"}))
    }

    /// The gates' feed with `runs` builder runs and `depth` cars, counted
    /// as the server counts them (`count` = runs + depth).
    fn load(limit: i32, runs: usize, depth: usize) -> Value {
        let count = runs + depth;
        let runs: Vec<Value> = (0..runs)
            .map(|_| json!({"run": uuid::Uuid::new_v4().to_string(), "station": "build"}))
            .collect();
        json!({"data": [
            {"station": "review", "feed": null},
            {"station": "gates", "feed": {
                "limit": limit, "count": count,
                "room": usize::try_from(limit).unwrap().saturating_sub(count),
                "may_start": crate::station_feed::may_start(count, limit),
                "fed_by": ["build"], "runs": runs, "depth": depth,
                "depth_read": "fixture", "unread": [], "read_at": NOW,
            }},
        ]})
    }

    /// One plan for [`row`], build reserving `reserved` in its pool.
    fn planned(
        reserved: usize,
        capacity: &Value,
        agents: &Value,
        sessions: &[Value],
        load: &Value,
    ) -> Plan {
        plan(
            &row(),
            &Reads {
                capacity,
                agents,
                sessions,
                load,
                stations: &stations(reserved),
                now: now(),
            },
        )
    }

    #[test]
    fn a_free_pool_under_an_open_feed_pulls_one() {
        let plan = planned(
            2,
            &capacity("8", "0"),
            &agents("sol"),
            &clean(),
            &load(6, 2, 1),
        );
        assert_eq!(plan.decision.unwrap(), Decision::PullOne, "{plan:?}");
        let pool = plan.pool.unwrap();
        assert_eq!((pool.capacity, pool.occupied), (8, 0));
        assert_eq!(pool.availability, Availability::Available);
    }

    #[test]
    fn a_full_feed_holds_a_free_pool() {
        let plan = planned(
            2,
            &capacity("8", "0"),
            &agents("sol"),
            &clean(),
            &load(6, 3, 4),
        );
        assert_eq!(
            plan.decision.unwrap(),
            Decision::Hold(Hold::FeedFull),
            "{plan:?}"
        );
    }

    #[test]
    fn the_stations_reservation_bounds_the_pool_and_part_of_a_unit_is_held() {
        let full = planned(
            2,
            &capacity("8", "1.5"),
            &agents("sol"),
            &clean(),
            &load(6, 0, 0),
        );
        assert_eq!(
            full.decision.unwrap(),
            Decision::Hold(Hold::AccountFull),
            "{full:?}"
        );
        let room = planned(
            3,
            &capacity("8", "1.5"),
            &agents("sol"),
            &clean(),
            &load(6, 0, 0),
        );
        assert_eq!(room.decision.unwrap(), Decision::PullOne, "{room:?}");
        let ledger = planned(
            9,
            &capacity("2.5", "2"),
            &agents("sol"),
            &clean(),
            &load(6, 0, 0),
        );
        assert_eq!(
            ledger.decision.unwrap(),
            Decision::Hold(Hold::AccountFull),
            "{ledger:?}"
        );
        // Build v8 reserves 0 in each robots pool: the runner keeps none.
        let none = planned(
            0,
            &capacity("8", "0"),
            &agents("sol"),
            &clean(),
            &load(6, 0, 0),
        );
        assert_eq!(none.reserved, Ok(0));
        assert_eq!(
            none.decision.unwrap(),
            Decision::Hold(Hold::AccountFull),
            "{none:?}"
        );
    }

    /// b261d5c1: an unread reservation is no target, so no decision, as
    /// the runner's tick answers `ReservationUnread` and reserves nothing.
    #[test]
    fn an_unread_reservation_decides_nothing() {
        let mut partial = stations(2);
        partial["total"] = json!(2);
        let plan = plan(
            &row(),
            &Reads {
                capacity: &capacity("8", "0"),
                agents: &agents("sol"),
                sessions: &clean(),
                load: &load(6, 0, 0),
                stations: &partial,
                now: now(),
            },
        );
        assert!(plan.reserved.unwrap_err().contains("1 of 2 rows"));
        assert_eq!(plan.decision, None);
    }

    #[test]
    fn a_seat_resting_on_its_limit_rests_the_pool_until_its_reset() {
        let until = "2026-12-11T18:00:00Z";
        let resting = seat(json!({"phase": "end", "outcome": "failed", "resets_at": until}));
        let plan = planned(
            2,
            &capacity("8", "0"),
            &agents("sol"),
            &resting,
            &load(6, 0, 0),
        );
        let until = DateTime::parse_from_rfc3339(until)
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            plan.decision.unwrap(),
            Decision::Hold(Hold::AccountResting { until }),
            "{plan:?}"
        );
        let lifted =
            seat(json!({"phase": "end", "outcome": "failed", "resets_at": "2026-12-11T14:00:00Z"}));
        let plan = planned(
            2,
            &capacity("8", "0"),
            &agents("sol"),
            &lifted,
            &load(6, 0, 0),
        );
        assert_eq!(plan.decision.unwrap(), Decision::PullOne, "{plan:?}");
    }

    #[test]
    fn an_undated_failure_or_no_seat_is_unread_never_available() {
        let undated = seat(json!({"phase": "end", "outcome": "failed", "reason": "exit 1"}));
        let plan = planned(
            2,
            &capacity("8", "0"),
            &agents("sol"),
            &undated,
            &load(6, 0, 0),
        );
        assert_eq!(
            plan.decision.unwrap(),
            Decision::Hold(Hold::AccountUnread),
            "{plan:?}"
        );
        assert!(plan.pool.unwrap_err().contains("no reset reported"));
        let plan = planned(2, &capacity("8", "0"), &agents("sol"), &[], &load(6, 0, 0));
        assert_eq!(
            plan.decision.unwrap(),
            Decision::Hold(Hold::AccountUnread),
            "{plan:?}"
        );
    }

    #[test]
    fn a_row_the_registry_does_not_confirm_has_no_pool() {
        let plan = planned(
            2,
            &capacity("8", "0"),
            &agents("opus"),
            &clean(),
            &load(6, 0, 0),
        );
        assert_eq!(
            plan.decision.unwrap(),
            Decision::Hold(Hold::AccountUnread),
            "{plan:?}"
        );
        assert!(plan.pool.unwrap_err().contains("model class opus"));
    }

    #[test]
    fn an_incomplete_or_unconfigured_ledger_is_no_room() {
        let mut partial = capacity("8", "0");
        partial["complete"] = json!(false);
        assert!(pool_room(&partial, "robots:sol").is_err());
        let mut unknown = capacity("8", "0");
        unknown["pools"][1]["pool"]["capacity"] = json!({"state": "unknown"});
        assert!(pool_room(&unknown, "robots:sol").is_err());
        assert!(pool_room(&capacity("8", "0"), "robots:none").is_err());
        // Which pool the agent draws is unknown with it, so there is no
        // reservation to read either: no target, and no decision.
        let plan = planned(2, &partial, &agents("sol"), &clean(), &load(6, 0, 0));
        assert!(plan.pool.is_err() && plan.draws.is_err(), "{plan:?}");
        assert!(plan.reserved.unwrap_err().contains("not a complete"));
        assert_eq!(plan.decision, None);
    }

    /// Item 2ae53ee2, evidence_20261216T0000Z: with an account row naming
    /// the agent, the room and the reservation are both that row's, and
    /// the class pool's decide nothing.
    #[test]
    fn an_account_row_naming_the_agent_gives_the_room_and_the_target() {
        const OWN: &str = "account:openai:codex-1";
        let plan_on = |held: &str, allocation: Value| {
            let capacity = ledger(&[
                served(OWN, "3", held, &["agent-codex"]),
                served("robots:sol", "8", "8", &[]),
            ]);
            let stations = json!({"total": 1, "data": [
                {"name": "build", "status": "active", "allocation": allocation}]});
            plan(
                &row(),
                &Reads {
                    capacity: &capacity,
                    agents: &agents("sol"),
                    sessions: &clean(),
                    load: &load(6, 0, 0),
                    stations: &stations,
                    now: now(),
                },
            )
        };
        let free = plan_on("1", json!({(OWN): "2", "robots:sol": "0"}));
        assert_eq!(free.draws.as_deref(), Ok(OWN));
        assert_eq!(free.reserved, Ok(2));
        assert_eq!(free.decision, Some(Decision::PullOne), "{free:?}");
        let pool = free.pool.unwrap();
        assert_eq!((pool.capacity, pool.occupied), (3, 1));
        assert_eq!(
            pool.pool, "robots:sol",
            "the journal's name stays the row's"
        );

        let full = plan_on("3", json!({(OWN): "9", "robots:sol": "0"}));
        assert_eq!(full.decision, Some(Decision::Hold(Hold::AccountFull)));
        // A station that still reserves only in the class pool reserves
        // nothing where the agent's runs now draw.
        let unmoved = plan_on("0", json!({"robots:sol": "2"}));
        assert_eq!(unmoved.reserved, Ok(0));
        assert_eq!(unmoved.decision, Some(Decision::Hold(Hold::AccountFull)));
    }

    #[test]
    fn a_load_with_no_feed_from_build_is_unread() {
        let none = json!({"data": [{"station": "gates", "feed": null}]});
        let plan = planned(2, &capacity("8", "0"), &agents("sol"), &clean(), &none);
        assert_eq!(
            plan.decision.unwrap(),
            Decision::Hold(Hold::FeedUnread),
            "{plan:?}"
        );
    }
}
