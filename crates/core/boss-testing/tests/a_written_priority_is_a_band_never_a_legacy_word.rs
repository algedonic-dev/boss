//! No writer sends a word of the old priority enum, and every priority
//! word a writer sends is a band's name (backlog 9ca42fe5, design 67f17da0
//! D4: "the door, verb and filer take a number or a band name; legacy
//! words are refused").
//!
//! WHY. A body is untyped JSON, so the compiler cannot say which spelling
//! it sends. Once the door refuses the old words, a writer still sending
//! one gets 422 and its alarm is never filed; so does a writer that
//! misspells a band, today. `urgent` is the band `critical` (both 800);
//! `scheduled` is no band's name, so its writers send the number 100.
//!
//! WHAT THIS HOLDS, in the production Rust under `crates/` (comments and
//! `#[cfg(test)]` code blanked, `tests/` trees skipped):
//!   1. a quoted `emergency`, `urgent` or `scheduled` stands on exactly the
//!      lines [`KEPT`] lists, WHEREVER it stands. The first scan (review
//!      7d4af12f A1 of car e44ccea0) looked for the word beside its key
//!      and missed ten of thirteen shapes: a const, a match arm, a struct
//!      field. This one does not ask how the word reaches the key.
//!   2. each string written under a `priority` key, field or binding reads
//!      through `boss_core::priority` as a setting: a band or a number
//!      (A2: `critcal` passed the first scan). A const or `let` of the
//!      same file is followed to its literal.
//! And in the scripts and rows under `infra/`, `examples/`, `apps/` and
//! `libs/`, a line setting a priority to an old word is one [`PENDING`]
//! lists. A listed line that has gone fails too, in both lists.
//!
//! WHAT IT DOES NOT SEE: a word assembled at run time; a MISSPELLED band
//! handed to a function (`unwrap_or` included), since 2 follows no call,
//! though 1 sees an old word there; and a script that keeps the word in a
//! variable of another name.
//!
//! tree-wide pin — it scans trees no changed-file map can attribute to
//! this crate, so every scoped gate runs it whatever its scope.

use boss_testing::production_source::{production_text, whole_file_test_modules, without_comments};
use boss_testing::repo_root;
use proc_macro2::{Delimiter, TokenStream, TokenTree};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

/// The words of the closed enum that are not also a band's name.
/// `standard` is a band and stays.
const LEGACY: [&str; 3] = ["emergency", "urgent", "scheduled"];

/// The dispatcher's handlers, whose 28 writers car e44ccea0 converts under
/// a scan of its own (`a_handler_names_a_priority_band_never_a_legacy_word`).
/// It had not landed when this was written, so no row here can name a
/// handler's line without failing the tree the two cars make together. The
/// next writers car drops this constant, and that scan with it.
const HANDLERS: &str = "crates/orchestrators/boss-dispatcher-handlers/src/";

