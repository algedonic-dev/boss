//! Which pool one agent's runs take their robot slot from, for the pool
//! runner (item 2ae53ee2, evidence_20261216T0000Z; design 59d3cd97). The
//! runner counted every row against `robots:<class>`. Since car f06a32e4
//! an active `account:<provider>:<name>` row that names an agent takes
//! that agent's runs INSTEAD of the class pool, so once one is published
//! the runner would read room in a pool its robots no longer draw.
//!
//! THE RULE IS THE CLAIM DOOR'S, called and not written again:
//! [`crate::flow_resources::resolve_claim`], over the rows `GET
//! /api/claims/capacity` declares. That read carries every active row
//! beside what its claims hold, so whose pool it is and the room in it
//! are one snapshot.
//!
//! UNKNOWN IS NO POOL. The claim door reads its own table; this reads a
//! body, so it also says what a body can leave out. A ledger that is not
//! whole, and an `account:` row with no declaration that reads, may each
//! hide the row that names this agent. The second is what a row retired
//! under a running claim looks like, and it holds every runner until that
//! claim ends. A `robots:` row that does not read is only left out: the
//! rule refuses the one class it would have been needed for, by name.

use serde_json::Value;

use crate::flow_resources::{ACCOUNT_POOL_PREFIX, Claimant, resolve_claim};
use crate::pools::PoolSpec;
use crate::resources::{MODEL_FROM_RUN, ROBOTS_PREFIX, ResourceBill};

/// The pool a run `agent` claims now takes its robot slot from, off the
/// bodies of `GET /api/agents` and `GET /api/claims/capacity`.
pub fn drawn_pool(agents: &Value, capacity: &Value, agent: &str) -> Result<String, String> {
    let registered: Vec<&Value> = agents["data"]
        .as_array()
        .ok_or("the agents read lists no agents")?
        .iter()
        .filter(|row| row["id"] == agent)
        .collect();
    let [row] = registered[..] else {
        return Err(format!(
            "the agents registry holds {} rows for {agent}",
            registered.len()
        ));
    };
    let class = row["model_class"]
        .as_str()
        .ok_or_else(|| format!("the agents registry gives {agent} no model class"))?;
    slot_pool(Claimant { agent, class }, &slot_pools(capacity)?)
}

/// The pool a run `claimant` claims now takes its robot slot from, off
/// the active rows themselves: what the shop floor's bound counts by
/// ([`crate::regions::run_capacity`], backlog e97cb864).
pub(crate) fn slot_pool(claimant: Claimant<'_>, pools: &[PoolSpec]) -> Result<String, String> {
    let agent = claimant.agent;
    // The bill every run's `building` step carries (agent-run.toml): the
    // slot is the claimant's, so no packet is read.
    let bill = ResourceBill {
        model: Some(MODEL_FROM_RUN.into()),
        ..ResourceBill::default()
    };
    let drawn = resolve_claim(&bill, None, Some(claimant), pools)
        .map_err(|refusal| {
            format!(
                "the claim door refuses {agent}'s runs a robot slot: {} {}",
                refusal.pool, refusal.reason
            )
        })?
        .pools();
    match &drawn[..] {
        [(pool, _)] => Ok(pool.clone()),
        _ => Err(format!("{agent}'s runs draw {} robot pools", drawn.len())),
    }
}

/// The declared rows a robot slot can come from.
fn slot_pools(capacity: &Value) -> Result<Vec<PoolSpec>, String> {
    let rows = capacity["pools"]
        .as_array()
        .filter(|rows| {
            capacity["basis"] == "current-reservation-ledger"
                && capacity["complete"] == true
                && capacity["total_pools"].as_u64() == Some(rows.len() as u64)
        })
        .ok_or("the capacity read is not a complete reservation ledger of every pool")?;
    let mut pools = Vec::new();
    for row in rows {
        let name = row["pool_key"]
            .as_str()
            .ok_or("the capacity read lists a pool with no name")?;
        let account = name.starts_with(ACCOUNT_POOL_PREFIX);
        if !account && !name.starts_with(ROBOTS_PREFIX) {
            continue;
        }
        match declared(name, &row["pool"]) {
            Ok(pool) => pools.push(pool),
            Err(why) if account => {
                return Err(format!("whose account {name} is cannot be read: {why}"));
            }
            Err(_) => {}
        }
    }
    Ok(pools)
}

