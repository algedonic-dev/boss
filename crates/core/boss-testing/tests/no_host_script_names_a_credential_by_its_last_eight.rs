//! No host script takes or records the last eight characters of a
//! credential (backlog 0d9a9b86, design c55a1862 D5).
//!
//! WHAT WAS MEASURED. Until 2026-12 a credential was named by its last
//! eight characters, and seven scripts under infra/ each defined
//! `last8()` to take them: a forge-converge packet every ten minutes and
//! every rotation's `delivered` step carried part of a live secret, in
//! metadata nobody can edit afterwards. The writers now name a value by
//! its sha256 fingerprint (infra/lib/credential-fingerprint.sh) and the
//! helpers are gone. This is the ratchet: a new `last8`, a new field
//! called `…_last_eight`, or a bare eight-character suffix is refused
//! here, before a script is run against a real secret.
//!
//! WHAT IT DOES NOT HOLD. It is a NAME and SHAPE scan of code lines; a
//! comment may tell the history. A fragment cut another way (`cut`, a
//! longer suffix) is not seen here. The deposits' own tests judge what
//! is written, by `credential_runs`. The broker handlers judge a delivery
//! by `delivered_fingerprint` alone, and name the old token by `old_token`
//! and, at a forge, `old_token_id`: the scope step's `old_token_last_eight` is refused, unread,
//! since the rotate-a-credential row stopped offering it at v11 (published
//! 2026-12-13; design c55a1862 D4).
//!
//! THE RUST HALF (2026-12-12). crates/ still names the last eight on
//! code lines, mostly to read old records, so its scan cannot refuse
//! every name yet. It holds an exact count per file instead: a new name
//! anywhere in crates/ is refused, and a retired one is refused until
//! its count here is lowered, so the allowance cannot outlive the code.
//!
//! tree-wide pin — it scans infra/ and crates/, which no changed-file
//! map can attribute to this crate, so every scoped gate runs it
//! whatever its scope (`tree_wide_pins` in infra/gate.sh; backlog
//! c87ad472).

use boss_testing::repo_root;
use regex::Regex;
use std::path::{Path, PathBuf};

/// Files whose code may still spell the name, and why. The list only
/// shrinks: an entry that no longer matches is refused below.
const ALLOWED: &[(&str, &str)] = &[(
    "infra/maintenance/forge-token-audit.py",
    "names the forge's token_last_eight column to REFUSE reading it",
)];

/// The 1-based code lines of `text` that name, or cut, a last eight. A
/// line whose first characters are `comment`, the file's comment marker,
/// is not code.
fn last_eights(text: &str, comment: &str) -> Vec<usize> {
    // `last8`, `last_8`, `last_eight`, alone or inside a longer name.
    let name = Regex::new(r"(?i)last_?(?:8|eight)").unwrap();
    // `${1: -8}`, `${V: -8:8}` and Python's `v[-8:]`.
    let cut = Regex::new(r"\$\{[^}:]+:\s+-8\b|\[-8:\]").unwrap();
    text.lines()
        .enumerate()
        .filter(|(_, l)| !l.trim_start().starts_with(comment))
        .filter(|(_, l)| name.is_match(l) || cut.is_match(l))
        .map(|(i, _)| i + 1)
        .collect()
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display()));
    for e in entries {
        let e = e.unwrap_or_else(|e| panic!("read an entry of {}: {e}", dir.display()));
        let kind = e.file_type().unwrap();
        if kind.is_dir() {
            walk(&e.path(), out);
        } else if kind.is_file() {
            out.push(e.path());
        }
    }
}