/// One line that may hold an old word: its file, a text the line holds,
/// and why. Each row answers for one line.
type Row = (&'static str, &'static str, &'static str);

/// Production Rust that spells an old word and writes no priority with it.
const KEPT: [Row; 10] = [
    (
        "crates/core/boss-core/src/priority.rs",
        r#"LegacyWord::Emergency => "emergency","#,
        "the words' one definition, read for rows recorded before 2026-12-13",
    ),
    (
        "crates/core/boss-core/src/priority.rs",
        r#"LegacyWord::Urgent => "urgent","#,
        "the words' one definition, read for rows recorded before 2026-12-13",
    ),
    (
        "crates/core/boss-core/src/priority.rs",
        r#"LegacyWord::Scheduled => "scheduled","#,
        "the words' one definition, read for rows recorded before 2026-12-13",
    ),
    (
        "crates/core/boss-jobs/src/priority.rs",
        r#".unwrap_or("scheduled")"#,
        "`stored_word`: the NOT NULL text column's word, until its column drops (D6)",
    ),
    (
        "crates/core/boss-jobs/src/channels.rs",
        r#"InputChannel::Scheduled => "scheduled","#,
        "an input channel's label, not a priority",
    ),
    (
        "crates/core/boss-jobs/src/credentials/types.rs",
        r#"["on-demand", "scheduled"]"#,
        "a credential's rotation policy, not a priority",
    ),
    (
        "crates/core/boss-jobs/src/next_up.rs",
        r#"c.rotation_policy == "scheduled""#,
        "a credential's rotation policy, not a priority",
    ),
    (
        "crates/core/boss-content/src/types.rs",
        r#"Self::Urgent => "urgent","#,
        "a bulletin's own priority, never a packet's",
    ),
    (
        "crates/orchestrators/boss-cli/src/stage_timing.rs",
        r#"("scheduled", "collect"),"#,
        "the pr-train's first step, by its slug",
    ),
    (
        "crates/orchestrators/boss-cli/src/stage_timing.rs",
        r#"&("scheduled", "arrived")"#,
        "the pr-train's first step, by its slug",
    ),
];

/// The writers outside Rust that no car has moved yet (the item's
/// `next_action` lists them). A car that moves one drops its row.
const PENDING: [Row; 5] = [
    (
        "infra/forge/alert-lib.sh",
        r#""priority":"urgent""#,
        "the forge's alerts: the scripts car moves it with its lint below",
    ),
    (
        "infra/lint/alerts-are-packets.sh",
        r#"b['priority']=='urgent'"#,
        "asserts what alert-lib.sh writes, so the two move together",
    ),
    (
        "infra/dev/factory-seat-alarm.sh",
        r#"priority:"urgent""#,
        "the scripts car",
    ),
    (
        "infra/cluster/dev-memory-watch.sh",
        "priority=urgent",
        "the scripts car",
    ),
    (
        "infra/dispatcher/rules/an-unrouted-station-return-is-alarmed.toml",
        r#"priority = "\"urgent\"""#,
        "a rule row: its version rises with the change, in a car of its own",
    ),
];

/// A string under a `priority` key that is not a packet's priority.
const NOT_A_SETTING: [Row; 4] = [
    (
        "crates/tenants/boss-brewery-engine/src/prepare/tenant_data.rs",
        "normal",
        "a bulletin's own priority, never a packet's",
    ),
    (
        "crates/core/boss-views/src/query.rs",
        "priority",
        "a saved view's column and the field it filters, paired",
    ),
    (
        "crates/core/boss-views/src/query.rs",
        "priority",
        "a saved view's column and the field it decodes to, paired",
    ),
    (
        "crates/core/boss-jobs/src/http/jobs.rs",
        "`standard` unless it genuinely is not",
        "the create door's help for the field, in prose",
    ),
];

fn walk(dir: &Path, skip: &[&str], extensions: &[&str], out: &mut Vec<PathBuf>) {
    let entries =
        std::fs::read_dir(dir).unwrap_or_else(|e| panic!("cannot list {}: {e}", dir.display()));
    for entry in entries {
        let entry = entry.expect("a directory entry");
        let path = entry.path();
        let kind = entry.file_type().expect("a file type");
        if kind.is_dir() {
            if !skip.iter().any(|s| path.ends_with(s)) {
                walk(&path, skip, extensions, out);
            }
        } else if kind.is_file()
            && path
                .extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| extensions.contains(&x))
        {
            out.push(path);
        }
    }
}

/// Lines of a file, by number.
type Written = Vec<(usize, String)>;

/// An old word between quotes: a literal of its own, or inside a string
/// that holds JSON or SQL, in any case (the wire refuses `Urgent` too).
fn names_a_word(line: &str) -> bool {
    let line = line.to_lowercase();
    LEGACY.iter().any(|w| {
        [format!("\"{w}\""), format!("\\\"{w}\\\""), format!("'{w}'")]
            .iter()
            .any(|quoted| line.contains(quoted.as_str()))
    })
}

/// Every line of `production` text that spells an old word.
fn words(production: &str) -> Written {
    without_comments(production)
        .lines()
        .enumerate()
        .filter(|(_, line)| names_a_word(line))
        .map(|(i, line)| (i + 1, line.trim().to_string()))
        .collect()
}

