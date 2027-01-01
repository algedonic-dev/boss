//! The evidence repair door moves no key a reader takes off a packet in
//! place (backlog 4f8783fb, review 384cd606; the reasoning, and what no
//! test here can hold, are `boss_jobs::read_in_place`'s).
//!
//! WHY. With no key named, the door would have moved `handoff` off a
//! live work-session, and `boss orient` would have read a file reference
//! where the handoff stood. A run nobody named keys for now moves only a
//! value whose name carries a date or an id, so what this holds is that
//! no reader spells such a name:
//!
//! - WHOLE: a quoted word, or `metadata.<word>`, of that shape in
//!   production source is held by the door, or is listed as no key.
//! - BY ITS FIXED PART: a quoted `some_words_`, alone or before a `{` or
//!   `$`, is how source builds or matches such a name. It is a family the
//!   door holds, or is listed as one nobody reads back.
//!
//! And the inventory keeps up with its readers: a family or key it lists
//! that production source no longer spells is named.
//!
//! WHAT IT DOES NOT HOLD: a name matched by a regex, a suffix or a split,
//! or assembled from parts with no underscore; SQL; a fixed name (an
//! operator must name one for the door to move it).
//!
//! tree-wide pin — it scans a tree no changed-file map can attribute to
//! this crate, so every scoped gate runs it whatever its scope.
//!
//! pre-flight pin — red in 2 of the 595 builder pre-flights read on
//! 2026-12-29, so `infra/gate.sh --lint` runs it too (backlog 46e496d6).

use boss_jobs::read_in_place::{FAMILIES, KEYS, is_one_off, is_read};
use boss_testing::production_source::{production_text, whole_file_test_modules, without_comments};
use boss_testing::repo_root;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Fixed parts that name no key a reader takes off a packet, and why.
const NOT_READ: &[(&str, &str)] = &[
    ("agent_", "a step's declaration of its run"),
    (
        "cluster_recovery_",
        "a receipt, compared as it is written and never after",
    ),
    ("cohort_", "a label in a gate storage reading"),
    ("f_", "a shell variable's name"),
    ("gho_", "the prefix GitHub puts on a token"),
    ("ghp_", "the prefix GitHub puts on a token"),
    ("ghr_", "the prefix GitHub puts on a token"),
    ("ghs_", "the prefix GitHub puts on a token"),
    ("ghu_", "the prefix GitHub puts on a token"),
    ("github_pat_", "the prefix GitHub puts on a token"),
    ("id_", "a simulator field's name"),
    ("orphan_", "a label in a volume reading"),
    ("outcome_", "a step's field, one per format"),
    ("outgoing_pod_", "a fact a converge writes on its run"),
    (
        "peer_message_",
        "a note boss factory writes and nothing reads back",
    ),
    ("pg_", "how Postgres names its own schemas"),
    ("policy_floor_", "a fact a converge writes on its run"),
    ("postgres_", "a fact a converge writes on its run"),
    (
        "proof_probe_registration_",
        "a record boss prove writes and nothing reads back",
    ),
    ("read_", "a label in a volume reading"),
    ("recovered_", "an entry's kind in a launch journal on disk"),
    ("render_", "a credential render's record"),
    ("reoffer_receipt_", "a step's mark"),
    ("requisitions_", "how Postgres names a table's constraints"),
    ("roll_", "a fact a converge writes on its run"),
    (
        "session_start_",
        "a record the session start writes and nothing reads back",
    ),
    ("test_", "how a Python test names its file"),
    ("waits_on_", "fields inside proof_attempt, which is held"),
];

/// One-off-shaped words that are not metadata keys.
const NOT_KEYS: &[(&str, &str)] = &[("id_ed25519", "ssh's key file name")];

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries =
        std::fs::read_dir(dir).unwrap_or_else(|e| panic!("cannot list {}: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("a directory entry").path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if path.is_dir() {
            // A build's output, and the trees that hold only tests.
            if !["target", "node_modules", "dist", "tests", "fixtures"].contains(&name) {
                walk(&path, out);
            }
        } else if path.is_file() {
            out.push(path);
        }
    }
}

/// Is this file read: production source in a language that reads packets?
/// The dev doors carry no extension.
fn scanned(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or("");
    let test = name.contains(".test.")
        || name.contains(".spec.")
        || name.starts_with("test_")
        || name.ends_with("_test.py")
        || name.ends_with("_tests.py");
    let source = [".rs", ".ts", ".svelte", ".js", ".sh", ".py"]
        .iter()
        .any(|ext| name.ends_with(ext));
    !test && (source || (rel.starts_with("infra/dev/") && !name.contains('.')))
}

