//! The fixed reader is exercised only through its bounded Kubernetes port.
use std::path::Path;

use boss_jobs::pools::{PoolKind, load_pools};

#[test]
fn the_worker_teardown_reader_requires_complete_uid_inventories_and_controls() {
    let out = std::process::Command::new("python3")
        .arg("-B")
        .arg(boss_testing::repo_root().join("infra/forge/tests/worker-teardown-test.py"))
        .env(
            "TEARDOWN_TEST_ROOT",
            boss_testing::scratch_dir("worker-teardown-witness"),
        )
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn stock_pool_identity_activation_is_explicitly_unenforced_until_its_own_car() {
    let root = boss_testing::repo_root();
    assert_eq!(
        stocks_with_unpaid_identity_activation(&root, &root.join("infra/platform/pools")),
        [
            "disk:build-cache",
            "disk:ci-workspaces",
            "disk:registry-blobs"
        ]
    );
}

fn stocks_with_unpaid_identity_activation(root: &Path, bundle: &Path) -> Vec<String> {
    // A004651: UNENFORCED — pools still declare v1 reclaimers; flipped by
    // the activation car. Do not add this debt as a field on a v1 bundle
    // row: that would itself change the declaration the boot seed reads.
    // The versions below are not the activation either: they added only
    // `reclaimer_kind`, the packet kind each run files (backlog 5ece507d),
    // and on disk:ci-workspaces `station` (backlog c9b9bacc), with
    // `reclaimer` and every activation key below unchanged. The activation
    // car bumps each again.
    let mut staged = Vec::new();
    for pool in load_pools(bundle).unwrap() {
        // The loader validates provider_grant against the credits: prefix
        // and refuses local reclaimers on those grants. Their provider,
        // not the worker teardown protocol, renews them (a371f094).
        if pool.kind != PoolKind::Stock || pool.provider_grant.is_some() {
            continue;
        }
        let name = pool.name;
        let program = pool
            .reclaimer
            .as_deref()
            .unwrap_or_else(|| panic!("{name}: local stock must name a reclaimer"));
        // disk:ci-workspaces is at v4 without the activation: v3 added
        // only `station = "forge-ci"` (backlog c9b9bacc), a label that
        // changes no reservation and no reclaimer authority, and v4 adds
        // `reclaimer_kind` (backlog 5ece507d) over it. The other stocks
        // are at v2, which added only `reclaimer_kind`. One more version
        // each (v5, v3) adds only `capacity_from` (backlog 84f570a1),
        // prose saying where the capacity comes from, which changes no
        // reservation and no reclaimer authority. The activation keys
        // below stay absent.
        let unpaid = if name == "disk:ci-workspaces" { 5 } else { 3 };
        assert_eq!(pool.version, unpaid, "{name}: activation is unpaid");
        assert!(
            program.starts_with("infra/"),
            "{name}: do not silently change old authority"
        );
        assert!(
            root.join(program).is_file(),
            "{name}: missing program {program}"
        );
        for (key, field) in [
            ("program", pool.program),
            ("return_verifier", pool.return_verifier),
            ("identity_pin_unenforced", pool.identity_pin_unenforced),
        ] {
            assert!(
                field.is_none(),
                "{name}: no boot-seeded row change in 2c: {key}"
            );
        }
        staged.push(name);
    }
    staged.sort();
    staged
}

#[test]
fn provider_credit_has_no_local_teardown_obligation() {
    let root = boss_testing::repo_root();
    let bundle =
        boss_testing::scratch_dir("worker-teardown-credit").join("credits+example+agent.toml");
    std::fs::write(
        &bundle,
        r#"
[[pool]]
name = "credits:example:agent"
version = 1
status = "active"
unit = "USD"
kind = "stock"
shape = "stock"
capacity = { state = "configured", amount = 10 }

[pool.provider_grant]
account = "account:example:agent"
basis = "test plan credit"
granted_at = "2026-12-18T00:00:00Z"
expires_at = "2027-01-18T00:00:00Z"
evidence = "test provider observation"
"#,
    )
    .unwrap();
    assert!(stocks_with_unpaid_identity_activation(&root, &bundle).is_empty());
}

#[test]
fn the_executed_envelope_is_a_runner_owned_protocol_field() {
    let root = boss_testing::repo_root();
    let value: toml::Value = toml::from_str(
        &std::fs::read_to_string(root.join("infra/platform/workflows/ops-request.toml")).unwrap(),
    )
    .unwrap();
    let steps = value["workflow"][0]["step"].as_array().unwrap();
    let execute = steps
        .iter()
        .find(|s| s["title"].as_str() == Some("execute"))
        .unwrap();
    assert_eq!(execute["executor"].as_str(), Some("runner:ops"));
    let field = execute["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"].as_str() == Some("executed"))
        .expect("the pinned protocol must protect the actual executed envelope");
    assert_eq!(field["writer"].as_str(), Some("runner:ops"));
    assert_eq!(field["field_type"].as_str(), Some("object"));
    assert_eq!(
        field["required"].as_bool(),
        Some(false),
        "a pre-execution refusal has no executed envelope"
    );
}
