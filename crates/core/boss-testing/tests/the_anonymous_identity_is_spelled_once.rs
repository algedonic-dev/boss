//! The identity of a request that carries none — its id `anonymous` and
//! its role `guest` — is spelled once, in `boss_core::roles` (backlog
//! f5dbc226; CLAUDE.md 9a).
//!
//! WHY. `boss_core::roles::ANONYMOUS_USER_ID` and `GUEST_ROLE` name it,
//! and `User::ANONYMOUS_ID` / `User::is_anonymous` are how a service asks.
//! Six places still spelled it out after the headerless-trust car
//! (e84de48e), and one of them read `anonymous` as an automation standing
//! in for a person, so a headerless step write was credited to whoever
//! its body named. A spelled-out identity is a second answer to "is this
//! caller anybody", and nothing held it to the first.
//!
//! WHAT THIS HOLDS. The quoted word, in any production Rust under
//! `crates/` (comments and `#[cfg(test)]` code blanked, `tests/` trees
//! skipped — `every_file_under_a_src_tests_directory_is_reached_only_through_cfg_test`
//! keeps that skip safe), is on exactly the lines [`SPELLED`] lists. A
//! seventh place is named with its line; a listed line that has gone is
//! named too. WHAT IT DOES NOT: a name assembled at run time, the words
//! in SQL or TypeScript, or a role's row in a seed.
//!
//! tree-wide pin — it scans a tree no changed-file map can attribute to
//! this crate, so every scoped gate runs it whatever its scope.

use boss_testing::production_source::{production_text, whole_file_test_modules, without_comments};
use boss_testing::repo_root;
use std::path::{Path, PathBuf};

/// Every line that spells the identity, and why it may.
const SPELLED: [(&str, &str); 3] = [
    // The rule that GRANTS the role its one read: a policy row naming a
    // role beside the rows of every other role, not a caller being judged.
    (
        "crates/core/boss-policy-client/src/defaults.rs",
        r#"rules.push(Rule::new("guest", Resource::workflow(), Read, Scope::All));"#,
    ),
    // The definitions.
    (
        "crates/core/boss-core/src/roles.rs",
        r#"pub const ANONYMOUS_USER_ID: &str = "anonymous";"#,
    ),
    (
        "crates/core/boss-core/src/roles.rs",
        r#"pub const GUEST_ROLE: &str = "guest";"#,
    ),
];

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries =
        std::fs::read_dir(dir).unwrap_or_else(|e| panic!("cannot list {}: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            if !["target", "node_modules", "tests"]
                .iter()
                .any(|skip| path.ends_with(skip))
            {
                walk(&path, out);
            }
        } else if path.extension().is_some_and(|x| x == "rs") {
            out.push(path);
        }
    }
}

/// The word between quotes, as itself or inside a string that holds JSON.
fn names_it(line: &str) -> bool {
    ["anonymous", "guest"].iter().any(|word| {
        line.contains(&format!("\"{word}\"")) || line.contains(&format!("\\\"{word}\\\""))
    })
}

/// The production lines of `src` that spell the identity: (line, text).
fn spelled(src: &str) -> Result<Vec<(usize, String)>, syn::Error> {
    if !names_it(src) {
        return Ok(Vec::new());
    }
    Ok(without_comments(&production_text(src)?)
        .lines()
        .enumerate()
        .filter(|(_, line)| names_it(line))
        .map(|(i, line)| (i + 1, line.trim().to_string()))
        .collect())
}

/// Whether `path` is test code end to end, as its own crate declares it.
fn is_test_module(root: &Path, path: &Path, files: &[PathBuf]) -> bool {
    let crate_dir = path
        .ancestors()
        .find(|dir| dir.parent().and_then(Path::parent) == Some(&root.join("crates")))
        .unwrap_or(root);
    let siblings: Vec<PathBuf> = files
        .iter()
        .filter(|f| f.starts_with(crate_dir))
        .cloned()
        .collect();
    whole_file_test_modules(&siblings).contains(path)
}

#[test]
fn the_anonymous_identity_is_spelled_once() {
    let root = repo_root();
    let mut files = Vec::new();
    walk(&root.join("crates"), &mut files);
    assert!(files.len() > 500, "the walk read {} files", files.len());
    let mut found = Vec::new();
    for path in &files {
        let rel = path.strip_prefix(&root).expect("under the root");
        let rel = rel.to_string_lossy().into_owned();
        let src = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{rel}: {e}"));
        let lines = spelled(&src).unwrap_or_else(|e| panic!("{rel} does not parse: {e}"));
        // A whole-file test module is declared by its crate: only a file
        // that names the identity costs the parse of one.
        if !lines.is_empty() && !is_test_module(&root, path, &files) {
            found.extend(lines.into_iter().map(|(n, text)| (rel.clone(), n, text)));
        }
    }
    let mut unlisted = found;
    let mut gone = Vec::new();
    for (file, text) in SPELLED {
        match unlisted.iter().position(|(f, _, t)| f == file && t == text) {
            Some(at) => {
                unlisted.remove(at);
            }
            None => gone.push(format!("{file}: {text}")),
        }
    }
    let unlisted: Vec<String> = unlisted
        .into_iter()
        .map(|(f, n, t)| format!("{f}:{n}: {t}"))
        .collect();
    assert!(
        unlisted.is_empty(),
        "these lines spell the identity of a request that carries none. Ask `user.is_anonymous()` \
         or compare with `User::ANONYMOUS_ID` / `boss_core::roles::GUEST_ROLE`:\n  {}",
        unlisted.join("\n  ")
    );
    assert!(
        gone.is_empty(),
        "SPELLED lists lines that are gone; drop their rows:\n  {}",
        gone.join("\n  ")
    );
}

/// The scan sees each of the six shapes it was written for, and neither a
/// comment, a test, the constant nor a longer word.
#[test]
fn the_scan_sees_a_seventh_and_not_a_comment_or_a_test() {
    let body = |line: &str| format!("fn f() {{\n    {line}\n}}\n");
    for shape in [
        r#"candidate.id == "anonymous";"#,
        r#"if user.id == "anonymous" { return; }"#,
        r#"id.unwrap_or_else(|| "anonymous".to_string());"#,
        r#"caller.role != "guest";"#,
        r#"let original = !(floor(role) || role == "guest");"#,
        r##"send(r#"{"id":"anonymous"}"#);"##,
        r#"send("{\"role\":\"guest\"}");"#,
    ] {
        let seen = spelled(&body(shape)).expect("parses");
        assert_eq!(seen, vec![(2, shape.to_string())], "{shape}");
    }
    for quiet in [
        r#"g(); // the extractor's "anonymous""#,
        "user.id == User::ANONYMOUS_ID;",
        r#"user.id == "guest@algedonic.dev";"#,
    ] {
        assert_eq!(spelled(&body(quiet)).expect("parses"), vec![], "{quiet}");
    }
    let test = format!("#[cfg(test)]\nmod t {{\n{}}}\n", body(r#"g("guest");"#));
    assert_eq!(spelled(&test).expect("parses"), vec![]);
}
