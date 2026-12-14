//! `boss pool runners` — what each pool runner of
//! `infra/dev/build-runners.tsv` would decide now, read off the record
//! (item 2ae53ee2, design 59d3cd97). The runner landed deciding only and
//! switched off (car c0c4153a), and no reader said what it would do:
//! on 2026-12-11 at 14:53Z 2 of 14 robot slots were building while the
//! yard read "a builder may start". This prints, per row, the ledger's
//! room, the account's seat-rest availability, the gates' feed, the
//! robots the build station reserves in the row's pool (item b261d5c1)
//! and the landed policy's decision on them
//! ([`boss_jobs::build_pool_observe`]).
//!
//! A READ, NOTHING MORE. It reserves, pulls, starts and writes nothing,
//! whatever a row's switch says; a failed read exits non-zero, and a
//! part that cannot be used is printed UNREAD beside a decision that
//! holds on it.

use anyhow::{Context, Result, anyhow, ensure};
use serde_json::Value;

use boss_jobs::build_pool_observe::{Plan, Reads, plan};
use boss_jobs::build_pool_plan::{Decision, Hold};
use boss_jobs::build_pool_runner::{RUNNERS_FILE, RunnerRow, Switch, parse_rows};
use boss_jobs::role_standby::Availability;

/// `boss pool runners` against the system of record.
pub async fn runners() -> Result<()> {
    let root = crate::brief::repo_root()?;
    let text = std::fs::read_to_string(root.join(RUNNERS_FILE))
        .with_context(|| format!("reading {RUNNERS_FILE}"))?;
    let rows = parse_rows(&text).map_err(|e| anyhow!("{RUNNERS_FILE}: {e:?}"))?;
    let http = crate::sor_client::machine_client()?;
    let capacity = read(&http, "/api/claims/capacity").await?;
    let agents = read(&http, "/api/agents").await?;
    let listed = agents["data"].as_array().map_or(0, Vec::len);
    ensure!(
        agents["total"].as_u64() == Some(listed as u64),
        "/api/agents listed {listed} agents of a total it did not match; a partial registry is no owner"
    );
    let load = read(&http, "/api/stations/load").await?;
    let stations = read(&http, "/api/stations").await?;
    let sessions = crate::session_window::open_sessions(&http).await?;
    let reads = Reads {
        capacity: &capacity,
        agents: &agents,
        sessions: &sessions,
        load: &load,
        stations: &stations,
        now: boss_clock_client::wall_now(),
    };
    for row in &rows {
        print!("{}", render(row, &plan(row, &reads)));
    }
    Ok(())
}

async fn read(http: &crate::machine_http::MachineClient, path: &str) -> Result<Value> {
    crate::sor_client::api(http, reqwest::Method::GET, path, None)
        .await?
        .with_context(|| format!("{path} answered no body"))
}

/// One row's lines.
pub(crate) fn render(row: &RunnerRow, plan: &Plan) -> String {
    let switch = match row.switch {
        Switch::On => "on",
        Switch::Off => "off",
    };
    let mut out = format!(
        "{}  {} ({}), switch {switch}\n",
        row.pool, row.account, row.agent
    );
    match &plan.reserved {
        Ok(robots) => out.push_str(&format!(
            "  robots    at most {robots}, as the build station reserves\n"
        )),
        Err(why) => out.push_str(&format!("  robots    UNREAD: {why}\n")),
    }
    match &plan.pool {
        Ok(pool) => {
            out.push_str(&format!(
                "  pool      {} of {} held, ledger read {}\n",
                pool.occupied,
                pool.capacity,
                pool.read_at.format("%Y-%m-%dT%H:%M:%SZ")
            ));
            out.push_str(&format!(
                "  account   {}\n",
                availability(pool.availability)
            ));
        }
        Err(why) => out.push_str(&format!("  pool      UNREAD: {why}\n")),
    }
    match &plan.feed {
        Ok(feed) => out.push_str(&format!(
            "  feed      {} of {}, room {}\n",
            known(feed.count),
            feed.limit,
            known(feed.room)
        )),
        Err(why) => out.push_str(&format!("  feed      UNREAD: {why}\n")),
    }
    let decision = match plan.decision {
        Some(Decision::PullOne) => "PULL ONE at build".to_string(),
        Some(Decision::Hold(why)) => format!("HOLD: {}", hold(why)),
        None => "NONE: the build station's reservation is unread, so there is no target".into(),
    };
    let acts = match row.switch {
        Switch::Off => "switched off, so no runner acts on it",
        Switch::On => "the runner acts on it; this read does not",
    };
    out.push_str(&format!("  decision  {decision} ({acts})\n"));
    out
}

