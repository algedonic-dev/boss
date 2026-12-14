//! The web's priority reader holds the registry's words, numbers and
//! bands, and this holds the copies equal.
//!
//! WHY (backlog 9ca42fe5, design 67f17da0 D3, car 2b-2a, 2026-12-07).
//! Car 2b-1 moved every Rust reader of the stored word onto
//! `boss_core::priority`; the web kept four tables of its own
//! (`jobs/position.ts`, `me/assignments.ts`, `it/yard/human-needs.ts`,
//! `it/receiving/receiving.ts`), which already disagreed on where an
//! unknown priority sorts. They now read `apps/web/src/jobs/priority.ts`,
//! whose `PRIORITY_WORDS` is the web's one copy of the order. The web
//! cannot reach the Rust reader, so the fact lives twice, and CLAUDE.md
//! §9a asks for an equality test: the list must be the stored words,
//! highest migrated number first, the order a station drains them (the
//! Rust four-step rank this also pinned went on 2026-12-11: the number
//! is the order).
//!
//! THE NUMBER AND THE BANDS (car 2b-2b-1, 2026-12-07). The web reader
//! now takes the number the next car serves (D1) as well as the word, so
//! it holds two more copies: the number each word migrates to (D6,
//! `PRIORITY_MIGRATED`) and the bands it falls in (D2, `PRIORITY_BANDS`:
//! name, label, floor and the escalation flag). Each is held to the
//! registry below, so a band edit in `infra/platform/priority-bands/`
//! fails here until the web follows. The collapse — the web reading
//! `GET /api/priority-bands`, served since car 2a — retires all three.

use boss_core::job::Priority;
use boss_core::priority::{MAX, bands, word};
use boss_testing::repo_root;

const READER: &str = "apps/web/src/jobs/priority.ts";

fn reader() -> String {
    std::fs::read_to_string(repo_root().join(READER))
        .unwrap_or_else(|e| panic!("read {READER}: {e}"))
}

/// The one line of the reader that opens with `prefix`.
fn line_of(text: &str, prefix: &str) -> String {
    text.lines()
        .find(|l| l.starts_with(prefix))
        .unwrap_or_else(|| panic!("{READER} declares `{prefix}` on one line"))
        .to_string()
}

/// The text between the first `open` after `=` and the next `close`.
fn inside(line: &str, open: char, close: char) -> String {
    line.split_once('=')
        .and_then(|(_, rest)| rest.split_once(open))
        .and_then(|(_, rest)| rest.split_once(close))
        .map(|(inside, _)| inside.to_string())
        .unwrap_or_else(|| panic!("{READER}: `{open}…{close}` closes on its own line: {line}"))
}

/// `a: 1, b: 'x'` as ordered (key, value) pairs, quotes stripped.
fn pairs(text: &str) -> Vec<(String, String)> {
    text.split(',')
        .filter(|kv| !kv.trim().is_empty())
        .map(|kv| {
            let (k, v) = kv
                .split_once(':')
                .unwrap_or_else(|| panic!("{READER}: `{kv}` is not `key: value`"));
            (
                k.trim().to_string(),
                v.trim().trim_matches('\'').to_string(),
            )
        })
        .collect()
}

/// The quoted words of the reader's `PRIORITY_WORDS` line, in order.
fn web_words() -> Vec<String> {
    let line = line_of(&reader(), "export const PRIORITY_WORDS = [");
    inside(&line, '[', ']')
        .split(',')
        .map(|w| w.trim().trim_matches('\'').to_string())
        .filter(|w| !w.is_empty())
        .collect()
}

#[test]
fn the_web_words_are_the_stored_words_in_registry_order() {
    let registry = bands().expect("the tree's priority bands validate");
    let mut legacy = [
        Priority::Emergency,
        Priority::Urgent,
        Priority::Standard,
        Priority::Scheduled,
    ];
    // Highest migrated number first: the order a station drains them.
    legacy.sort_by_key(|&p| {
        std::cmp::Reverse(registry.of_legacy(p).expect("every stored word migrates"))
    });
    let expected: Vec<String> = legacy
        .iter()
        .map(|&p| {
            word(p)
                .expect("a legacy const has its stored word")
                .to_string()
        })
        .collect();
    assert_eq!(
        web_words(),
        expected,
        "{READER}'s PRIORITY_WORDS must list the stored words highest migrated number first"
    );
}

#[test]
fn the_web_migrates_each_word_to_the_registry_number() {
    let registry = bands().expect("the tree's priority bands validate");
    let line = line_of(&reader(), "export const PRIORITY_MIGRATED");
    let web: Vec<(String, String)> = pairs(&inside(&line, '{', '}'));
    let expected: Vec<(String, String)> = web_words()
        .into_iter()
        .map(|w| {
            let n = registry
                .migrate(&w)
                .unwrap_or_else(|| panic!("`{w}` migrates into no band"));
            (w, n.to_string())
        })
        .collect();
    assert_eq!(
        web, expected,
        "{READER}'s PRIORITY_MIGRATED must be each stored word's migrated number, in PRIORITY_WORDS order"
    );
    let max = line_of(&reader(), "export const PRIORITY_MAX = ");
    assert_eq!(
        max.trim_end_matches(';')
            .rsplit(' ')
            .next()
            .map(str::to_string),
        Some(MAX.to_string()),
        "{READER}'s PRIORITY_MAX is boss_core::priority::MAX"
    );
}

#[test]
fn the_web_bands_are_the_registry_bands_highest_floor_first() {
    let registry = bands().expect("the tree's priority bands validate");
    let text = reader();
    let open = "export const PRIORITY_BANDS";
    let body: Vec<&str> = text
        .lines()
        .skip_while(|l| !l.starts_with(open))
        .skip(1)
        .take_while(|l| !l.starts_with("];"))
        .collect();
    assert!(
        !body.is_empty(),
        "{READER} declares `{open}` with one band per line, closed by `];`"
    );
    let web: Vec<Vec<(String, String)>> = body
        .iter()
        .map(|l| {
            let l = l.trim().trim_end_matches(',');
            let l = l
                .strip_prefix('{')
                .and_then(|l| l.strip_suffix('}'))
                .unwrap_or_else(|| panic!("{READER}: a band is `{{ … }}` on one line: {l}"));
            pairs(l)
        })
        .collect();
    let expected: Vec<Vec<(String, String)>> = registry
        .all()
        .iter()
        .rev()
        .map(|b| {
            vec![
                ("name".to_string(), b.name.clone()),
                ("label".to_string(), b.label.clone()),
                ("floor".to_string(), b.floor.to_string()),
                ("escalates".to_string(), b.triggers_escalation.to_string()),
            ]
        })
        .collect();
    assert_eq!(
        web, expected,
        "{READER}'s PRIORITY_BANDS must be the registry's bands, highest floor first, as name, label, floor and escalates (triggers_escalation)"
    );
}
