//! Only the platform seed's insert and the one tier door write an
//! automation row's `access_tier` (backlog fdc9901d, design 308ccde1,
//! David 2026-11-14).
//!
//! WHY. A recorded tier is read authority: `recorded_reader` turns it
//! into an Auditor caller. Until the door, the seed's insert-if-absent
//! was the only writer, so changing a held row's tier was hand SQL that
//! stated no event. The design names one audited door and asks for a
//! tree-wide pin naming any OTHER writer of the column, so a second path
//! that grants or drops a tier without its fact cannot grow back quietly.
//!
//! WHAT COUNTS AS A WRITER. In every source file under `crates/` and
//! every non-markdown file under `infra/`: an UPDATE, INSERT or COPY on
//! `automation_actors` whose statement names `access_tier`, and ANY
//! DELETE or TRUNCATE of the table, because a deleted row takes its tier
//! with it and states no revoke. A statement's text runs from its verb to
//! the first `;`, `.bind(`, `.execute(` or `.fetch`, at most 800 bytes.
//! Comments are read too: a name is a name, and failing closed on prose
//! costs a rewording. NOT read: a `tests/` tree and a source file's
//! trailing `#[cfg(test)] mod tests`, which write fixtures on a TestDb.
//!
//! THE THREE WRITERS, by the function each sits in, all in the Pg
//! adapter: the seed's insert (`declare_automations`), the door's revoke
//! (`revoke_automation_tier`) and the door's record
//! (`record_automation_tier`). The revoke's statement sets the column to
//! NULL and nothing else. The record's sets it to a bound value only
//! where the row records NONE (`access_tier IS NULL`), because RECORD is
//! a passkey act (design 308ccde1 Q1): that function writes only after
//! judging the owner's approval and spending it in the same transaction,
//! so a fourth statement that puts a tier ON a row — or a record that
//! overwrites one — is named here, in review.
//!
//! tree-wide pin — it scans trees no changed-file map can attribute to
//! this crate, so every scoped gate runs it whatever its scope.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use boss_testing::repo_root;
use regex::Regex;

const ADAPTER: &str = "crates/core/boss-jobs/src/agents/postgres.rs";
const SEED: &str = "declare_automations";
const DOOR: &str = "revoke_automation_tier";
const RECORD: &str = "record_automation_tier";

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            if p.file_name().is_some_and(|n| {
                n == "target" || n == "node_modules" || n == "tests" || n == ".git"
            }) {
                continue;
            }
            walk(&p, out);
        } else {
            out.push(p);
        }
    }
}

/// One statement that writes the column: where, in which function
/// (`-` outside Rust), and its text.
#[derive(Debug)]
struct Writer {
    file: String,
    line: usize,
    function: String,
    text: String,
}