fn known(value: Option<usize>) -> String {
    value.map_or_else(|| "UNREAD".to_string(), |n| n.to_string())
}

fn availability(availability: Availability) -> String {
    match availability {
        Availability::Available => "available (no seat of the account rests on a limit)".into(),
        Availability::Resting { until } => {
            format!("resting until {}", until.format("%Y-%m-%dT%H:%M:%SZ"))
        }
        Availability::Off => "off".into(),
    }
}

fn hold(hold: Hold) -> String {
    match hold {
        Hold::AccountUnread => "the pool or its account is unread".into(),
        Hold::WrongAccount => "the pool belongs to another account".into(),
        Hold::AccountResting { until } => format!(
            "the account rests until {}",
            until.format("%Y-%m-%dT%H:%M:%SZ")
        ),
        Hold::AccountOff => "the account is off".into(),
        Hold::AccountFull => "the pool, or the robots the station reserves, are full".into(),
        Hold::FeedUnread => "the gates' feed is unread".into(),
        Hold::FeedFull => "the gates' feed is full".into(),
        Hold::Empty { check_at } => format!(
            "the station was empty; ask again at {}",
            check_at.format("%Y-%m-%dT%H:%M:%SZ")
        ),
        Hold::PriorPullUnread => "a prior pull is unread".into(),
        Hold::PriorPullRefused => "a prior pull was refused".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use boss_jobs::build_pool_runner::{Cli, ObservedPool};
    use chrono::{DateTime, Utc};

    fn row(switch: Switch) -> RunnerRow {
        RunnerRow {
            pool: "robots:sol".into(),
            account: "codex@algedonic.dev".into(),
            agent: "agent-codex".into(),
            cli: Cli::Codex,
            home: "/work/home/.codex".into(),
            switch,
        }
    }

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn a_switched_off_row_prints_its_room_and_what_a_tick_would_decide() {
        let plan = Plan {
            pool: Ok(ObservedPool {
                account: "codex@algedonic.dev".into(),
                agent: "agent-codex".into(),
                pool: "robots:sol".into(),
                capacity: 8,
                occupied: 0,
                availability: Availability::Available,
                read_at: at("2026-12-11T15:03:09Z"),
            }),
            feed: Err("0 stations' feeds name build as feeding them, not one".into()),
            reserved: Ok(2),
            decision: Some(Decision::Hold(Hold::FeedUnread)),
        };
        let text = render(&row(Switch::Off), &plan);
        assert!(
            text.starts_with(
                "robots:sol  codex@algedonic.dev (agent-codex), switch off\n  robots    at most 2, as the build station reserves\n"
            ),
            "{text}"
        );
        assert!(
            text.contains("  pool      0 of 8 held, ledger read 2026-12-11T15:03:09Z\n"),
            "{text}"
        );
        assert!(text.contains("  feed      UNREAD: 0 stations'"), "{text}");
        assert!(
            text.ends_with("  decision  HOLD: the gates' feed is unread (switched off, so no runner acts on it)\n"),
            "{text}"
        );
    }

    #[test]
    fn an_unread_pool_is_said_and_a_pull_is_named() {
        let plan = Plan {
            pool: Err(
                "no open work-session of codex@algedonic.dev carries its seat-rest record".into(),
            ),
            feed: Err("x".into()),
            reserved: Ok(3),
            decision: Some(Decision::PullOne),
        };
        let text = render(&row(Switch::On), &plan);
        assert!(
            text.contains("  pool      UNREAD: no open work-session"),
            "{text}"
        );
        assert!(
            text.contains(
                "  decision  PULL ONE at build (the runner acts on it; this read does not)\n"
            ),
            "{text}"
        );
    }

    /// b261d5c1: with the build station's row unread there is no target,
    /// and the read says so rather than a count of its own.
    #[test]
    fn an_unread_reservation_is_said_and_decides_nothing() {
        let plan = Plan {
            pool: Err("x".into()),
            feed: Err("x".into()),
            reserved: Err("the stations read lists 0 rows for build".into()),
            decision: None,
        };
        let text = render(&row(Switch::Off), &plan);
        assert!(
            text.contains("  robots    UNREAD: the stations read lists 0 rows for build\n"),
            "{text}"
        );
        assert!(
            text.contains("  decision  NONE: the build station's reservation is unread"),
            "{text}"
        );
    }
}
