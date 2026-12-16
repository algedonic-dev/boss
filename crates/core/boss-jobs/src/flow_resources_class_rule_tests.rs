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