#[test]
fn no_host_script_names_a_credential_by_its_last_eight() {
    let root = repo_root();
    let mut files = Vec::new();
    walk(&root.join("infra"), &mut files);
    files.sort();
    let mut read = Vec::new();
    let mut found = Vec::new();
    let mut allowed = Vec::new();
    for p in &files {
        let rel = p
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let bytes = std::fs::read(p).unwrap_or_else(|e| panic!("read {rel}: {e}"));
        let lines = last_eights(&String::from_utf8_lossy(&bytes), "#");
        if !lines.is_empty() {
            if ALLOWED.iter().any(|(f, _)| *f == rel) {
                allowed.push(rel.clone());
            } else {
                found.push(format!("{rel}:{lines:?}"));
            }
        }
        read.push(rel);
    }
    // The two delivery writers, by name: a walk that missed them would
    // pass on any tree.
    for writer in [
        "infra/lib/credential-delivery.sh",
        "infra/lib/runner-delivery-ack.sh",
    ] {
        assert!(
            read.iter().any(|r| r == writer),
            "the scan did not read {writer}"
        );
    }
    assert!(
        found.is_empty(),
        "these lines name or cut the last eight characters of a value. Part of a credential \
         in a record is part of the secret, and step metadata cannot be edited afterwards \
         (backlog 0d9a9b86, design c55a1862). Name it by `fingerprint` from \
         infra/lib/credential-fingerprint.sh:\n  {}",
        found.join("\n  ")
    );
    for (file, why) in ALLOWED {
        assert!(
            allowed.iter().any(|a| a == file),
            "{file} is allowed ({why}) and names no last eight any more: remove its entry"
        );
    }
}

#[test]
fn the_scan_sees_each_shape_and_no_comment() {
    let text = [
        "last8() { printf '%s' \"$1\"; }",
        "# last8 is history here",
        "    # delivered_last_eight too",
        "body='{delivered_last_eight: $x}'",
        "tail=\"${CUR: -8}\"",
        "tail = value[-8:]",
        "port=\"${PORT:-8080}\"",
        "mode=\"${off_mode: -2}\"",
        "fp=\"$(fingerprint \"$CUR\")\"",
    ]
    .join("\n");
    assert_eq!(last_eights(&text, "#"), vec![1, 4, 5, 6]);
}

/// This file spells every shape it refuses, so the crates scan skips it.
const THIS_PIN: &str =
    "crates/core/boss-testing/tests/no_host_script_names_a_credential_by_its_last_eight.rs";

/// Files under crates/ whose code still names a last eight, the exact
/// number of code lines that do, and why. The Rust half of the ratchet
/// (design c55a1862 D5): one count more is a new name and is refused;
/// one fewer is a retirement this list has not recorded and is refused
/// too, so each car that retires a reader lowers its file's count here
/// and the list only shrinks. D5's end state is one entry, the
/// issuer-published `TokenInfo.token_last_eight` read in memory.
///
/// Measured 2026-12-12 at a020ba30, the tree on which the forge and
/// boss-gcp converged with the host writers stopped (car d34cbfd3).
const ALLOWED_IN_CRATES: &[(&str, usize, &str)] = &[
    // The rotation step kinds and the reader of a delivery: optional
    // fields read off records made before the writers stopped.
    (
        "crates/core/boss-jobs/seeds/step_types.toml",
        2,
        "the optional old_token_last_eight and delivered_last_eight fields",
    ),
    (
        "crates/core/boss-jobs/src/step_registry.rs",
        1,
        "holds delivered_last_eight optional on the delivery kind",
    ),
    (
        "crates/core/boss-jobs/src/credentials/mod.rs",
        3,
        "the identity check that judges an old record's suffix beside its fingerprint",
    ),
    (
        "crates/core/boss-jobs/src/credentials/runner_delivery.rs",
        5,
        "the staged witness and recovery command read an old record's last_eight",
    ),
    (
        "crates/core/boss-jobs/src/credentials/http.rs",
        5,
        "test fixtures of witnesses made before the writers stopped",
    ),
    (
        "crates/core/boss-jobs/src/credentials/in_memory.rs",
        4,
        "test fixtures of witnesses made before the writers stopped",
    ),
    (
        "crates/core/boss-jobs/tests/credentials_pg.rs",
        1,
        "a test fixture of a witness made before the writers stopped",
    ),
    (
        "crates/core/boss-jobs/tests/platform_bundle_rotate_a_credential.rs",
        7,
        "asserts the rotate-a-credential row names no last eight",
    ),
    // The rotation handlers. Since 2026-12-13 none reads the scope step's
    // old_token_last_eight: one constant refuses a scope that carries it
    // (no_broker_reads_a_scope_by_the_old_tokens_last_eight, below), and
    // no handler reads the delivered step's last eight. The two test files
    // rose by the refusal tests that spell the name they refuse (backlog
    // 0d9a9b86, the car that retired the reads).
    (
        "crates/orchestrators/boss-dispatcher-handlers/src/handlers/credential_rotate_forgejo.rs",
        27,
        "matches the issuer's token_last_eight in memory, the constant that refuses the \
         scope's old name, and the test fixtures of both",
    ),
    (
        "crates/orchestrators/boss-dispatcher-handlers/src/handlers/credential_rotate_ops_runner.rs",
        15,
        "an old recovery witness's suffixes, read beside its fingerprints",
    ),
    (
        "crates/orchestrators/boss-dispatcher-handlers/src/handlers/credential_rotate_ops_runner/tests.rs",
        21,
        "fixtures and refusals for the old names, all retired",
    ),
    (
        "crates/orchestrators/boss-dispatcher-handlers/src/handlers/credential_rotate_github_app/tests.rs",
        8,
        "refusals for the scope's retired name, and the check that no record carries a suffix",
    ),
    // The one reader D5 keeps: the issuer-published value, in memory.
    (
        "crates/orchestrators/boss-dispatcher-handlers/src/handlers/credential_issuer.rs",
        7,
        "TokenInfo.token_last_eight, read off the forge API and never written",
    ),
    (
        "crates/orchestrators/boss-dispatcher-handlers/src/handlers/forge_stub.rs",
        2,
        "the test forge publishes token_last_eight as the real one does",
    ),
    // Tests that refuse the name have to spell it.
    (
        "crates/core/boss-testing/tests/credential_deposit_sh.rs",
        5,
        "asserts the deposit's record carries no last eight",
    ),
    (
        "crates/core/boss-testing/tests/registry_token_deposit_sh.rs",
        2,
        "asserts the deposit's record carries no last eight",
    ),
    (
        "crates/core/boss-testing/tests/runner_credential_deposit_sh.rs",
        3,
        "asserts the deposit's record carries no last eight",
    ),
    (
        "crates/core/boss-testing/tests/runner_credential_recv_sh.rs",
        1,
        "asserts the receiver's record carries no last eight",
    ),
    (
        "crates/core/boss-testing/tests/forge_token_audit.rs",
        5,
        "a forge ledger fixture and the test that the audit prints none of it",
    ),
    (
        "crates/core/boss-testing/tests/groups/pins_identity.rs",
        2,
        "the module path of this pin",
    ),
    // Not a credential: the cut shape matches a gzip trailer.
    (
        "crates/core/boss-testing/tests/gcs_readback.rs",
        1,
        "blob[-8:] is a gzip trailer in a Python fixture",
    ),
];

