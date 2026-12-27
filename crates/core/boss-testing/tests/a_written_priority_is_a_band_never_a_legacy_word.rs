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
//! And in every other file of the trees [`OUTSIDE`] names, the TOML and
//! JSON under `crates/` among them, an old word that stands as a value
//! ([`A_VALUE`] lists the shapes) stands on exactly the lines
//! [`KEPT_OUTSIDE`] lists. Like rule 1 it does not ask how the word reaches
//! the key: the first script scan wanted a colon or an equals sign after
//! `priority`, and missed `--priority urgent` and `${1:-urgent}` (review
//! 7019ad8e F1 of car e901de87). A listed line that has gone fails too.
//!
//! WHAT IT DOES NOT SEE: a word assembled at run time, or one of several in
//! a string (`"urgent,emergency"`, how three watch rules name the bands
//! they read); a MISSPELLED band handed to a function (`unwrap_or`
//! included), since 2 follows no call, though 1 sees an old word there; a
//! misspelled band outside Rust; a bare `scheduled` handed to a shell
//! command that says no `priority` beside it; and what lies under a
//! `tests/` directory or in a Markdown file.
//!
//! tree-wide pin — it scans trees no changed-file map can attribute to
//! this crate, so every scoped gate runs it whatever its scope.

use boss_testing::production_source::{production_text, whole_file_test_modules, without_comments};
use boss_testing::{create_dir, repo_root, scratch_dir, write_file};
use proc_macro2::{Delimiter, TokenStream, TokenTree};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

/// Where most alarms are written. A scan of their own read these until
/// 2026-12-26; this one says how many of its writes it found here.
const HANDLERS: &str = "crates/orchestrators/boss-dispatcher-handlers/src/";

/// The words of the closed enum that are not also a band's name.
/// `standard` is a band and stays.
const LEGACY: [&str; 3] = ["emergency", "urgent", "scheduled"];

/// One line that may hold an old word: its file, a text the line holds,
/// and why. Each row answers for one line.
type Row = (&'static str, &'static str, &'static str);

/// Production Rust that spells an old word and writes no priority with it.
/// The dispatcher's handlers need no row: on 2026-12-26 each of the lines
/// there that still spells one is test code.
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

/// Every file under `dir` whose kind (its extension, or nothing) `reads`.
fn walk(dir: &Path, skip: &[&str], reads: &dyn Fn(&str) -> bool, out: &mut Vec<PathBuf>) {
    let entries =
        std::fs::read_dir(dir).unwrap_or_else(|e| panic!("cannot list {}: {e}", dir.display()));
    for entry in entries {
        let entry = entry.expect("a directory entry");
        let path = entry.path();
        let kind = entry.file_type().expect("a file type");
        if kind.is_dir() {
            if !skip.iter().any(|s| path.ends_with(s)) {
                walk(&path, skip, reads, out);
            }
        } else if kind.is_file() && reads(kind_of(&path.to_string_lossy())) {
            out.push(path);
        }
    }
}

/// Lines of a file, by number.
type Written = Vec<(usize, String)>;

/// An old word after `priority` inside a longer string, as a command line
/// holds it: `--priority urgent`, `priority=urgent`. One mark between them
/// and no more, so that code is not one: `"priority": scheduled` names a
/// variable and `Priority::Urgent` a constant.
static IN_A_COMMAND: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(&format!(r"\bpriority[= ](?:{})\b", LEGACY.join("|"))).unwrap()
});