/// `"priority": "<text>"` inside a string that holds JSON.
static JSON_IN_TEXT: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r#""priority"\s*:\s*"([^"{}]*)""#).unwrap());

/// Every string `production` text writes as a priority, with its line: what follows a `"priority"` key, a `priority` field or binding,
/// or `[…"priority"] =`, read off the tokens so that a wrapped value and a
/// `json!` body are the same shape. A name is followed to the literal a
/// `const`, `static` or `let` of the same file gives it.
fn written(production: &str) -> Written {
    let tokens: TokenStream = production.parse().expect("production text still lexes");
    let mut named = HashMap::new();
    bindings(&tokens, &mut named);
    let mut out = Vec::new();
    settings(&tokens, false, &named, &mut out);
    out.sort();
    out.dedup();
    out
}

fn text_of(tree: &TokenTree) -> Option<(usize, String)> {
    match tree {
        TokenTree::Literal(l) => match syn::Lit::new(l.clone()) {
            syn::Lit::Str(s) => Some((l.span().start().line, s.value())),
            _ => None,
        },
        _ => None,
    }
}

fn is_punct(tree: Option<&TokenTree>, c: char) -> bool {
    matches!(tree, Some(TokenTree::Punct(p)) if p.as_char() == c)
}

fn ident(tree: Option<&TokenTree>) -> Option<String> {
    match tree {
        Some(TokenTree::Ident(i)) => Some(i.to_string()),
        _ => None,
    }
}

/// Past any `.into()` / `.to_string()` that follows position `i`.
fn past_calls(ts: &[TokenTree], mut i: usize) -> usize {
    while is_punct(ts.get(i), '.') {
        i += 3;
    }
    i
}

/// A lone `:` or `=` at `i`: not `::`, `==` or `=>`.
fn sets(ts: &[TokenTree], i: usize, c: char) -> bool {
    is_punct(ts.get(i), c)
        && !is_punct(ts.get(i + 1), c)
        && !(c == '=' && is_punct(ts.get(i + 1), '>'))
}

/// Each `const`, `static` or `let` name in the file, and the strings its
/// value can be.
fn bindings(stream: &TokenStream, out: &mut HashMap<String, Written>) {
    let ts: Vec<TokenTree> = stream.clone().into_iter().collect();
    for (i, tree) in ts.iter().enumerate() {
        if let TokenTree::Group(g) = tree {
            bindings(&g.stream(), out);
        }
        if !matches!(
            ident(Some(tree)).as_deref(),
            Some("const" | "static" | "let")
        ) {
            continue;
        }
        let at = i + 1 + usize::from(ident(ts.get(i + 1)).as_deref() == Some("mut"));
        let Some(name) = ident(ts.get(at)) else {
            continue;
        };
        let end = (at..ts.len())
            .find(|&j| is_punct(ts.get(j), ';'))
            .unwrap_or(ts.len());
        if let Some(eq) = (at + 1..end).find(|&j| sets(&ts, j, '=')) {
            strings(
                &ts[eq + 1..end],
                &HashMap::new(),
                out.entry(name).or_default(),
            );
        }
    }
}

