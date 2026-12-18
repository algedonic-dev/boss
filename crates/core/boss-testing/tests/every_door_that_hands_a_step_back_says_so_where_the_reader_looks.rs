//! tree-wide pin — every door that puts a claimed step back to `ready` says so where the reader of a nomination looks.
//!
//! Backlog 6b33e3d6. Whether a step's nomination is used is one reading,
//! `boss_jobs::step_release::standing_nomination`, and it can answer only
//! from the records it knows (`step_release::CLAIM_ENDED_RECORDS`, beside
//! the hand release). The urgent watch wrote `released_unrun`, which
//! neither reader of the day listed, so four returned builds stood ready
//! and nobody's behind a nomination a claim had already used.
//!
//! So the doors are a roster: each place in the tree that sends a step
//! back to `ready` is named here with the record it leaves, or with why it
//! ends no claim a nomination could have been used by. A new one fails
//! this test by file and line until it says which it is. The keys a
//! reclaim RULE names are data, held to the same list by
//! `every_record_a_reclaim_rule_writes_can_spend_a_nomination`
//! (boss-dispatcher-handlers); the web page's Release is held to the CLI's
//! record by `apps/web/src/steps/holder.test.ts`.

use boss_jobs::station_queue::{RETURNED_FOR_CHANGES, RETURNED_FOR_RED};
use boss_jobs::step_release::{
    CLAIM_ENDED_RECORDS, EXECUTOR_REFUSED, KEY, RECLAIMED, RELEASED_ON_RUN_CLOSE, RELEASED_UNRUN,
};
use boss_testing::repo_root;
use regex::Regex;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// What a door that writes `ready` leaves for the reader.
enum Says {
    /// It releases a claim, and records that under these keys.
    Records(&'static [&'static str]),
    /// It ends no claim the reader has to know of, and why.
    EndsNone(&'static str),
}

use Says::{EndsNone, Records};

/// Every file that writes a step back to `ready`, how many times it spells
/// that, and what it says.
const DOORS: &[(&str, usize, Says)] = &[
    (
        "apps/web/src/steps/holder.ts",
        1,
        // The page's Release, the CLI's record key for key.
        Records(&[KEY]),
    ),
    (
        "crates/core/boss-jobs/src/car.rs",
        1,
        EndsNone("a car's own gate step, whose holder is a gate-run and never a nominee"),
    ),
    (
        "crates/core/boss-jobs/src/car_qualification.rs",
        1,
        EndsNone("the state a conditional completion expects, not one it writes"),
    ),
    // `return-claim`, which refuses a record under any key not in
    // CLAIM_ENDED_RECORDS (`ClaimReturn::valid`).
    (
        "crates/core/boss-jobs/src/http/steps.rs",
        1,
        Records(&CLAIM_ENDED_RECORDS),
    ),
    (
        "crates/orchestrators/boss-cli/src/dispatch.rs",
        1,
        Records(&[KEY]),
    ),
    (
        "crates/orchestrators/boss-cli/src/dispatch_started.rs",
        1,
        EndsNone("a run's own `building` step, handed back still held by its nominee"),
    ),
    // The body, and `boss step release` sending it.
    (
        "crates/orchestrators/boss-cli/src/steps.rs",
        2,
        Records(&[KEY]),
    ),
    // `return_build`, which the dock red's return shares.
    (
        "crates/orchestrators/boss-dispatcher-handlers/src/handlers/jobs_changes_return_the_build.rs",
        1,
        Records(&[RETURNED_FOR_CHANGES, RETURNED_FOR_RED]),
    ),
    (
        "crates/orchestrators/boss-dispatcher-handlers/src/handlers/jobs_receipt_overdue.rs",
        1,
        EndsNone("the state a conditional nomination expects, not one it writes"),
    ),
    // The status PUT's body, for the handlers that still send it. The
    // closed-run release and the dead-run reclaim send `return-claim`.
    (
        "crates/orchestrators/boss-dispatcher-handlers/src/handlers/jobs_reclaim_abandoned_step.rs",
        1,
        Records(&[RELEASED_ON_RUN_CLOSE, RECLAIMED]),
    ),
    (
        "crates/orchestrators/boss-dispatcher-handlers/src/handlers/jobs_release_executor_refused.rs",
        1,
        Records(&[EXECUTOR_REFUSED]),
    ),
    (
        "crates/orchestrators/boss-dispatcher-handlers/src/handlers/jobs_return_stranded_review.rs",
        1,
        EndsNone(
            "its one merge takes the review's nomination off, or writes a fresh one, before the \
             step moves",
        ),
    ),
    (
        "crates/orchestrators/boss-dispatcher-handlers/src/handlers/jobs_urgent_item_watch.rs",
        1,
        Records(&[RELEASED_UNRUN]),
    ),
];