/// The file as production code, its comments gone.
fn code(rel: &str, src: &str) -> String {
    if rel.ends_with(".rs") {
        let text = production_text(src).unwrap_or_else(|e| panic!("{rel} does not parse: {e}"));
        return without_comments(&text);
    }
    uncommented(src)
}

fn rel(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).expect("under the root");
    rel.to_string_lossy().into_owned()
}

/// Without its whole-line comments only: a `#` or `//` inside a line may
/// be data.
fn uncommented(src: &str) -> String {
    src.lines()
        .filter(|line| {
            let line = line.trim_start();
            !["#", "//", "*", "/*"].iter().any(|c| line.starts_with(c))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether `path` is Rust test code end to end, as its crate declares it.
fn is_test_module(root: &Path, path: &Path, files: &[PathBuf]) -> bool {
    let Some(crate_dir) = path
        .ancestors()
        .find(|dir| dir.parent().and_then(Path::parent) == Some(&root.join("crates")))
    else {
        return false;
    };
    let siblings: Vec<PathBuf> = files
        .iter()
        .filter(|f| f.starts_with(crate_dir) && f.extension().is_some_and(|x| x == "rs"))
        .cloned()
        .collect();
    whole_file_test_modules(&siblings).contains(path)
}

/// What one file spells: one-off names whole, and fixed parts.
struct Spelled {
    whole: BTreeSet<String>,
    parts: BTreeSet<String>,
}

impl Spelled {
    fn is_empty(&self) -> bool {
        self.whole.is_empty() && self.parts.is_empty()
    }
}

struct Scan {
    whole: regex::Regex,
    part: regex::Regex,
}

impl Scan {
    fn new() -> Self {
        let re = |p: &str| regex::Regex::new(p).expect("the pattern compiles");
        Self {
            whole: re(
                r#"(?:["'`]|metadata\??\.)([a-z][A-Za-z0-9]*(?:[_-][A-Za-z0-9]+)+)(?:["'`]|\W)"#,
            ),
            part: re(r#"["'`]([a-z][a-z0-9]*(?:_[a-z0-9]+)*_)(?:\\?["'`]|\{|\$)"#),
        }
    }

    fn of(&self, code: &str) -> Spelled {
        // Only a line that could match is matched: unoptimised, the
        // patterns over the whole tree are most of a minute.
        let lines = |could: &dyn Fn(&str) -> bool, re: &regex::Regex| -> BTreeSet<String> {
            code.lines()
                .filter(|line| could(line))
                .flat_map(|line| re.captures_iter(line).map(|c| c[1].to_string()))
                .collect()
        };
        let word = |line: &str| line.contains('_') && line.bytes().any(|b| b.is_ascii_digit());
        Spelled {
            whole: lines(&word, &self.whole)
                .into_iter()
                .filter(|w| w.contains('_') && is_one_off(w))
                .collect(),
            parts: lines(
                &|line| {
                    ["_\"", "_'", "_`", "_{", "_$", "_\\"]
                        .iter()
                        .any(|e| line.contains(e))
                },
                &self.part,
            ),
        }
    }
}

#[test]
fn the_repair_door_moves_no_key_a_reader_spells() {
    let root = repo_root();
    let mut files = Vec::new();
    for tree in ["crates", "apps", "infra"] {
        walk(&root.join(tree), &mut files);
    }
    let scan = Scan::new();
    let mut whole: BTreeMap<String, Vec<&PathBuf>> = BTreeMap::new();
    let mut parts: BTreeMap<String, Vec<&PathBuf>> = BTreeMap::new();
    let mut unseen: BTreeSet<&str> = KEYS.iter().copied().collect();
    let mut read = 0;
    for path in &files {
        let rel = rel(&root, path);
        if !scanned(&rel) || rel == "crates/core/boss-jobs/src/read_in_place.rs" {
            continue;
        }
        let src = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{rel}: {e}"));
        read += 1;
        unseen.retain(|key| !src.contains(key));
        // Parsing every file costs most of a minute; only one whose text
        // could spell such a name is parsed, its test code dropped.
        if scan.of(&src).is_empty() {
            continue;
        }
        let found = scan.of(&code(&rel, &src));
        for w in found.whole {
            whole.entry(w).or_default().push(path);
        }
        for p in found.parts {
            parts.entry(p).or_default().push(path);
        }
    }
    assert!(read > 1_000, "the walk read {read} files");

    let listed = |list: &[(&str, &str)], w: &str| list.iter().any(|(k, _)| *k == w);
    // A whole-file test module is declared by its crate, so only a name
    // nothing accounts for costs the parse of one.
    let loose = |found: &BTreeMap<String, Vec<&PathBuf>>, known: &dyn Fn(&str) -> bool| {
        found
            .iter()
            .filter(|(w, _)| !known(w))
            .flat_map(|(w, paths)| paths.iter().map(move |p| (w, *p)))
            .filter(|(_, p)| !is_test_module(&root, p, &files))
            .map(|(w, p)| format!("{}: {w}", rel(&root, p)))
            .collect::<Vec<_>>()
    };
    let unheld = loose(&whole, &|w| is_read(w) || listed(NOT_KEYS, w));
    assert!(
        unheld.is_empty(),
        "these names carry a date or an id, so the evidence repair door would move them off a \
         packet unasked, and this source spells them. Hold one that is read in place in \
         boss_jobs::read_in_place; list any other in NOT_KEYS:\n  {}",
        unheld.join("\n  ")
    );
    // A fixed part is held when the one-off names built from it are.
    let unheld = loose(&parts, &|p| {
        is_read(&format!("{p}20261201T090000Z")) || listed(NOT_READ, p)
    });
    assert!(
        unheld.is_empty(),
        "source builds or matches a name from each of these fixed parts. If it is a packet's \
         metadata key and something reads its value in place, hold the family in \
         boss_jobs::read_in_place; list any other in NOT_READ:\n  {}",
        unheld.join("\n  ")
    );
    let spelled = |found: &BTreeMap<String, Vec<&PathBuf>>, k: &str| found.contains_key(k);
    let gone: Vec<&str> = unseen
        .into_iter()
        .chain(FAMILIES.iter().copied().filter(|f| !spelled(&parts, f)))
        .chain(
            NOT_READ
                .iter()
                .map(|(p, _)| *p)
                .filter(|p| !spelled(&parts, p)),
        )
        .chain(
            NOT_KEYS
                .iter()
                .map(|(w, _)| *w)
                .filter(|w| !spelled(&whole, w)),
        )
        .collect();
    assert!(
        gone.is_empty(),
        "no production source spells these now; drop them: {gone:?}"
    );
}

/// The scan sees each way a reader spells a one-off name, and neither a
/// comment, a test nor a fixed name.
#[test]
fn the_scan_sees_a_new_reader_and_not_a_comment_or_a_test() {
    let scan = Scan::new();
    let seen = |rel: &str, src: &str| {
        let s = scan.of(&code(rel, src));
        (
            s.whole.into_iter().collect::<Vec<_>>(),
            s.parts.into_iter().collect::<Vec<_>>(),
        )
    };
    let rust = |line: &str| format!("fn f() {{\n    {line}\n}}\n");
    for line in [
        r#"md.get("ruling_20261201");"#,
        r#"let v = &md["ruling_20261201"];"#,
    ] {
        assert_eq!(seen("a.rs", &rust(line)).0, ["ruling_20261201"], "{line}");
    }
    for (rel, line) in [
        ("a.ts", "const v = job.metadata.ruling_20261201;"),
        ("a.ts", "const v = job.metadata?.['ruling_20261201'];"),
        ("a.py", "v = job['metadata']['ruling_20261201']"),
    ] {
        assert_eq!(seen(rel, line).0, ["ruling_20261201"], "{line}");
    }
    for line in [
        r#"keys.filter(|k| k.starts_with("ruling_"));"#,
        r#"md.get(&format!("ruling_{day}"));"#,
        r#"k.strip_prefix("ruling_");"#,
    ] {
        assert_eq!(seen("a.rs", &rust(line)).1, ["ruling_"], "{line}");
    }
    for (rel, line) in [
        ("a.ts", "const v = md[`ruling_${day}`];"),
        ("a.ts", "keys.filter((k) => k.startsWith('ruling_'));"),
        (
            "a.sh",
            r#"jq '.metadata | with_entries(select(.key | startswith("ruling_")))'"#,
        ),
    ] {
        assert_eq!(seen(rel, line).1, ["ruling_"], "{line}");
    }
    let nothing = (Vec::<String>::new(), Vec::<String>::new());
    for (rel, src) in [
        (
            "a.rs",
            rust(r#"g(); // md.get("ruling_20261201"), "ruling_""#),
        ),
        (
            "a.rs",
            format!("#[cfg(test)]\nmod t {{\n{}}}\n", rust(r#"g("ruling_");"#)),
        ),
        ("a.sh", "  # startswith(\"ruling_\")".to_string()),
        ("a.rs", rust(r#"md.get("ruling");"#)),
    ] {
        assert_eq!(seen(rel, &src), nothing, "{src}");
    }
    assert!(is_one_off("ruling_20261201") && !is_read("ruling_20261201"));
}