/// The comment marker of a file under crates/, by its extension.
fn comment_marker(rel: &str) -> &'static str {
    if rel.ends_with(".rs") {
        "//"
    } else if rel.ends_with(".sql") {
        "--"
    } else {
        "#"
    }
}

#[test]
fn no_crate_adds_a_name_for_the_last_eight_of_a_credential() {
    let root = repo_root();
    let mut files = Vec::new();
    walk(&root.join("crates"), &mut files);
    files.sort();
    let mut read = Vec::new();
    let mut found = Vec::new();
    let mut stale = Vec::new();
    for p in &files {
        let rel = p
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        if rel == THIS_PIN || rel.split('/').any(|c| c == "target") {
            continue;
        }
        let bytes = std::fs::read(p).unwrap_or_else(|e| panic!("read {rel}: {e}"));
        let lines = last_eights(&String::from_utf8_lossy(&bytes), comment_marker(&rel));
        let allowed = ALLOWED_IN_CRATES
            .iter()
            .find(|(f, _, _)| *f == rel)
            .map_or(0, |(_, n, _)| *n);
        if lines.len() > allowed {
            found.push(format!(
                "{rel}: {} code line(s), {allowed} allowed, at {lines:?}",
                lines.len()
            ));
        } else if lines.len() < allowed {
            stale.push(format!(
                "{rel}: {allowed} allowed, {} code line(s) now: lower its count to {}",
                lines.len(),
                lines.len()
            ));
        }
        read.push(rel);
    }
    // The readers this ratchet is about, by name: a walk that missed
    // them would pass on any tree.
    for reader in [
        "crates/orchestrators/boss-dispatcher-handlers/src/handlers/credential_rotate_forgejo.rs",
        "crates/core/boss-jobs/src/credentials/runner_delivery.rs",
    ] {
        assert!(
            read.iter().any(|r| r == reader),
            "the scan did not read {reader}"
        );
    }
    for (file, _, why) in ALLOWED_IN_CRATES {
        assert!(
            read.iter().any(|r| r == file),
            "{file} is allowed ({why}) and is not in the tree any more: remove its entry"
        );
    }
    assert!(
        found.is_empty(),
        "these files name the last eight characters of a value on more code lines than \
         this pin allows. Part of a credential in a record is part of the secret, and step \
         metadata cannot be edited afterwards (backlog 0d9a9b86, design c55a1862 D5). Name \
         a value by `credential_fingerprint` in boss-jobs credentials:\n  {}",
        found.join("\n  ")
    );
    assert!(
        stale.is_empty(),
        "these allowances are larger than what the files still name; the ratchet only \
         shrinks, so lower each count (or remove the entry at zero):\n  {}",
        stale.join("\n  ")
    );
}

