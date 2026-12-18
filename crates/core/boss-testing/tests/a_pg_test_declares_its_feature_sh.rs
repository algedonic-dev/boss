//! `infra/lint/a-pg-test-declares-its-feature.sh` is RUN, not read —
//! against a synthetic crate, so both halves are shown: a test that only
//! MENTIONS a Postgres adapter passes, and one that USES it is refused.
//!
//! WHY (backlog 9fb4d746). The lint grepped the whole test file, so an
//! adapter named in a comment or a string read as a dependency on it. A
//! builder met that twice on 2026-10-01 and both times reworded the prose
//! to get past a check that had nothing to refuse.
//!
//! The fixtures below name adapters inside string literals, so this file
//! is itself one of the shapes it pins.

use boss_testing::{repo_root, scratch};
use std::path::PathBuf;
use std::process::Command;

const LINT: &str = "infra/lint/a-pg-test-declares-its-feature.sh";

/// A crate with a `postgres` feature and one test that declares it, which
/// keeps every run's scanned count above zero.
struct Tree(PathBuf);

impl Tree {
    fn new(tag: &str) -> Tree {
        let root = scratch::scratch_dir(&format!("pg-test-declares-{tag}"));
        boss_testing::copy_lint_libs(&root);
        let lint = std::fs::read_to_string(repo_root().join(LINT))
            .unwrap_or_else(|e| panic!("read {LINT}: {e}"));
        scratch::write_exec(&root.join(LINT), &lint);
        scratch::create_dir(&root.join("crates/core/x/tests"));
        let tree = Tree(root);
        tree.write(
            "Cargo.toml",
            "[features]\npostgres = []\n\n[[test]]\nname = \"declared\"\n\
             required-features = [\"postgres\"]\n",
        );
        tree.write("tests/declared.rs", "use x::PgJobs;\n");
        tree
    }

    fn write(&self, rel: &str, body: &str) {
        scratch::write_file(&self.0.join("crates/core/x").join(rel), body);
    }

    /// The lint's exit code and output with `body` as the undeclared test
    /// `tests/<name>.rs`.
    fn judge(&self, name: &str, body: &str) -> (Option<i32>, String) {
        let rel = format!("tests/{name}.rs");
        self.write(&rel, body);
        let out = Command::new("bash")
            .arg(self.0.join(LINT))
            .current_dir(&self.0)
            .output()
            .unwrap_or_else(|e| panic!("spawn {LINT}: {e}"));
        std::fs::remove_file(self.0.join("crates/core/x").join(&rel))
            .unwrap_or_else(|e| panic!("remove {rel}: {e}"));
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.code(), text)
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn an_adapter_named_in_prose_or_a_string_is_not_a_dependency() {
    let tree = Tree::new("mention");
    let wrong: Vec<String> = [
        ("a doc comment", "//! for `&PgX` the suite runs twice\n"),
        ("a trailing comment", "fn f() {} // unlike PgJobs\n"),
        (
            "a path in a comment",
            "// see boss_jobs::postgres::connect\n",
        ),
        (
            "a block comment",
            "/* PgJobs,\n * then PgLedger */\nfn f() {}\n",
        ),
        ("a string", "const A: &str = \"PgJobs\";\n"),
        (
            "a string after an escaped quote",
            "const A: &str = \"\\\"PgJobs\";\n",
        ),
        (
            "a raw string",
            "const A: &str = r#\"impl \"J\" for PgJobs\"#;\n",
        ),
    ]
    .iter()
    .filter_map(|(shape, body)| {
        let (code, text) = tree.judge("mentions", body);
        (code != Some(0)).then(|| format!("{shape}: exit {code:?}\n{text}"))
    })
    .collect();
    assert!(
        wrong.is_empty(),
        "a test that only mentions an adapter was asked to declare postgres:\n{}",
        wrong.join("\n")
    );
}

#[test]
fn an_adapter_used_in_code_is_still_a_dependency() {
    // The last four put the use behind text that a careless stripper
    // reads as the start of a comment or a string and swallows with it.
    let tree = Tree::new("use");
    let wrong: Vec<String> = [
        ("an import", "use boss_jobs::PgJobs;\n"),
        ("a module path", "fn f() { x::postgres::connect(); }\n"),
        ("a use between comments", "/* a */ use x::PgJobs; /* b */\n"),
        (
            "a use after a URL",
            "fn f() { g(\"http://h\", PgJobs::new()); }\n",
        ),
        (
            "a use after a glob string",
            "const G: &str = \"/*\";\nuse x::PgJobs; // */\n",
        ),
        (
            "a use after a quote char",
            "fn f() { g('\"', PgJobs::new(), '\"'); }\n",
        ),
        (
            "a use between lifetimes",
            "fn f<'a>(p: &'a PgJobs, q: &'a str) {}\n",
        ),
    ]
    .iter()
    .filter_map(|(shape, body)| {
        let (code, text) = tree.judge("uses", body);
        (code != Some(1) || !text.contains("tests/uses.rs reaches the Postgres adapter"))
            .then(|| format!("{shape}: exit {code:?}\n{text}"))
    })
    .collect();
    assert!(
        wrong.is_empty(),
        "an undeclared use of an adapter was not refused:\n{}",
        wrong.join("\n")
    );
}

#[test]
fn a_pg_suffixed_test_declares_the_feature_whatever_it_names() {
    let (code, text) = Tree::new("suffix").judge("jobs_pg", "fn f() {}\n");
    assert_eq!(code, Some(1), "{text}");
}
