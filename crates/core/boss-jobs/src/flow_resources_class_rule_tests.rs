//! The class rule, judged against the pool rows the tree ships. A file of
//! its own because it reads the real bundle, and a file that does may
//! assert no amount (the pin `a_pin_asserts_a_pool_rows_shape_not_its_tunable`).
use super::{ACCOUNT_POOL_PREFIX, CLAIM_VERSION, Claimant, resolve_bill, resolve_claim};
use crate::resources::ResourceBill;
use serde_json::json;

/// CLAIM FOR CLAIM (backlog e97cb864). The tree's own pool rows, with
/// any account row left out, resolve every claimant exactly as the
/// class rule alone does: same bill, same model read, same refusal,
/// no account, version 3.
#[test]
fn without_an_account_row_every_claim_resolves_as_the_class_rule_alone() {
    let mut pools = crate::pools::load_pools(crate::pools::platform_pools_path()).unwrap();
    pools.retain(|p| !p.name.starts_with(ACCOUNT_POOL_PREFIX));
    assert!(pools.iter().any(|p| p.name == "robots:opus"));
    let from_run: ResourceBill =
        serde_json::from_value(json!({"model":"from-run","vcpu":"1"})).unwrap();
    let fixed: ResourceBill = serde_json::from_value(json!({"model":"opus"})).unwrap();
    let billed_nothing: ResourceBill = serde_json::from_value(json!({"vcpu":"1"})).unwrap();
    for bill in [from_run, fixed, billed_nothing] {
        for claimant in [
            Some(("agent-claude", "opus")),
            Some(("agent-claude-b", "opus")),
            Some(("agent-codex", "sol")),
            Some(("agent-claude", "undeclared")),
            None,
        ] {
            for job in [
                Some(json!({"model":"opus-5-5"})),
                Some(json!({"model":"gpt-6.1-sol"})),
                Some(json!({"model":"unlisted"})),
                None,
            ] {
                let before = resolve_bill(&bill, job.as_ref(), claimant.map(|(_, c)| c), &pools);
                let now = resolve_claim(
                    &bill,
                    job.as_ref(),
                    claimant.map(|(agent, class)| Claimant { agent, class }),
                    &pools,
                );
                match (before, now) {
                    (Ok((bill, model)), Ok(now)) => {
                        assert_eq!(now.claim_version(), CLAIM_VERSION);
                        assert_eq!(now.pools(), bill.pools());
                        assert_eq!((now.bill, now.run_model), (bill, model));
                        assert_eq!(now.account_pool, None);
                    }
                    (Err(before), Err(now)) => {
                        assert_eq!((before.pool, before.reason), (now.pool, now.reason));
                    }
                    (before, now) => panic!("{claimant:?} {job:?}: {before:?} != {now:?}"),
                }
            }
        }
    }
}

/// SEATED IN ENGINEERING, BOTH STATIONS STILL DRAW (backlog e97cb864;
/// David 2026-12-01). On the rows the tree ships, each agent's claim at
/// build and at review takes its OWN account's slot, down to the last one,
/// and one claim more is refused. No station reserves an account's slots
/// (backlog dbc1c114), so every slot is borrowed from the root and the
/// account's own row is the one place that sets its limit.
#[test]
fn every_agent_draws_its_own_account_at_build_and_review() {
    use super::{Capacity, Demand, line_levels, plan};
    use crate::pools::PoolCapacity;
    let pools = crate::pools::load_pools(crate::pools::platform_pools_path()).unwrap();
    let stations =
        crate::seed_loader::load_stations(crate::station_seed::platform_stations_path()).unwrap();
    let bill: ResourceBill = serde_json::from_value(json!({"model":"from-run"})).unwrap();
    let amount = |n: u64| crate::resources::Quantity::from(n).amount().unwrap();
    for (agent, class) in [
        ("agent-codex", "sol"),
        ("agent-claude", "opus"),
        ("agent-claude-b", "opus"),
    ] {
        let drawn = resolve_claim(&bill, None, Some(Claimant { agent, class }), &pools).unwrap();
        let own = drawn.account_pool.expect("an account row names the agent");
        let pool = pools.iter().find(|p| p.name == own).unwrap();
        let PoolCapacity::Configured { amount: whole } = &pool.capacity else {
            panic!("{own} configures its slots")
        };
        let whole = whole.amount().unwrap();
        for s in &stations {
            if let Some(reserved) = s.allocation.get(&own) {
                assert_eq!(reserved.amount().unwrap(), amount(0), "{own} at {}", s.name);
            }
        }
        for at in ["build", "review"] {
            let station = stations.iter().find(|s| s.name == at).unwrap();
            let claim = |held: &crate::flow_resources::Amount| {
                let draws = [(Some(at.to_string()), held.clone())];
                plan(&[Demand {
                    pool: own.clone(),
                    version: pool.version,
                    amount: amount(1),
                    capacity: Capacity::Known(whole.clone()),
                    held: held.clone(),
                    stock: false,
                    share: None,
                    levels: line_levels(&stations, station.id.as_deref(), &own, &whole, &draws)
                        .unwrap(),
                }])
            };
            let mut held = amount(0);
            // Every slot in turn, each claim beside all the ones before it.
            while held < whole {
                let slot = claim(&held).expect("a free slot is drawn").remove(0);
                assert_eq!(
                    (slot.reserved, slot.borrowed),
                    (Some(amount(0)), Some(amount(1))),
                    "{agent} at {at}"
                );
                held = held.checked_add(&amount(1)).unwrap();
            }
            assert!(claim(&held).is_err(), "{agent} at {at} past {own}'s limit");
        }
    }
}