/// An old word between quotes: a literal of its own, or inside a string
/// that holds JSON or SQL, in any case (the wire refuses `Urgent` too); or
/// one in a command line, with no quotes of its own.
fn names_a_word(line: &str) -> bool {
    if IN_A_COMMAND.is_match(line) {
        return true;
    }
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
        &|kind| kind == "rs",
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
        if !(names_a_word(&src) || KEY.is_match(&src)) {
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
    let (mut found, mut bands, mut handlers) = (Vec::new(), 0, 0);
    for (rel, _, written) in RUST.iter() {
        for (line, text) in written {
            match refused(text) {
                None => {
                    bands += 1;
                    handlers += usize::from(rel.starts_with(HANDLERS));
                }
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
    // The scan reads what it claims to, the dispatcher's alarms among it.
    assert!(bands >= 60, "only {bands} written priorities were read");
    assert!(
        handlers >= 20,
        "only {handlers} of them are the dispatcher's; is it reading {HANDLERS}?"
    );
}

/// Every tree that can hold a writer; Rust under `crates/` is read above.
/// A tree that goes fails the walk.
const OUTSIDE: [&str; 8] = [
    "infra",
    "examples",
    "apps",
    "libs",
    "crates",
    ".forgejo",
    ".github",
    ".devcontainer",
];

/// File kinds that write no body: prose, lock files, images, fonts and
/// certificates. A kind nobody listed is READ: the list of kinds to read
/// that stood here left out the scripts with no extension
/// (`infra/dev/boss-api`), the units, `.jq` and `.sql`.
const UNREAD_KINDS: [&str; 7] = ["md", "lock", "png", "svg", "woff2", "pem", "gitignore"];

/// A line outside Rust where an old word stands as a value and writes no
/// packet's priority.
const KEPT_OUTSIDE: [Row; 22] = [
    (
        "infra/postgres/schema/03-jobs.sql",
        "'emergency', 'urgent', 'standard', 'scheduled'",
        "the first column's CHECK, in a migration already applied",
    ),
    (
        "infra/postgres/schema/07-content.sql",
        "IN ('normal','pinned','urgent')",
        "a bulletin's own priority, never a packet's",
    ),
    (
        "infra/postgres/schema/202609031700-credentials-are-registry-rows.sql",
        "rotation_policy IN ('on-demand', 'scheduled')",
        "a credential's rotation policy, not a priority",
    ),
    (
        "infra/postgres/schema/20261209061435-a-packets-priority-is-stored-as-its-number.sql",
        "WHEN 'emergency' THEN 900",
        "the migration that turned the words into numbers",
    ),
    (
        "infra/postgres/schema/20261209061435-a-packets-priority-is-stored-as-its-number.sql",
        "WHEN 'urgent' THEN 800",
        "the migration that turned the words into numbers",
    ),
    (
        "infra/postgres/schema/20261209061435-a-packets-priority-is-stored-as-its-number.sql",
        "WHEN 'scheduled' THEN 100",
        "the migration that turned the words into numbers",
    ),
    (
        "infra/lint/priority-is-read-through-its-reader.sh",
        "VARIANT='",
        "the lint that refuses a comparison with a word, naming what it refuses",
    ),
    (
        "infra/lint/priority-is-read-through-its-reader.sh",
        "VARIANT_FORMS+=",
        "the lint that refuses a comparison with a word, naming what it refuses",
    ),
    (
        "infra/lint/the-host-observer-watches-what-is-installed.sh",
        "urgent unit_unhealthy alarms on 2026-09-15",
        "a refusal's prose, on a line of its own inside a quoted string",
    ),
    (
        "infra/dev/dev-build.py",
        r#""scheduled": scheduled,"#,
        "the bytes Longhorn scheduled on a disk",
    ),
    (
        "infra/dev/dev-build.py",
        r#"gib(d["scheduled"])"#,
        "the bytes Longhorn scheduled on a disk",
    ),
    (
        "infra/step-plugins/sr-triage.js",
        "const PRIORITIES = [",
        "the choices of that step's own metadata field, never a packet's priority",
    ),
    (
        "infra/step-plugins/diagnostic-call.js",
        "field('Scheduled',",
        "a form label for a time",
    ),
    (
        "apps/web/src/jobs/priority.ts",
        "export const PRIORITY_WORDS = [",
        "the web's one reader, for rows recorded before 2026-12-13",
    ),
    (
        "apps/web/src/me/assignments.ts",
        "priorityRankOr(a.priority, 'scheduled')",
        "where an unknown priority sorts; nothing is written",
    ),
    (
        "apps/web/src/me/assignments.ts",
        "priorityRankOr(b.priority, 'scheduled')",
        "where an unknown priority sorts; nothing is written",
    ),
    (
        "apps/web/src/it/yard/human-needs.ts",
        "priorityRankOr(a.priority, 'scheduled')",
        "where an unknown priority sorts; nothing is written",
    ),
    (
        "apps/web/src/content/types.ts",
        "const BULLETIN_PRIORITIES = [",
        "a bulletin's own priority, never a packet's",
    ),
    (
        "apps/web/src/it/credentials/credentials.ts",
        "if (c.rotationPolicy === 'scheduled')",
        "a credential's rotation policy, not a priority",
    ),
    (
        "apps/web/src/it/credentials/credentials.ts",
        "['no interval for a scheduled rotation']",
        "a credential's rotation policy, not a priority",
    ),
    (
        "apps/web/src/it/credentials/credentials.ts",
        "['rotation policy unknown']",
        "a credential's rotation policy, not a priority",
    ),
    (
        "libs/web-kit/src/session/classify.ts",
        "department: 'emergency',",
        "the break-glass session's department",
    ),
];

/// The title of a protocol's first step, `scheduled` in every maintenance
/// protocol and in the train's: a step's name, one rule and not a row each.
fn titles_a_step(rel: &str, line: &str) -> bool {
    rel.starts_with("infra/platform/workflows/") && line.trim() == r#"title = "scheduled""#
}

/// Where an old word stands as a value on a line that is not Rust:
///   - alone between quotes or tags: `"urgent"`, `\"urgent\"`, `>urgent<`;
///   - bare after `=`, `:`, `:-` or `:=`: `level=urgent`, `${1:-urgent}`;
///     or closing a YAML line, after a colon or a dash;
///   - after `priority`, with nothing but marks between them:
///     `--priority urgent`, `--arg priority urgent`.
static A_VALUE: LazyLock<regex::Regex> = LazyLock::new(|| {
    let word = format!("(?:{})", LEGACY.join("|"));
    let shapes = [
        format!(r#"["'`>]{word}\\*["'`<]"#),
        format!(r"[=:]-?{word}(?:[^\w-]|$)"),
        format!(r"(?::|^\s*-)\s+{word}\s*$"),
        format!(r"priority\W+{word}\b"),
    ];
    regex::Regex::new(&format!("(?i){}", shapes.join("|"))).unwrap()
});

/// A shell command's bare argument, once the quoted strings are taken out:
/// `raise urgent "$title"`. `scheduled` is left out: it is an ordinary word
/// in the jq programs a script quotes over several lines.
static AN_ARGUMENT: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?i)(?:^|\s)(?:urgent|emergency)(?:[\s;)&|]|$)").unwrap());

static QUOTED: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r#""[^"]*"|'[^']*'"#).unwrap());

/// The same key naming a band: what the scan counts to say it read.
static NAMES_A_BAND: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?i)priority\W+(?:critical|high|standard)\b").unwrap());

/// What follows a file name's last dot, or nothing.
fn kind_of(rel: &str) -> &str {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    name.rsplit_once('.').map_or("", |(_, kind)| kind)
}

/// A line that is a comment whole, by the marks of its own kind of file:
/// `*) level=urgent ;;` is a shell arm and no comment, and `#` opens no
/// comment in TypeScript.
fn is_comment(kind: &str, line: &str) -> bool {
    let code = line.trim_start();
    let marks: &[&str] = match kind {
        "js" | "mjs" | "ts" | "svelte" | "css" | "html" | "rs" => &["//", "/*", "* ", "*/", "<!--"],
        "sql" => &["--"],
        "json" | "jsonl" => &[],
        _ => &["#"],
    };
    marks.iter().any(|m| code.starts_with(m))
}

fn stands_as_a_value(kind: &str, line: &str) -> bool {
    !is_comment(kind, line)
        && (A_VALUE.is_match(line)
            || (matches!(kind, "sh" | "")
                && AN_ARGUMENT.is_match(&QUOTED.replace_all(line, "\"\""))))
}

/// What the trees outside Rust hold: each line where an old word stands as
/// a value, every file read, and the kinds of file that name a band.
#[derive(Default)]
struct Outside {
    found: Vec<(String, usize, String)>,
    read: BTreeSet<String>,
    bands: BTreeSet<String>,
}

fn outside(root: &Path, trees: &[&str]) -> Outside {
    let mut files = Vec::new();
    for tree in trees {
        walk(
            &root.join(tree),
            &[
                "target",
                "node_modules",
                "__pycache__",
                "dist",
                "build",
                "tests",
            ],
            &|kind| !UNREAD_KINDS.contains(&kind),
            &mut files,
        );
    }
    let mut said = Outside::default();
    for path in &files {
        let rel = path.strip_prefix(root).expect("under the root");
        let rel = rel.to_string_lossy().into_owned();
        let kind = kind_of(&rel);
        let rust = kind == "rs" && rel.starts_with("crates/");
        let test = [".test.", ".spec.", "_test."];
        let name = rel.rsplit('/').next().unwrap_or(&rel);
        if rust || test.iter().any(|t| name.contains(t)) {
            continue;
        }
        let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{rel}: {e}"));
        for (i, line) in String::from_utf8_lossy(&bytes).lines().enumerate() {
            let lower = line.to_lowercase();
            if LEGACY.iter().any(|w| lower.contains(w))
                && stands_as_a_value(kind, line)
                && !titles_a_step(&rel, line)
            {
                said.found
                    .push((rel.clone(), i + 1, line.trim().to_string()));
            }
            if lower.contains("priority") && !is_comment(kind, line) && NAMES_A_BAND.is_match(line)
            {
                said.bands.insert(kind.to_string());
            }
        }
        said.read.insert(rel);
    }
    said
}

#[test]
fn no_writer_outside_rust_sends_a_legacy_priority_word() {
    let Outside { found, read, bands } = outside(&repo_root(), &OUTSIDE);
    let (left, gone) = unlisted(found, &KEPT_OUTSIDE);
    assert!(
        left.is_empty(),
        "{} line(s) outside Rust hold a word of the old priority enum as a value. A writer \
         names the band (`critical` for urgent) or sends the number (100 for scheduled); a \
         line that writes no priority gets a row in KEPT_OUTSIDE saying what it is:\n  {}",
        left.len(),
        left.join("\n  ")
    );
    assert!(
        gone.is_empty(),
        "KEPT_OUTSIDE lists lines that are gone; drop their rows:\n  {}",
        gone.join("\n  ")
    );
    // Nothing found is a pass only where the scan reads: a script, a rule
    // row and a page each write a band today, and each file below stands
    // for a place the scan before 2026-12-26 never opened.
    for kind in ["sh", "toml", "ts"] {
        assert!(
            bands.contains(kind),
            "no .{kind} line that names a band was read; is the scan reading those files?"
        );
    }
    for file in [
        "crates/core/boss-jobs/seeds/step_types.toml",
        "crates/core/boss-jobs/src/moves/dispatch/native-agent-run-v8.json",
        "infra/dev/boss-api",
    ] {
        assert!(read.contains(file), "the scan did not read {file}");
    }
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
    // A command line in a string has no quotes round its word.
    for seen in ["job file --priority urgent", "?priority=scheduled"] {
        assert_eq!(words(&body(&format!("run({seen:?});"), "")).len(), 1);
    }
    let write = body(SHAPES[0].1, "urgent");
    let around =
        production_text(&format!("#[cfg(test)]\nmod t {{\n{write}\n}}\n{write}")).expect("parses");
    let lines: Vec<usize> = words(&around).into_iter().map(|(n, _)| n).collect();
    assert_eq!(lines, [8], "the write after the module, on its own line");
    assert_eq!(written(&around), [(8, "urgent".to_string())]);
}

/// The shapes a writer outside Rust can take, each with a kind of file it
/// is written in and the word in place of `WORD`. The scan before
/// 2026-12-26 saw the first five and the last.
const SHAPES_OUTSIDE: [(&str, &str); 24] = [
    ("sh", r#"printf '{"status":"open","priority":"WORD"}'"#),
    ("jq", r#"    {kind:"x", priority:"WORD", tags:[]}"#),
    ("sh", "local n=0 priority=WORD since"),
    ("toml", r#"args = { priority = "\"WORD\"" }"#),
    ("yaml", "priority: WORD"),
    // A command line: no colon and no equals sign.
    ("sh", "boss job file --kind backlog-item --priority WORD"),
    ("sh", "jq -n --arg priority WORD '{priority: $priority}'"),
    ("sh", r#"jq -n --argjson priority '"WORD"' '.'"#),
    (
        "service",
        "ExecStart=/usr/bin/boss job file --priority WORD",
    ),
    ("yaml", r#"args: ["--priority", "WORD"]"#),
    ("yaml", "    - WORD"),
    // A default, and a name that is not `priority`.
    ("sh", r#"file_it "${1:-WORD}""#),
    ("sh", r#": "${LEVEL:=WORD}""#),
    ("sh", "level=WORD"),
    ("sh", r#"    *) level="WORD" ;;"#),
    ("sh", "    *) level=WORD ;;"),
    ("yaml", "      level: WORD"),
    ("py", r#"def raise_it(title, level="WORD"):"#),
    ("ts", "const level = hot ? 'WORD' : 'standard';"),
    ("js", "  #level = 'WORD';"),
    ("svelte", "<option>WORD</option>"),
    // A pair, a value on the line after its key, and a body inside SQL.
    ("py", r#"body.update([("priority", "WORD")])"#),
    ("json", r#"    "WORD""#),
    ("sql", r#"VALUES ('jobs.spawn', '{"priority": "WORD"}')"#),
];

#[test]
fn each_shape_a_word_takes_outside_rust_is_seen() {
    for (kind, shape) in SHAPES_OUTSIDE {
        for word in ["urgent", "emergency", "scheduled", "Urgent"] {
            let line = shape.replace("WORD", word);
            assert!(stands_as_a_value(kind, &line), ".{kind}: {line}");
        }
        for band in ["critical", "high", "standard", "100"] {
            let line = shape.replace("WORD", band);
            assert!(!stands_as_a_value(kind, &line), ".{kind}: {line}");
        }
    }
    // A bare argument, in a script with an extension and one without.
    for kind in ["sh", ""] {
        for seen in [r#"raise urgent "$title""#, "level=$(pick emergency)"] {
            assert!(stands_as_a_value(kind, seen), ".{kind}: {seen}");
        }
        assert!(!stands_as_a_value(
            kind,
            r#"raise critical "is urgent now""#
        ));
    }
    for (kind, quiet) in [
        ("sh", r#"# "priority":"urgent""#),
        ("ts", "// priority: 'urgent'"),
        ("sql", "-- priority 'urgent'"),
        ("sh", r#"echo "files an urgent alarm once a day""#),
        ("toml", "urgent = 800"),
        ("toml", r#"kind = "emergency-merge""#),
        ("css", ".bulletin-urgent { color: red; }"),
        ("ts", "urgent: urgentIn(rows),"),
    ] {
        assert!(!stands_as_a_value(kind, quiet), ".{kind}: {quiet}");
    }
}

/// A writer planted in each place, read by the walk the tree itself is
/// read by; and what that walk leaves out on purpose.
#[test]
fn a_writer_planted_outside_rust_is_found() {
    let root = scratch_dir("a-planted-priority-writer");
    let plant = |rel: &str, body: &str| {
        let path = root.join(rel);
        create_dir(path.parent().expect("a parent"));
        write_file(&path, body);
    };
    let planted = [
        (
            ".forgejo/workflows/a.yml",
            "\n\n  run: x --priority urgent\n",
        ),
        ("crates/core/a/seeds/a.toml", "\n\npriority = \"urgent\"\n"),
        (
            "crates/core/a/src/a.json",
            "{\n \"priority\":\n  \"urgent\"}",
        ),
        ("infra/a.service", "\n\nExecStart=boss --priority urgent\n"),
        ("infra/a.unheard-of", "\n\npriority: urgent\n"),
        ("infra/dev/a.sh", "\n\nboss job file --priority urgent\n"),
        ("infra/dev/tool", "#!/bin/sh\n\nraise urgent now\n"),
        ("infra/platform/rules/a.toml", "\n\ntitle = \"scheduled\"\n"),
    ];
    let left_out = [
        ("crates/core/a/src/a.rs", "const W: &str = \"urgent\";"),
        ("crates/core/a/tests/a.json", "{\"priority\":\"urgent\"}"),
        ("infra/a.md", "priority: urgent"),
        ("infra/dev/a.test.ts", "const priority = 'urgent';"),
        ("infra/platform/workflows/a.toml", "title = \"scheduled\""),
    ];
    for (rel, body) in planted.iter().chain(&left_out) {
        plant(rel, body);
    }
    let mut found: Vec<(String, usize)> = outside(&root, &["crates", "infra", ".forgejo"])
        .found
        .into_iter()
        .map(|(file, line, _)| (file, line))
        .collect();
    found.sort();
    let wanted: Vec<(String, usize)> = planted.iter().map(|(f, _)| (f.to_string(), 3)).collect();
    assert_eq!(found, wanted);
}

/// One row answers for one line, and a row that answers for none is named.
#[test]
fn a_stale_row_and_a_second_writer_are_named() {
    let row: Row = ("a.sh", "priority=urgent", "why");
    let line = |n| ("a.sh".to_string(), n, "priority=urgent".to_string());
    assert_eq!(unlisted(vec![line(3)], &[row]), (vec![], vec![]));
    assert_eq!(
        unlisted(vec![line(3), line(9)], &[row]).0,
        ["a.sh:9: priority=urgent"]
    );
    assert_eq!(unlisted(vec![], &[row]).1, ["a.sh: priority=urgent"]);
}