/// The strings an expression can come to: its own literals and those of
/// its arms, never one it compares with, matches on, indexes by or passes
/// to a call that is not a wrapper.
fn strings(ts: &[TokenTree], named: &HashMap<String, Written>, out: &mut Written) {
    for (k, tree) in ts.iter().enumerate() {
        let back = |n: usize| k.checked_sub(n).and_then(|j| ts.get(j));
        if let Some(found) = text_of(tree) {
            let compared =
                is_punct(back(1), '=') && (is_punct(back(2), '=') || is_punct(back(2), '!'));
            let next = ts.get(k + 1);
            let pattern = is_punct(next, '=')
                || is_punct(next, '!')
                || is_punct(next, '|')
                || ident(next).as_deref() == Some("if");
            if !compared && !pattern {
                out.push(found);
            }
        } else if let TokenTree::Group(g) = tree {
            let wraps = match g.delimiter() {
                Delimiter::Brace | Delimiter::None => true,
                Delimiter::Bracket => false,
                Delimiter::Parenthesis => {
                    let callee = if is_punct(back(1), '!') {
                        back(2)
                    } else {
                        back(1)
                    };
                    back(1).is_none()
                        || ident(callee).is_some_and(|c| {
                            ["json", "Some", "Ok", "String", "from", "to_value"]
                                .contains(&c.as_str())
                        })
                }
            };
            if wraps {
                let inner: Vec<TokenTree> = g.stream().into_iter().collect();
                strings(&inner, named, out);
            }
        } else if let Some(name) = ident(Some(tree)) {
            let next = ts.get(k + 1);
            let called = matches!(next, Some(TokenTree::Group(_)))
                || is_punct(next, '!')
                || is_punct(next, ':')
                || (is_punct(next, '.')
                    && !ident(ts.get(k + 2)).is_some_and(|m| {
                        ["into", "to_string", "to_owned", "clone"].contains(&m.as_str())
                    }));
            if !called
                && !is_punct(back(1), '.')
                && let Some(values) = named.get(&name)
            {
                out.extend(values.iter().cloned());
            }
        }
    }
}

fn settings(
    stream: &TokenStream,
    in_parens: bool,
    named: &HashMap<String, Written>,
    out: &mut Written,
) {
    let ts: Vec<TokenTree> = stream.clone().into_iter().collect();
    for (i, tree) in ts.iter().enumerate() {
        let key = text_of(tree);
        if let Some((line, text)) = &key {
            out.extend(
                JSON_IN_TEXT
                    .captures_iter(text)
                    .map(|c| (*line, c[1].to_string())),
            );
        }
        let value = if key.is_some_and(|(_, t)| t == "priority") {
            let at = past_calls(&ts, i + 1);
            // `("priority", …)`, as an argument pair or a tuple; a list
            // that merely names the key (a discipline) is in brackets.
            (sets(&ts, at, ':') || (in_parens && is_punct(ts.get(at), ','))).then_some(at + 1)
        } else if ident(Some(tree)).as_deref() == Some("priority") {
            let module = i > 0 && is_punct(ts.get(i - 1), ':');
            (!module && (sets(&ts, i + 1, ':') || sets(&ts, i + 1, '='))).then_some(i + 2)
        } else if let TokenTree::Group(g) = tree {
            let inner: Vec<TokenTree> = g.stream().into_iter().collect();
            settings(
                &g.stream(),
                g.delimiter() == Delimiter::Parenthesis,
                named,
                out,
            );
            let indexes = g.delimiter() == Delimiter::Bracket
                && inner
                    .first()
                    .and_then(text_of)
                    .is_some_and(|(_, t)| t == "priority")
                && past_calls(&inner, 1) >= inner.len();
            (indexes && sets(&ts, i + 1, '=')).then_some(i + 2)
        } else {
            None
        };
        if let Some(from) = value.filter(|&from| from < ts.len()) {
            let end = (from..ts.len())
                .find(|&j| is_punct(ts.get(j), ',') || is_punct(ts.get(j), ';'))
                .unwrap_or(ts.len());
            strings(&ts[from..end], named, out);
        }
    }
}

/// `text` as a writer may send it (D4): a band's name or a number. The
/// registry's own reading, which refuses an old word naming its band.
fn refused(text: &str) -> Option<String> {
    boss_core::priority::bands()
        .expect("the tree's bands validate")
        .setting(text)
        .err()
        .map(|e| e.to_string())
}

/// `found` less the lines `rows` answer for, and the rows that answer for
/// none.
fn unlisted(mut found: Vec<(String, usize, String)>, rows: &[Row]) -> (Vec<String>, Vec<String>) {
    let mut gone = Vec::new();
    for (file, holds, why) in rows {
        assert!(!why.trim().is_empty(), "{file}: a row says why");
        match found
            .iter()
            .position(|(f, _, line)| f == file && line.contains(holds))
        {
            Some(at) => {
                found.remove(at);
            }
            None => gone.push(format!("{file}: {holds}")),
        }
    }
    let left = found
        .into_iter()
        .map(|(f, n, line)| format!("{f}:{n}: {line}"))
        .collect();
    (left, gone)
}