/// `name`'s row through the reader the claim door reads a stored row with.
fn declared(name: &str, row: &Value) -> Result<PoolSpec, String> {
    if row.is_null() {
        return Err("the ledger holds claims on it and no active declaration".into());
    }
    let pool = crate::resource_history::pool(&row.to_string())?;
    pool.validate_history().map_err(|error| error.to_string())?;
    if pool.name != name {
        return Err(format!("its declaration names {}", pool.name));
    }
    Ok(pool)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    const SOL: &str = "robots:sol";
    const CODEX: &str = "account:openai:codex-1";

    /// One pool as `GET /api/claims/capacity` serves it.
    pub(crate) fn served(name: &str, amount: &str, held: &str, draws: &[&str]) -> Value {
        json!({"pool_key": name, "held": held, "unavailable": null, "pool": {
            "name": name, "version": 1, "status": "active", "unit": "slot", "kind": "flow",
            "shape": "capacity", "capacity": {"state": "configured", "amount": amount},
            "draws": draws, "created_at": "2026-12-16T00:00:00Z"}})
    }

    /// That door's whole answer over `pools`, with no claim outstanding.
    pub(crate) fn ledger(pools: &[Value]) -> Value {
        json!({"basis": "current-reservation-ledger", "complete": true,
               "read_finished_at": "2026-12-11T14:59:59Z", "total_claims": 0, "claims": [],
               "total_pools": pools.len(), "pools": pools})
    }

    fn agents() -> Value {
        json!({"total": 2, "data": [
            {"id": "agent-codex", "model_class": "sol"},
            {"id": "agent-claude", "model_class": "opus"}]})
    }

    fn drawn(pools: &[Value]) -> Result<String, String> {
        drawn_pool(&agents(), &ledger(pools), "agent-codex")
    }

    #[test]
    fn an_agent_no_account_row_names_draws_its_class() {
        let sol = served(SOL, "8", "0", &[]);
        assert_eq!(drawn(std::slice::from_ref(&sol)).as_deref(), Ok(SOL));
        let other = served("account:anthropic:claude-a", "3", "0", &["agent-claude"]);
        assert_eq!(drawn(&[other, sol]).as_deref(), Ok(SOL));
    }

    #[test]
    fn an_agent_an_account_row_names_draws_that_row() {
        let own = served(CODEX, "3", "3", &["agent-codex"]);
        let sol = served(SOL, "8", "0", &[]);
        assert_eq!(drawn(&[own.clone(), sol]).as_deref(), Ok(CODEX));
        // The class pool is no part of the draw, so it can retire.
        assert_eq!(drawn(&[own]).as_deref(), Ok(CODEX));
    }

    #[test]
    fn two_account_rows_naming_one_agent_are_no_pool() {
        let sol = served(SOL, "8", "0", &[]);
        let one = served(CODEX, "3", "0", &["agent-codex"]);
        let two = served("account:openai:codex-2", "3", "0", &["agent-codex"]);
        let why = drawn(&[one, two, sol.clone()]).unwrap_err();
        assert!(why.contains("claimant-has-two-accounts"), "{why}");
        // One row naming two agents says whose it is no better.
        let shared = served(CODEX, "3", "0", &["agent-codex", "agent-claude"]);
        let why = drawn(&[shared, sol]).unwrap_err();
        assert!(why.contains("whose account"), "{why}");
    }

    /// An account row that does not read may be this agent's, so nothing
    /// falls back to the class pool beside it.
    #[test]
    fn an_account_row_that_does_not_read_is_no_pool() {
        let sol = served(SOL, "8", "0", &[]);
        let own = served(CODEX, "3", "0", &["agent-codex"]);
        for (pointer, value) in [
            ("/pool", Value::Null),
            ("/pool/draws", json!("agent-codex")),
            ("/pool/draws", json!([7])),
            ("/pool/capacity", json!({"state": "guessed"})),
            ("/pool/name", json!("account:openai:codex-2")),
            ("/pool/unit", json!("vCPU")),
        ] {
            let mut row = own.clone();
            *row.pointer_mut(pointer).unwrap() = value.clone();
            let why = drawn(&[row, sol.clone()]).unwrap_err();
            assert!(why.contains(CODEX), "{pointer} {value}: {why}");
        }
        let mut unnamed = own;
        unnamed["pool_key"] = Value::Null;
        assert!(drawn(&[unnamed, sol]).is_err());
    }

    #[test]
    fn a_ledger_that_is_not_whole_is_no_pool() {
        let pools = [served(SOL, "8", "0", &[])];
        for (key, value) in [
            ("basis", json!("projection")),
            ("complete", json!(false)),
            // A row more than it lists: the one left out may name the agent.
            ("total_pools", json!(2)),
            ("total_pools", Value::Null),
            ("pools", Value::Null),
        ] {
            let mut body = ledger(&pools);
            body[key] = value.clone();
            let read = drawn_pool(&agents(), &body, "agent-codex");
            assert!(read.is_err(), "{key} {value}: {read:?}");
        }
        // An empty list is no agent's pool either.
        let why = drawn(&[]).unwrap_err();
        assert!(why.contains("claimant-class-has-no-pool"), "{why}");
    }

    /// A class pool that does not read is refused for its own class and
    /// is nothing to an agent with an account.
    #[test]
    fn a_class_row_that_does_not_read_is_no_pool_for_its_class() {
        let mut sol = served(SOL, "8", "0", &[]);
        sol["pool"] = Value::Null;
        let why = drawn(std::slice::from_ref(&sol)).unwrap_err();
        assert!(
            why.contains("robots:sol claimant-class-has-no-pool"),
            "{why}"
        );
        let own = served(CODEX, "3", "0", &["agent-codex"]);
        assert_eq!(drawn(&[own, sol]).as_deref(), Ok(CODEX));
    }

    #[test]
    fn an_agent_the_registry_does_not_hold_once_with_a_class_is_no_claimant() {
        let body = ledger(&[served(SOL, "8", "0", &[])]);
        let codex = json!({"id": "agent-codex", "model_class": "sol"});
        for registry in [
            json!({"data": null}),
            json!({"data": []}),
            json!({"data": [{"id": "agent-codex", "model_class": null}]}),
            json!({"data": [codex, codex]}),
        ] {
            let read = drawn_pool(&registry, &body, "agent-codex");
            assert!(read.is_err(), "{registry}: {read:?}");
        }
    }
}
