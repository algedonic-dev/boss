//! No handler writes a word of the old priority enum (backlog 9ca42fe5,
//! design 67f17da0 D4: "the door, verb and filer take a number or a band
//! name; legacy words are refused"). A handler's body is untyped JSON, so
//! the compiler cannot say which spelling it sends; this reads the source.
//!
//! The rule is on what is WRITTEN: `"priority": "urgent"` in a handler's
//! code. Tests keep the words where they stand for a row recorded before
//! the number was served, so each file is read without its test modules.

use std::path::{Path, PathBuf};

const HANDLERS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src");

/// The words of the closed enum that are not also a band's name.
/// `standard` is a band and stays.
const LEGACY: &str = r#""(emergency|urgent|scheduled)""#;

fn sources(dir: &Path, into: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, into);
        } else if path.extension().is_some_and(|e| e == "rs") {
            into.push(path);
        }
    }
}

/// A source file without its inline test modules, each blanked line for
/// line so a finding keeps its number. A module ends at the first `}` in
/// column one, as rustfmt leaves it. Not cut at the first one:
/// `jobs_complete_linked_step.rs` has a test module in its middle and an
/// alarm body after it.
fn code(text: &str) -> String {
    let opens = regex::Regex::new(r"^#\[cfg\((test|all\(test.*)\)\]$").unwrap();
    let module = regex::Regex::new(r"^(pub(\([a-z]+\))? )?mod \w+ \{$").unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let mut kept = String::new();
    let (mut attributed, mut inside) = (false, false);
    for line in lines {
        if inside {
            inside = line != "}";
        } else if attributed && module.is_match(line) {
            (attributed, inside) = (false, true);
        } else {
            attributed = opens.is_match(line) || (attributed && line.starts_with("#["));
            kept.push_str(line);
        }
        kept.push('\n');
    }
    kept
}

/// Every line of `code` that writes a legacy word as a priority: as a
/// body's `"priority"` value, or alone on a line, the shape an
/// `if … { "urgent" }` arm takes.
fn writes(code: &str) -> Vec<(usize, String)> {
    let body = regex::Regex::new(&format!(
        r#""priority"(\.into\(\)|\])?\s*[:=,]\s*(json!\()?{LEGACY}"#
    ))
    .unwrap();
    let arm = regex::Regex::new(&format!(r"^\s*{LEGACY}$")).unwrap();
    code.lines()
        .enumerate()
        .filter(|(_, l)| !l.trim_start().starts_with("//"))
        .filter(|(_, l)| body.is_match(l) || arm.is_match(l))
        .map(|(i, l)| (i + 1, l.trim().to_string()))
        .collect()
}

#[test]
fn no_handler_writes_a_legacy_priority_word() {
    let mut files = Vec::new();
    sources(Path::new(HANDLERS), &mut files);
    let mut found = Vec::new();
    let mut bands = 0;
    for file in &files {
        // A `tests.rs` or `*_tests.rs` file is a test module of its own.
        if file
            .file_stem()
            .is_some_and(|s| s.to_string_lossy().ends_with("tests"))
        {
            continue;
        }
        let text = std::fs::read_to_string(file).unwrap();
        let code = code(&text);
        bands += code.matches(r#""critical""#).count();
        for (line, what) in writes(&code) {
            found.push(format!("{}:{line}: {what}", file.display()));
        }
    }
    assert!(
        found.is_empty(),
        "{} handler line(s) write a word of the old priority enum; name the band \
         (`critical`) or send the number:\n{}",
        found.len(),
        found.join("\n")
    );
    // The scan reads what it claims to: the alarms that were urgent are
    // still written, by the band's name.
    assert!(
        bands >= 20,
        "only {bands} band writes seen; is the scan reading the handlers?"
    );
}

/// Each shape a handler writes the word in is one the scan sees, and the
/// shapes that only read or name it are not.
#[test]
fn the_scan_sees_each_way_a_word_is_written() {
    for written in [
        r#"        "priority": "urgent","#,
        r#""owner_id":owner,"priority":"urgent","status":"open""#,
        r#"        "urgent""#,
        r#"body["priority"] = json!("scheduled");"#,
    ] {
        assert_eq!(writes(written).len(), 1, "not seen: {written}");
    }
    for other in [
        r#""priority": "critical","#,
        r#""priority": "standard","#,
        r#"// "priority": "urgent""#,
        r#"{ "spec_slug": "scheduled" }"#,
    ] {
        assert!(writes(other).is_empty(), "wrongly seen: {other}");
    }
    // A test module is skipped wherever it stands, and what follows it is
    // read under its own line number.
    let file = "fn a() {}\n#[cfg(test)]\nmod tests {\n    \"priority\": \"urgent\"\n}\n\
                fn b() {\n    \"priority\": \"urgent\"\n}\n";
    let found = writes(&code(file));
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, 7, "{found:?}");
}