/// A file that sets a priority, before the cost of parsing it: every
/// place [`written`] starts from holds one of these.
static KEY: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r#""priority\\?"|\bpriority\s*[:=]"#).unwrap());

/// What one file spells and writes: its path, then [`words`] and
/// [`written`].
type Read = (String, Written, Written);

/// Every production `.rs` under `crates/` that spells an old word or sets
/// a priority, read once for both tests: parsed on several threads, since
/// every scoped gate runs this.
static RUST: LazyLock<Vec<Read>> = LazyLock::new(|| {
    let root = repo_root();
    let mut files = Vec::new();
    walk(
        &root.join("crates"),
        &["target", "node_modules", "tests"],
        &["rs"],
        &mut files,
    );
    assert!(files.len() > 500, "the walk read {} files", files.len());
    let rel = |path: &Path| -> String {
        let rel = path.strip_prefix(&root).expect("under the root");
        rel.to_string_lossy().into_owned()
    };
    let scan = |path: &PathBuf| -> Option<Read> {
        let rel = rel(path);
        let src = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{rel}: {e}"));
        if rel.starts_with(HANDLERS) || !(names_a_word(&src) || KEY.is_match(&src)) {
            return None;
        }
        let production =
            production_text(&src).unwrap_or_else(|e| panic!("{rel} does not parse: {e}"));
        let read = (rel, words(&production), written(&production));
        (!read.1.is_empty() || !read.2.is_empty()).then_some(read)
    };
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get().min(6));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut all: Vec<Read> = std::thread::scope(|s| {
        let each = || {
            let mut mine = Vec::new();
            while let Some(path) =
                files.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
            {
                mine.extend(scan(path));
            }
            mine
        };
        let running: Vec<_> = (0..workers).map(|_| s.spawn(each)).collect();
        running
            .into_iter()
            .flat_map(|t| t.join().expect("a scan thread"))
            .collect()
    });
    // A file whose crate declares it a test module is test code end to end.
    // Asked once per crate that holds a finding, by its own root.
    let crate_of = |rel: &str| rel.splitn(4, '/').take(3).collect::<Vec<_>>().join("/") + "/";
    let mut tests: HashMap<String, BTreeSet<PathBuf>> = HashMap::new();
    all.retain(|(rel, _, _)| {
        let of = crate_of(rel);
        let modules = tests.entry(of.clone()).or_insert_with(|| {
            let under = root.join(&of);
            let own: Vec<PathBuf> = files
                .iter()
                .filter(|f| f.starts_with(&under))
                .cloned()
                .collect();
            whole_file_test_modules(&own)
        });
        !modules.contains(&root.join(rel))
    });
    all.sort();
    all
});

#[test]
fn no_rust_writer_spells_a_legacy_priority_word() {
    let found = RUST
        .iter()
        .flat_map(|(f, words, _)| words.iter().map(|(n, t)| (f.clone(), *n, t.clone())))
        .collect();
    let (left, gone) = unlisted(found, &KEPT);
    assert!(
        left.is_empty(),
        "{} line(s) spell a word of the old priority enum. A writer names the band \
         (`critical` for urgent) or sends the number (100 for scheduled); a line that \
         writes no priority gets a row in KEPT saying what it is:\n  {}",
        left.len(),
        left.join("\n  ")
    );
    assert!(
        gone.is_empty(),
        "KEPT lists lines that are gone; drop their rows:\n  {}",
        gone.join("\n  ")
    );
}