/// The delivery's retired name, and the only code outside tests that may
/// still spell it, with its exact number of lines (backlog 91bc8dba).
/// The per-file counts above add every last-eight name together, so in
/// a file they allow, a reader of THIS key could take the line of one
/// that left and the count would not move. A delivery is judged by
/// `delivered_fingerprint` alone; neither entry reads a delivered step.
/// Like the rest of this pin it is a NAME scan: a key assembled from
/// pieces is not seen.
const RETIRED_DELIVERY_NAME: &str = "delivered_last_eight";
const ALLOWED_DELIVERY_NAME: &[(&str, usize, &str)] = &[
    (
        "crates/core/boss-jobs/seeds/step_types.toml",
        1,
        "the kind's optional field: steptype-bundle-ratchet.sh refuses a removed one",
    ),
    (
        "crates/orchestrators/boss-dispatcher-handlers/src/handlers/credential_rotate_ops_runner.rs",
        2,
        "the recovery witness's stored revoke command, read beside its fingerprint: one \
         stored before the change stays in the Secret until its value is rotated",
    ),
];

/// `text` without its `#[cfg(test)]` modules at column zero, each up to
/// its closing brace at column zero, which rustfmt puts there. Only an
/// inline module is taken out, so code after one is still read, and a
/// body that ends early leaves more lines to judge, never fewer.
fn without_test_modules(text: &str) -> String {
    let mut out = String::new();
    let mut lines = text.lines().peekable();
    while let Some(l) = lines.next() {
        let opens = l == "#[cfg(test)]"
            && lines
                .peek()
                .is_some_and(|n| n.starts_with("mod ") && n.ends_with('{'));
        if opens {
            lines.by_ref().find(|l| *l == "}");
        } else {
            out.push_str(l);
            out.push('\n');
        }
    }
    out
}

/// Every file under crates/ whose code outside tests spells `name`, with
/// its number of such lines, sorted by path. The handlers named in
/// `readers` must have been read: a walk that missed them would pass on
/// any tree.
fn code_lines_naming(name: &str, readers: &[&str]) -> Vec<(String, usize)> {
    let root = repo_root();
    let mut files = Vec::new();
    walk(&root.join("crates"), &mut files);
    files.sort();
    let mut read = Vec::new();
    let mut counted: Vec<(String, usize)> = Vec::new();
    for p in &files {
        let rel = p
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        // Test files spell the name to refuse it.
        if rel
            .split('/')
            .any(|c| matches!(c, "target" | "tests" | "tests.rs"))
        {
            continue;
        }
        let bytes = std::fs::read(p).unwrap_or_else(|e| panic!("read {rel}: {e}"));
        let n = without_test_modules(&String::from_utf8_lossy(&bytes))
            .lines()
            .filter(|l| !l.trim_start().starts_with(comment_marker(&rel)))
            .filter(|l| l.contains(name))
            .count();
        if n > 0 {
            counted.push((rel.clone(), n));
        }
        read.push(rel);
    }
    for reader in readers {
        assert!(
            read.iter().any(|r| r == reader),
            "the scan did not read {reader}"
        );
    }
    counted
}

fn as_counted(allowed: &[(&str, usize, &str)]) -> Vec<(String, usize)> {
    allowed
        .iter()
        .map(|(f, n, _)| (f.to_string(), *n))
        .collect()
}