fn writers_in(rel: &str, text: &str) -> Vec<Writer> {
    let verb = Regex::new(
        r#"(?is)\b(update|insert\s+into|delete\s+from|truncate(?:\s+table)?|copy)\s+(?:only\s+)?(?:"?public"?\.)?"?automation_actors\b"#,
    )
    .unwrap();
    let function = Regex::new(r"\bfn\s+([A-Za-z0-9_]+)").unwrap();
    let mut out = Vec::new();
    for m in verb.find_iter(text) {
        let rest = &text[m.start()..];
        let end = [";", ".bind(", ".execute(", ".fetch"]
            .iter()
            .filter_map(|stop| rest.find(stop))
            .min()
            .unwrap_or(rest.len())
            .min(800);
        let mut cut = end;
        while !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        let statement = &rest[..cut];
        let lower = m.as_str().to_ascii_lowercase();
        let drops_rows = lower.starts_with("delete") || lower.starts_with("truncate");
        if !drops_rows && !statement.to_ascii_lowercase().contains("access_tier") {
            continue;
        }
        let before = &text[..m.start()];
        out.push(Writer {
            file: rel.to_string(),
            line: before.matches('\n').count() + 1,
            function: if rel.ends_with(".rs") {
                function
                    .captures_iter(before)
                    .last()
                    .map_or("-".to_string(), |c| c[1].to_string())
            } else {
                "-".to_string()
            },
            // A Rust string's `\` line continuation is not SQL.
            text: statement
                .replace("\\\n", " ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
        });
    }
    out
}

/// A Rust file's text without its trailing `#[cfg(test)] mod tests`.
fn production(text: &str) -> &str {
    let tests = Regex::new(r"(?m)^#\[cfg\(test\)\]\s*\n\s*mod tests\b").unwrap();
    tests.find(text).map_or(text, |m| &text[..m.start()])
}

fn every_writer() -> Vec<Writer> {
    let root = repo_root();
    let mut files = Vec::new();
    walk(&root.join("crates"), &mut files);
    walk(&root.join("infra"), &mut files);
    let mut out = Vec::new();
    for f in &files {
        let rel = f.strip_prefix(&root).unwrap().to_string_lossy().to_string();
        if (rel.starts_with("crates/") && !rel.ends_with(".rs")) || rel.ends_with(".md") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(f) else {
            continue;
        };
        let text = if rel.ends_with(".rs") {
            production(&text)
        } else {
            &text
        };
        out.extend(writers_in(&rel, text));
    }
    out
}

#[test]
fn the_scan_sees_each_shape_a_writer_takes() {
    let planted = "\
fn quiet() { q(\"UPDATE automation_actors SET station = $2 WHERE id = $1\").bind(x); }
fn grants() { q(\"UPDATE  public.automation_actors \\
     SET access_tier = 'auditor' WHERE id = $1\").execute(x); }
fn drops() { q(\"delete from automation_actors where id = $1\"); }
fn lists() { q(\"SELECT access_tier FROM automation_actors WHERE id = $1 FOR UPDATE\"); }
";
    let found: Vec<(String, usize)> = writers_in("x.rs", planted)
        .into_iter()
        .map(|w| (w.function, w.line))
        .collect();
    assert_eq!(
        found,
        vec![("grants".to_string(), 2), ("drops".to_string(), 4)],
        "a station write and a locking read are not tier writers; a tier \
         UPDATE across lines and a row DELETE are"
    );
    let sql = "BEGIN;\nINSERT INTO automation_actors (id, role, access_tier) VALUES ('a', 'r', 'auditor');\n";
    let found = writers_in("infra/x.sql", sql);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!((found[0].line, found[0].function.as_str()), (2, "-"));
}

#[test]
fn only_the_seed_and_the_tier_door_write_an_automation_tier() {
    let writers = every_writer();
    let sites: BTreeSet<(String, String)> = writers
        .iter()
        .map(|w| (w.file.clone(), w.function.clone()))
        .collect();
    let allowed: BTreeSet<(String, String)> = [SEED, DOOR, RECORD]
        .iter()
        .map(|f| (ADAPTER.to_string(), f.to_string()))
        .collect();
    let others: Vec<String> = writers
        .iter()
        .filter(|w| !allowed.contains(&(w.file.clone(), w.function.clone())))
        .map(|w| format!("{}:{} in {}: {}", w.file, w.line, w.function, w.text))
        .collect();
    assert!(
        others.is_empty(),
        "automation_actors.access_tier has a writer other than the seed's insert and the tier \
         door's revoke and record (design 308ccde1: one audited door, every change a declared \
         fact):\n  {}",
        others.join("\n  ")
    );
    assert_eq!(
        sites, allowed,
        "the scan must find EVERY writer it allows, each exactly where named — a scan that \
         finds none reads every tree as clean: {writers:#?}"
    );
    let per_site = |function: &str| writers.iter().filter(|w| w.function == function).count();
    assert_eq!(
        (per_site(SEED), per_site(DOOR), per_site(RECORD)),
        (1, 1, 1),
        "{writers:#?}"
    );

    // Each door statement's SET and WHERE, lowercased.
    let clauses = |function: &str| {
        let text = writers
            .iter()
            .find(|w| w.function == function)
            .map(|w| w.text.to_ascii_lowercase())
            .unwrap_or_default();
        let split = text
            .split_once(" set ")
            .and_then(|(_, rest)| rest.split_once(" where "))
            .map(|(set, rest)| (set.trim().to_string(), rest.trim().to_string()));
        (text, split)
    };
    let (revoke, split) = clauses(DOOR);
    assert_eq!(
        split.as_ref().map(|(set, _)| set.as_str()),
        Some("access_tier = null"),
        "the tier door's revoke writes one column, and only to NULL: {revoke}"
    );
    // The record writes one column, and only onto a row recording none:
    // a record never overwrites a tier (design 308ccde1 Q1).
    let (record, split) = clauses(RECORD);
    let (set, cond) = split.unwrap_or_default();
    assert_eq!(
        set, "access_tier = $2",
        "the tier door's record writes one column: {record}"
    );
    assert!(
        cond.contains("access_tier is null"),
        "the tier door's record writes only a row that records no tier: {record}"
    );
}
