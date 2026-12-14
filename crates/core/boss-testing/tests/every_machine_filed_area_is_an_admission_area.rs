//! EVERY AREA A MACHINE FILES UNDER IS AN ADMISSION AREA (backlog
//! e5c3ed96, design 187ab077 D3).
//!
//! The jobs API refuses a backlog item whose `metadata.area` is not a row
//! of `infra/platform/admission-areas.toml` (422, naming that file). A
//! person meets that refusal at `boss job file` and adds a row. A machine
//! filer does not: an alarm whose area is unregistered is refused at the
//! moment it is raised and nobody reads the refusal. The candidate this
//! car carried seeded its rows from the open backlog of 2026-12-03 and
//! missed three areas the tree files under: `alert` (infra/forge/
//! alert-lib.sh, every urgent cluster alert), `calendar` (the lost-hold
//! rule) and `recovery` (the recovery-sheet red rule). Measured
//! 2026-12-04 on origin/main f35d3da3.
//!
//! So the area is a fact that lives twice — in the registry and in each
//! filer — and this pins the literal areas the tree files under to the
//! registry (CLAUDE.md §9a), in three shapes and no others: a dispatcher rule's
//! `args` (`"metadata.area"` or the chore judge's `area`, each a quoted
//! literal expression), a JSON `"area": "<name>"` in an infra shell or
//! Python script, and the same JSON in Rust source above its
//! `#[cfg(test)]` module, where test fixtures (deliberately unregistered
//! areas among them) live. An area computed at run time is not a literal
//! and is not read here. Nor are literal areas in other shapes: a Rust
//! `.insert("area".into(), json!("<name>"))` (cadence_silence.rs files
//! `estate-observation` that way), a script's `--area <name>`, a `.js`
//! step plugin or `apps/web`. Review b7479adf (F3) measured those shapes
//! by a broader search on 2026-12-04 and found no unregistered area filed
//! through them; nothing here would catch the next one.
//!
//! tree-wide pin — it walks infra/dispatcher/rules, infra/ and crates/, so
//! a new rule, alarm script or handler anywhere can turn it red.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use boss_testing::repo_root;

fn registered() -> BTreeSet<String> {
    let path = repo_root().join("infra/platform/admission-areas.toml");
    let text =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let rows: toml::Value = toml::from_str(&text).expect("the admission areas parse");
    rows["area"]
        .as_array()
        .expect("[[area]] rows")
        .iter()
        .map(|row| {
            row["name"]
                .as_str()
                .expect("an area names itself")
                .to_owned()
        })
        .collect()
}

fn files(dir: &Path, keep: &dyn Fn(&Path) -> bool, out: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(dir).unwrap_or_else(|e| panic!("list {}: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            if path
                .file_name()
                .is_some_and(|n| n == "target" || n == "tests")
            {
                continue;
            }
            files(&path, keep, out);
        } else if keep(&path) {
            out.push(path);
        }
    }
}

/// `"\"calendar\""` (a rule's quoted literal expression) → `calendar`;
/// an unquoted expression names a variable, not an area.
fn literal(expr: &str) -> Option<&str> {
    expr.strip_prefix('"')?.strip_suffix('"')
}

fn rule_areas(value: &toml::Value, inside_args: bool, out: &mut Vec<String>) {
    match value {
        toml::Value::Table(table) => {
            for (key, child) in table {
                if inside_args
                    && (key == "metadata.area" || key == "area")
                    && let Some(area) = child.as_str().and_then(literal)
                {
                    out.push(area.to_owned());
                }
                rule_areas(child, inside_args || key == "args", out);
            }
        }
        toml::Value::Array(items) => items.iter().for_each(|i| rule_areas(i, inside_args, out)),
        _ => {}
    }
}

fn filed_areas() -> Vec<(String, String)> {
    let root = repo_root();
    let json_area = regex::Regex::new(r#""area"\s*:\s*"([^"]+)""#).expect("the pattern compiles");
    let mut found = Vec::new();

    let mut rules = Vec::new();
    files(
        &root.join("infra/dispatcher/rules"),
        &|p| p.extension().is_some_and(|e| e == "toml"),
        &mut rules,
    );
    assert!(!rules.is_empty(), "no dispatcher rule was read");
    for path in &rules {
        let text = std::fs::read_to_string(path).expect("a rule reads");
        let value: toml::Value =
            toml::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let mut areas = Vec::new();
        rule_areas(&value, false, &mut areas);
        found.extend(areas.into_iter().map(|a| (a, path.display().to_string())));
    }

    let mut scripts = Vec::new();
    files(
        &root.join("infra"),
        &|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            (name.ends_with(".sh") || name.ends_with(".py")) && !name.contains("test")
        },
        &mut scripts,
    );
    let mut sources = Vec::new();
    files(
        &root.join("crates"),
        &|p| p.extension().is_some_and(|e| e == "rs"),
        &mut sources,
    );
    for path in scripts.iter().chain(&sources) {
        let text = std::fs::read_to_string(path).expect("a source reads");
        let shipped = text.split("#[cfg(test)]").next().unwrap_or_default();
        found.extend(
            json_area
                .captures_iter(shipped)
                .map(|c| (c[1].to_owned(), path.display().to_string())),
        );
    }
    found
}

#[test]
fn every_literal_area_the_tree_files_under_is_registered() {
    let registered = registered();
    let filed = filed_areas();
    // The positive control: the reader found the shapes it claims to
    // read, so an empty miss list is a finding, not a blind scan.
    for (shape, area) in [
        ("rule", "platform"),
        ("script", "delivery"),
        ("rust", "estate"),
    ] {
        assert!(
            filed.iter().any(|(a, _)| a == area),
            "the {shape} reader found no {area:?} filing"
        );
    }
    let unregistered: Vec<_> = filed
        .iter()
        .filter(|(area, _)| !registered.contains(area))
        .collect();
    assert!(
        unregistered.is_empty(),
        "areas filed under but not rows of infra/platform/admission-areas.toml — the jobs \
         API refuses each such backlog item; add the row: {unregistered:#?}"
    );
}
