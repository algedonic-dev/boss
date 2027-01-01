//! tree-wide pin — it reads the cluster manifest and the ledger's router,
//! which no changed-file map attributes to this crate.
//!
//! The completion check this deployment declares asks a door the ledger has
//! (design a62c9eac D3, backlog 4aac7fa7). The contract's name and address
//! live in the manifest alone, so nothing else would notice a path the ledger
//! does not route: every step that names the contract would then answer 500.

use boss_jobs::service_accepts::{ENV, declared};
use boss_testing::repo_root;

#[test]
fn the_declared_completion_check_asks_a_route_the_ledger_has() {
    let read = |path: &str| std::fs::read_to_string(repo_root().join(path)).unwrap();
    let manifest = read("infra/cluster/manifests/boss.yaml");
    let line = format!("- {{name: {ENV}, value: \"");
    let mut values = manifest
        .lines()
        .filter_map(|l| l.trim().strip_prefix(&line)?.strip_suffix("\"}"));
    let value = values.next().expect("boss.yaml declares the checks");
    assert_eq!(values.next(), None, "declared once");

    let checks = declared(value).unwrap();
    let url = &checks["ledger-accepts-v1"];
    let path = url.strip_prefix(&boss_ports::url("ledger")).unwrap();
    assert!(
        read("crates/modules/boss-ledger/src/http.rs").contains(&format!("\"{path}\"")),
        "the ledger routes no {path}"
    );
}