/// A step body naming the state `ready`, or a call of one of the two
/// functions that answer one.
fn writes_ready() -> Regex {
    Regex::new(
        r#"release_put\(\)|release_status\(\)|\bstatus["']?\s*:\s*(?:["']ready["']|WAITING\w*)"#,
    )
    .unwrap()
}

/// A file's code ahead of its test module, whose fixtures spell stored
/// rows. Only a `#[cfg(test)]` on a `mod` ends it: one on a helper does
/// not hide the code below.
fn code(text: &str) -> &str {
    let tests =
        Regex::new(r"(?m)^#\[cfg\(test\)\]\n(?:(?:#\[|//).*\n)*(?:pub(?:\([^)]*\))? )?mod \w+ \{")
            .unwrap();
    tests.find(text).map_or(text, |m| &text[..m.start()])
}

/// The lines of `text` that write a step `ready`.
fn sites(text: &str) -> Vec<(usize, String)> {
    let ready = writes_ready();
    code(text)
        .lines()
        .enumerate()
        .filter(|(_, l)| !l.trim_start().starts_with("//") && !l.contains("fn "))
        .filter(|(_, l)| ready.is_match(l))
        .map(|(i, l)| (i + 1, l.trim().to_string()))
        .collect()
}

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries =
        std::fs::read_dir(dir).unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()));
    for path in entries.map(|e| e.unwrap().path()) {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if path.is_dir() {
            if !["tests", "node_modules", "dist", "target"].contains(&name.as_str()) {
                sources(&path, out);
            }
        } else if [".rs", ".ts", ".svelte", ".js"]
            .iter()
            .any(|ext| name.ends_with(ext))
            && name != "tests.rs"
            && name != "fixtures.rs"
            && !name.ends_with("_tests.rs")
            && !name.contains(".test.")
            && !name.contains(".testkit.")
        {
            out.push(path);
        }
    }
}

#[test]
fn every_door_that_hands_a_step_back_says_so_where_the_reader_looks() {
    let root = repo_root();
    let mut files = Vec::new();
    for dir in ["crates", "apps/web/src", "infra/step-plugins"] {
        let before = files.len();
        sources(&root.join(dir), &mut files);
        assert!(files.len() > before, "{dir} holds no source — it moved");
    }
    let mut found: BTreeMap<String, Vec<(usize, String)>> = BTreeMap::new();
    for file in files {
        let at = sites(&std::fs::read_to_string(&file).unwrap());
        if !at.is_empty() {
            let rel = file.strip_prefix(&root).unwrap_or(&file);
            found.insert(rel.display().to_string(), at);
        }
    }
    let mut wrong = Vec::new();
    for (file, at) in &found {
        let known = DOORS.iter().find(|(name, _, _)| name == file);
        if known.map(|(_, count, _)| *count) != Some(at.len()) {
            for (line, src) in at {
                wrong.push(format!("{file}:{line}: {src}"));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "a door puts a step back to `ready` and this roster does not know it. If it ends a \
         claim, record that on the step under a key in \
         boss_jobs::step_release::CLAIM_ENDED_RECORDS, naming the claim, or a nomination that \
         claim used reads as standing and keeps every other seat off the step (backlog \
         6b33e3d6); then name it in DOORS:\n  {}",
        wrong.join("\n  ")
    );
    for (file, _, says) in DOORS {
        assert!(found.contains_key(*file), "{file} writes no step `ready`");
        match says {
            Records(keys) => {
                for key in *keys {
                    assert!(
                        *key == KEY || CLAIM_ENDED_RECORDS.contains(key),
                        "{file} records a claim's end under `{key}`, which \
                         step_release::standing_nomination does not read"
                    );
                }
            }
            EndsNone(why) => assert!(why.len() > 20, "{file} gives no reason"),
        }
    }
}

/// The scan can fail: each spelling a door has used is caught, and code
/// below a test-only helper is still read.
#[test]
fn the_scan_reads_each_spelling_and_stops_only_at_the_test_module() {
    for written in [
        r#"&release_put(),"#,
        r#"Some(crate::steps::release_status()),"#,
        r#"json!({ "status": "ready" })"#,
        r#""status": WAITING,"#,
        "export const RELEASE = { status: 'ready', assignee_id: null } as const;",
    ] {
        assert_eq!(sites(written).len(), 1, "not caught: {written}");
        let below = format!("#[cfg(test)]\nfn helper() {{}}\n{written}\n");
        assert_eq!(sites(&below).len(), 1, "hidden by a helper: {written}");
        let tested = format!("#[cfg(test)]\n#[path = \"t.rs\"]\nmod tests {{\n{written}\n}}\n");
        assert!(sites(&tested).is_empty(), "a fixture: {written}");
    }
    for other in [
        "/// the PUT sends `\"status\": \"ready\"`",
        "pub(crate) fn release_put() -> Value {",
        r#"text(s, "/status") == "ready""#,
    ] {
        assert!(sites(other).is_empty(), "wrongly caught: {other}");
    }
}