#[test]
fn every_priority_word_a_rust_writer_sends_is_a_band() {
    let (mut found, mut bands) = (Vec::new(), 0);
    for (rel, _, written) in RUST.iter() {
        for (line, text) in written {
            match refused(text) {
                None => bands += 1,
                Some(why) => found.push((rel.clone(), *line, format!("{text:?}: {why}"))),
            }
        }
    }
    let (left, gone) = unlisted(found, &NOT_A_SETTING);
    assert!(
        left.is_empty(),
        "{} string(s) written as a priority are neither a band nor a number, so the door \
         refuses the packet and it is never filed:\n  {}",
        left.len(),
        left.join("\n  ")
    );
    assert!(
        gone.is_empty(),
        "NOT_A_SETTING lists lines that are gone; drop their rows:\n  {}",
        gone.join("\n  ")
    );
    // The scan reads what it claims to, the handlers left out.
    assert!(bands >= 25, "only {bands} written priorities were read");
}

/// A line of a script or a row that sets a priority to an old word: the
/// key, any closing quotes, `:` or `=`, any opening quotes, the word.
static SETS_A_WORD: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(&format!(
        r#"(?i)priority["'\\\]]*\s*[:=]=?\s*["'\\]*({})\b"#,
        LEGACY.join("|")
    ))
    .unwrap()
});

fn sets_a_word(line: &str) -> bool {
    let code = line.trim_start();
    !["#", "//", "*", "/*"].iter().any(|c| code.starts_with(c)) && SETS_A_WORD.is_match(line)
}

#[test]
fn the_writers_outside_rust_that_still_send_a_legacy_word_are_these() {
    let root = repo_root();
    let mut files = Vec::new();
    for tree in ["infra", "examples", "apps", "libs"] {
        walk(
            &root.join(tree),
            &["target", "node_modules", "dist", "build", "tests"],
            &[
                "sh", "py", "toml", "yaml", "yml", "json", "js", "mjs", "ts", "svelte",
            ],
            &mut files,
        );
    }
    let mut found = Vec::new();
    for path in &files {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if [".test.", ".spec.", "_test."]
            .iter()
            .any(|t| name.contains(t))
        {
            continue;
        }
        let rel = path.strip_prefix(&root).expect("under the root");
        let rel = rel.to_string_lossy().into_owned();
        let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{rel}: {e}"));
        let text = String::from_utf8_lossy(&bytes);
        found.extend(
            text.lines()
                .enumerate()
                .filter(|(_, line)| sets_a_word(line))
                .map(|(i, line)| (rel.clone(), i + 1, line.trim().to_string())),
        );
    }
    let (left, gone) = unlisted(found, &PENDING);
    assert!(
        left.is_empty(),
        "these lines set a priority to a word of the old enum; name the band (`critical`) \
         or send the number:\n  {}",
        left.join("\n  ")
    );
    assert!(
        gone.is_empty(),
        "PENDING lists lines that are gone; drop their rows:\n  {}",
        gone.join("\n  ")
    );
}

