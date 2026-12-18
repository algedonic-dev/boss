//! The registry row of the token every gate clones with names every
//! workload that mounts it, and nothing else (design 6061e46a, backlog
//! 9723009a).
//!
//! WHY. The row's `consumers` is what a person reads before a token is
//! revoked ("confirm nothing still consumes it", the rotate-a-credential
//! protocol's `revoke` step). The mounts are the fact and the row is a
//! second copy of it (CLAUDE.md §9a): a mount added without its line is a
//! workload nobody checks, and the Secret it mounts is the one no gate
//! runs without. That the row is the broker rule's credential is held
//! beside the rule (boss-dispatcher's forge_read_token_rule.rs).
//!
//! tree-wide pin — it reads every file under infra/ for the mount, which
//! no changed-file map attributes to this crate, so every scoped gate runs
//! it whatever its scope (`tree_wide_pins` in infra/gate.sh).

use std::collections::BTreeSet;
use std::path::Path;

use boss_testing::repo_root;

const DECLARATION: &str = "infra/cluster/forge-read-declaration.toml";

/// Every file under `dir` whose text mounts the Secret, by its path in the
/// tree. Test fixtures are copies of a manifest, not workloads.
fn mounts(dir: &Path, found: &mut BTreeSet<String>) {
    for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let entry = entry.unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
        let path = entry.path();
        let kind = entry
            .file_type()
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        if kind.is_dir() {
            let name = entry.file_name();
            if name != "tests" && name != "node_modules" {
                mounts(&path, found);
            }
        } else if kind.is_file() {
            // Not UTF-8 is not a manifest; anything else unreadable is a
            // failure, never an absence.
            let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let Ok(text) = String::from_utf8(bytes) else {
                continue;
            };
            if text.contains("secretName: forge-read")
                || text.contains(r#""secretName": "forge-read""#)
            {
                let shown = path.strip_prefix(repo_root()).expect("under the tree");
                found.insert(shown.display().to_string());
            }
        }
    }
}

#[test]
fn every_workload_that_mounts_the_gates_read_token_is_a_declared_consumer() {
    let text = std::fs::read_to_string(repo_root().join(DECLARATION))
        .unwrap_or_else(|e| panic!("{DECLARATION}: {e}"));
    let row: toml::Value = toml::from_str(&text).unwrap_or_else(|e| panic!("{DECLARATION}: {e}"));
    // Each consumer names the file that declares its mount in parentheses.
    let declared: BTreeSet<String> = row["credential"][0]["consumers"]
        .as_array()
        .expect("consumers")
        .iter()
        .map(|c| {
            let said = c["location"].as_str().expect("a location");
            said.split_once("(infra/")
                .and_then(|(_, rest)| rest.split_once(')'))
                .map(|(file, _)| format!("infra/{file}"))
                .unwrap_or_else(|| {
                    panic!("{DECLARATION}: this consumer names no (infra/…) file: {said}")
                })
        })
        .collect();

    let mut found = BTreeSet::new();
    mounts(&repo_root().join("infra"), &mut found);
    assert!(
        found.contains("infra/gate-runner/gate-runner.yaml"),
        "control: the gate runner mounts the Secret: {found:?}"
    );
    assert_eq!(
        declared, found,
        "{DECLARATION}'s consumers (left) and the files that mount Secret boss-dev/forge-read \
         (right) must be the same set: add or remove the consumer with the mount"
    );
}
