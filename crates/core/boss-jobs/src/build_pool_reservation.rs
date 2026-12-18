//! How many robots a pool runner keeps: the reservation the build
//! station's row makes in the pool the runner's agent draws (item b261d5c1, design
//! 59d3cd97 Q1 as David answered it on 2026-12-02: "This should be easy
//! to change, but we can start by reserving 2 Codex and 2 Claude robots
//! from the pools attached to their seats").
//!
//! The count lived in the `robots` column of
//! [`crate::build_pool_runner::RUNNERS_FILE`] until this car: a number of
//! the runner's own, which the station tree could not see and which no
//! publish could change. It is now read off the record. The station row's
//! `allocation` is what it RESERVES in each pool (station-tree.md section
//! 3; boss_jobs::flow_resources::plan), so the runner keeps as many robots
//! as the station holds for them and the rest of the pool stays for the
//! seats' own runs. Changing the count is one station-row publish, read on
//! the next tick, with no deploy.
//!
//! The body is `GET /api/stations` (`{data, total}`, the newest version of
//! each station). A read that cannot be used is an `Err` naming why, never
//! a count: an incomplete list, no row or two rows for the station, a row
//! that is not active, or an allocation that is missing or not an amount.
//! A row read whole that names no reservation in the pool reserves none,
//! and the runner keeps none.

use serde_json::Value;

/// The robots `station`'s live row reserves in `pool`, off the body of
/// `GET /api/stations`. A fractional reservation rounds down: part of a
/// unit is never a robot.
pub fn reserved_robots(stations: &Value, station: &str, pool: &str) -> Result<usize, String> {
    let row = active_station(stations, station)?;
    let allocation = row["allocation"]
        .as_object()
        .ok_or_else(|| format!("{station}'s row names no allocation"))?;
    let Some(amount) = allocation.get(pool) else {
        return Ok(0);
    };
    let units = match amount {
        Value::String(text) => text.parse::<f64>().ok(),
        Value::Number(number) => number.as_f64(),
        _ => None,
    }
    .filter(|units| units.is_finite() && *units >= 0.0)
    .ok_or_else(|| format!("{station}'s reservation of {pool} is not an amount"))?;
    Ok(units.floor() as usize)
}

pub(crate) fn active_station<'a>(stations: &'a Value, station: &str) -> Result<&'a Value, String> {
    let rows = stations["data"]
        .as_array()
        .ok_or("the stations read lists no data")?;
    let total = stations["total"]
        .as_u64()
        .ok_or("the stations read names no total")?;
    if rows.len() as u64 != total {
        return Err(format!(
            "the stations read holds {} of {total} rows",
            rows.len()
        ));
    }
    let named: Vec<&Value> = rows.iter().filter(|row| row["name"] == station).collect();
    let [row] = named[..] else {
        return Err(format!(
            "the stations read lists {} rows for {station}",
            named.len()
        ));
    };
    if row["status"] != "active" {
        return Err(format!("{station}'s row is not active"));
    }
    Ok(row)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn stations(build: Value) -> Value {
        let rows = vec![
            json!({"name": "development", "status": "active",
                   "allocation": {"robots:sol": "9"}}),
            build,
        ];
        json!({"total": rows.len(), "data": rows})
    }

    fn build(allocation: Value) -> Value {
        json!({"name": "build", "version": 9, "status": "active", "allocation": allocation})
    }

    #[test]
    fn the_runner_keeps_what_the_build_row_reserves_in_its_pool() {
        let read = stations(build(json!({"robots:sol": "2", "robots:opus": "2"})));
        assert_eq!(reserved_robots(&read, "build", "robots:sol"), Ok(2));
        assert_eq!(reserved_robots(&read, "build", "robots:opus"), Ok(2));
    }

    /// The finish line of b261d5c1: the row published with 3 and the
    /// runner's target follows, on the next read, with no deploy.
    #[test]
    fn a_row_published_with_three_moves_the_target_to_three() {
        let v9 = stations(build(json!({"robots:sol": "2"})));
        let v10 = stations(build(json!({"robots:sol": "3"})));
        assert_eq!(reserved_robots(&v9, "build", "robots:sol"), Ok(2));
        assert_eq!(reserved_robots(&v10, "build", "robots:sol"), Ok(3));
    }

    #[test]
    fn a_row_that_reserves_nothing_in_the_pool_keeps_no_robot() {
        // Today's build v8: robots:opus 0 and robots:sol 0, every robot
        // claim borrowed from the root.
        let today = stations(build(json!({"robots:opus": "0", "robots:sol": "0"})));
        assert_eq!(reserved_robots(&today, "build", "robots:sol"), Ok(0));
        let unnamed = stations(build(json!({"host:w-1": "4"})));
        assert_eq!(reserved_robots(&unnamed, "build", "robots:sol"), Ok(0));
    }

    #[test]
    fn part_of_a_unit_is_never_a_robot() {
        let read = stations(build(json!({"robots:sol": "2.5", "robots:opus": 1})));
        assert_eq!(reserved_robots(&read, "build", "robots:sol"), Ok(2));
        assert_eq!(reserved_robots(&read, "build", "robots:opus"), Ok(1));
    }

    #[test]
    fn a_read_that_cannot_be_used_is_no_count() {
        let mut partial = stations(build(json!({"robots:sol": "2"})));
        partial["total"] = json!(47);
        assert!(reserved_robots(&partial, "build", "robots:sol").is_err());

        let missing = json!({"total": 0, "data": []});
        assert!(reserved_robots(&missing, "build", "robots:sol").is_err());

        let twice = json!({"total": 2, "data": [
            build(json!({"robots:sol": "2"})),
            build(json!({"robots:sol": "3"})),
        ]});
        assert!(reserved_robots(&twice, "build", "robots:sol").is_err());

        let mut retired = build(json!({"robots:sol": "2"}));
        retired["status"] = json!("retired");
        assert!(reserved_robots(&stations(retired), "build", "robots:sol").is_err());

        let no_allocation = stations(json!({"name": "build", "status": "active"}));
        assert!(reserved_robots(&no_allocation, "build", "robots:sol").is_err());

        for bad in [json!("two"), json!("-1"), json!(null), json!(["2"])] {
            let read = stations(build(json!({"robots:sol": bad})));
            assert!(
                reserved_robots(&read, "build", "robots:sol").is_err(),
                "{bad}"
            );
        }

        assert!(reserved_robots(&json!({"data": null}), "build", "robots:sol").is_err());
    }
}