/// The thirteen shapes review 7d4af12f tried, each with the word in place
/// of `WORD`. The first scan saw three.
const SHAPES: [(&str, &str); 13] = [
    ("a body's key", r#"let b = json!({ "priority": "WORD", });"#),
    (
        "a one-line if",
        r#"let level = if two { "WORD" } else { "standard" }; json!({"priority": level});"#,
    ),
    (
        "a match arm",
        "let level = match n { 2 => \"WORD\", _ => \"standard\", }; json!({\"priority\": level});",
    ),
    (
        "a const",
        r#"const LEVEL: &str = "WORD"; json!({"priority": LEVEL});"#,
    ),
    (
        "a word alone on its line",
        "json!({\n    \"priority\": if two {\n        \"WORD\"\n    } else { \"high\" },\n});",
    ),
    (
        "an into key",
        r#"map.insert("priority".into(), "WORD".into());"#,
    ),
    (
        "a to_string key",
        r#"map.insert("priority".to_string(), json!("WORD"));"#,
    ),
    (
        "Value::String",
        r#"body["priority"] = Value::String("WORD".into());"#,
    ),
    ("an indexed set", r#"body["priority"] = "WORD".into();"#),
    (
        "a struct field",
        r#"let f = Filing { priority: "WORD".into(), };"#,
    ),
    (
        "an escaped format",
        r#"let b = format!("{{\"priority\":\"WORD\"}}");"#,
    ),
    (
        "a key and value on two lines",
        "json!({\n    \"priority\":\n        \"WORD\",\n});",
    ),
    ("a raw body", r##"send(r#"{"priority": "WORD"}"#);"##),
];

fn body(shape: &str, word: &str) -> String {
    let src = format!("fn f() {{\n    {}\n}}\n", shape.replace("WORD", word));
    production_text(&src).expect("the shape is Rust")
}

/// Every shape is seen, with an old word (both rules), a capitalised one,
/// and a misspelt band (the second); a band is quiet in each.
#[test]
fn each_shape_a_word_is_written_in_is_seen() {
    for (name, shape) in SHAPES {
        let bad = |word: &str| -> Vec<String> {
            written(&body(shape, word))
                .into_iter()
                .map(|(_, text)| text)
                .filter(|text| refused(text).is_some())
                .collect()
        };
        for word in ["urgent", "emergency", "scheduled", "Urgent"] {
            assert_eq!(words(&body(shape, word)).len(), 1, "{name}: {word}");
            assert_eq!(bad(word), [word], "{name}");
        }
        assert_eq!(bad("critcal"), ["critcal"], "{name}");
        for band in ["critical", "high", "standard", "100"] {
            assert_eq!(words(&body(shape, band)), [], "{name}: {band}");
            assert!(bad(band).is_empty(), "{name}: {band}");
        }
    }
}

/// What reads, names or compares a priority, a test, and a comment are
/// not writes; what follows a test module is read, on its own line.
#[test]
fn what_writes_no_priority_is_quiet() {
    for quiet in [
        r#"g(); // "priority": "urgent""#,
        r#"let p = on_wire(&row["priority"]).unwrap_or(Priority::Standard);"#,
        r#"json!({ "priority": on_wire(&pred["other"]) });"#,
        r#"let d = json!({ "discipline": ["priority", "age"] });"#,
        r#"let priority = if kind == "chore" { "standard" } else { "high" };"#,
        r#"json!({ "priority": filing.priority, "why": "loud" });"#,
        r#"("priority", sent.priority != existing.priority);"#,
    ] {
        let src = body(quiet, "");
        assert_eq!(words(&src), [], "{quiet}");
        let said: Vec<_> = written(&src)
            .into_iter()
            .filter(|(_, text)| refused(text).is_some())
            .collect();
        assert_eq!(said, [], "{quiet}");
    }
    let write = body(SHAPES[0].1, "urgent");
    let around =
        production_text(&format!("#[cfg(test)]\nmod t {{\n{write}\n}}\n{write}")).expect("parses");
    let lines: Vec<usize> = words(&around).into_iter().map(|(n, _)| n).collect();
    assert_eq!(lines, [8], "the write after the module, on its own line");
    assert_eq!(written(&around), [(8, "urgent".to_string())]);
}

/// The lines the script leg sees, and a row that answers for nothing.
#[test]
fn a_script_line_is_seen_and_a_stale_row_is_named() {
    for seen in [
        r#"printf '{"status":"open","priority":"urgent"}'"#,
        r#"    {kind:"x", priority:"urgent", tags:[]}"#,
        "local n=0 priority=urgent since",
        r#"args = { priority = "\"scheduled\"" }"#,
        "assert b['priority']=='urgent'",
        "priority: Emergency",
    ] {
        assert!(sets_a_word(seen), "{seen}");
    }
    for quiet in [
        r#"# "priority":"urgent""#,
        r#""priority":"critical""#,
        "urgent = 800",
        "priorityRankOr(a.priority, 'scheduled')",
    ] {
        assert!(!sets_a_word(quiet), "{quiet}");
    }
    let row: Row = ("a.sh", "priority=urgent", "why");
    let line = |n| ("a.sh".to_string(), n, "priority=urgent".to_string());
    assert_eq!(unlisted(vec![line(3)], &[row]), (vec![], vec![]));
    // One row answers for one line, and a second writer is named.
    assert_eq!(
        unlisted(vec![line(3), line(9)], &[row]).0,
        ["a.sh:9: priority=urgent"]
    );
    assert_eq!(unlisted(vec![], &[row]).1, ["a.sh: priority=urgent"]);
}
