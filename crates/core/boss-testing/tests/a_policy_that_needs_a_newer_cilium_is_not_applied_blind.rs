//! The converge takes a policy that depends on `enableDefaultDeny` out of
//! its apply when the cluster's Cilium is below the one floor, or cannot be
//! read (infra/forge/cilium-policy-floor.py; backlog 5674bad2). The cases
//! run the converge's own `apply_instance`, lifted from
//! infra/forge/cluster-deploy-runner.sh, against a stub kubectl.

use boss_testing::repo_root;
use std::process::Command;

#[test]
fn a_policy_below_the_cilium_floor_never_reaches_an_apply() {
    let run = Command::new("python3")
        .arg("-B")
        .arg(repo_root().join("infra/forge/tests/cilium-policy-floor-test.py"))
        .output()
        .expect("run the policy floor cases");
    let said = String::from_utf8_lossy(&run.stderr);
    assert!(
        run.status.success(),
        "{}\n{said}",
        String::from_utf8_lossy(&run.stdout)
    );
    assert!(
        said.contains("Ran ") && !said.contains("Ran 0 tests"),
        "no case run is not a pass: {said}"
    );
}