#[test]
fn no_code_reads_a_delivery_by_its_last_eight() {
    // The two handlers that judge a delivery.
    let counted = code_lines_naming(
        RETIRED_DELIVERY_NAME,
        &[
            "crates/orchestrators/boss-dispatcher-handlers/src/handlers/credential_rotate_forgejo.rs",
            "crates/orchestrators/boss-dispatcher-handlers/src/handlers/credential_rotate_ops_runner.rs",
        ],
    );
    let allowed = as_counted(ALLOWED_DELIVERY_NAME);
    assert_eq!(
        counted, allowed,
        "left: the code lines outside tests that name {RETIRED_DELIVERY_NAME}; right: the \
         ones allowed. A delivery is judged by delivered_fingerprint alone (backlog \
         0d9a9b86, design c55a1862 D3): eight characters of a value are weaker evidence \
         and part of the secret. Read the fingerprint; when one of these lines is \
         retired, lower its count here"
    );
}

/// The scope step's retired name for the old token, and the only code
/// outside tests that may still spell it. The rotate-a-credential row
/// stopped offering it at v11, published 2026-12-13T14:55Z (publish
/// packet d7bf0b46), with no rotation open, so no packet a broker can
/// still act on was admitted under a row that offered it. The brokers
/// no longer resolve it against anything: a scope that still fills it
/// in is REFUSED, by this one constant, before anything is minted,
/// because a rotation that ignored it would mint, then revoke nothing
/// while its scoper expects the old value dead (backlog 0d9a9b86,
/// design c55a1862 D4).
const RETIRED_SCOPE_NAME: &str = "old_token_last_eight";
const ALLOWED_SCOPE_NAME: &[(&str, usize, &str)] = &[
    (
        "crates/core/boss-jobs/seeds/step_types.toml",
        1,
        "the kind's optional field: steptype-bundle-ratchet.sh refuses a removed one",
    ),
    (
        "crates/orchestrators/boss-dispatcher-handlers/src/handlers/credential_rotate_forgejo.rs",
        1,
        "the one constant all three brokers refuse a scope by",
    ),
];

#[test]
fn no_broker_reads_a_scope_by_the_old_tokens_last_eight() {
    // The three brokers that read a scope step.
    let counted = code_lines_naming(
        RETIRED_SCOPE_NAME,
        &[
            "crates/orchestrators/boss-dispatcher-handlers/src/handlers/credential_rotate_forgejo.rs",
            "crates/orchestrators/boss-dispatcher-handlers/src/handlers/credential_rotate_ops_runner.rs",
            "crates/orchestrators/boss-dispatcher-handlers/src/handlers/credential_rotate_github_app.rs",
        ],
    );
    assert_eq!(
        counted,
        as_counted(ALLOWED_SCOPE_NAME),
        "left: the code lines outside tests that name {RETIRED_SCOPE_NAME}; right: the \
         ones allowed. The old token is named by old_token and old_token_id, its name and \
         its id at the forge (backlog 0d9a9b86, designs c55a1862 D4 and aa8eea32): eight characters of a value are part of the \
         secret, and a completed step cannot be edited. A scope that still carries the \
         old name is refused through the one constant in credential_rotate_forgejo.rs"
    );
}

#[test]
fn only_an_inline_test_module_leaves_the_scan() {
    let text = [
        "let a = 1;",
        "#[cfg(test)]",
        "mod stage_tests;",
        "let b = 2;",
        "#[cfg(test)]",
        "mod tests {",
        "    let hidden = 3;",
        "}",
        "let c = 4;",
        "#[cfg(test)]",
        "use x::y;",
        "let d = 5;",
    ]
    .join("\n");
    let left = without_test_modules(&text);
    assert!(!left.contains("hidden"), "{left}");
    for kept in ["let a", "let b", "let c", "let d"] {
        assert!(left.contains(kept), "{kept} left the scan:\n{left}");
    }
}

#[test]
fn a_rust_comment_is_history_and_an_attribute_is_code() {
    let text = [
        "/// delivered_last_eight was the old name",
        "    // last8 is history here",
        "#[serde(rename = \"delivered_last_eight\")]",
        "let fp = credential_fingerprint(&value);",
        "    old_token_last_eight: Option<String>,",
    ]
    .join("\n");
    assert_eq!(last_eights(&text, comment_marker("x.rs")), vec![3, 5]);
    assert_eq!(comment_marker("seeds/step_types.toml"), "#");
}
