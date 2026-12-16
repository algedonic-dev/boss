//! The managed issuer's software image (backlog 68e53553, port slice 1 of
//! `feat/verify-managed-issuer-publication`): its runtime extraction and its
//! publication witness, held to their own Python controls. Nothing deploys
//! the image; activation stays behind David's signed acts.
use boss_testing::repo_root;
use std::process::Command;

/// `-E -s`, not `-I`: the witness controls import their sibling
/// `test_image_witness` and `test_managed_issuer_runtime`, which `-I`'s
/// safe path (no script directory on `sys.path`) refuses. The environment
/// and the user's site packages stay ignored.
fn controls(file: &str) {
    let result = Command::new("python3")
        .arg("-E")
        .arg("-s")
        .arg(repo_root().join("infra/agent").join(file))
        .current_dir(repo_root().join("infra/agent"))
        .output()
        .expect("managed issuer controls run");
    assert!(
        result.status.success(),
        "{file}\n{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn the_managed_issuer_runtime_extracts_only_the_pinned_codex_software() {
    controls("test_managed_issuer_runtime.py");
}

#[test]
fn the_managed_issuer_witness_refuses_unproved_or_changed_publication() {
    controls("test_managed_issuer_witness.py");
}
