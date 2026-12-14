//! The standing security policy is published at ONE place a reviewer
//! can cite by number, its ids are permanent, and every clause that may
//! decide (D) or limit (L) cites a design. Which design a clause came
//! from no tree test can know; a reviewer reads that.
//!
//! WHY (design e66050b2, David 2026-12-03, all three questions answered;
//! it answers backlog bde10e36, from design 2399a2c7 Q3). A risk
//! question is decided "citing the clause", so the clause id IS the
//! reference: reused, it would make an old citation mean a new rule, and
//! a clause with no source decision is an agent's rule wearing David's
//! authority. The design fixed both: "The clause ids above are
//! permanent: a removed one is struck, never reused", and the car
//! carries "a test that every id is unique and every D and L cites a
//! design". A struck clause keeps its line and its id, so each letter's
//! numbering runs 1..n with no gap — a deleted line is the reuse this
//! refuses, one step early. What it cannot see is a clause rewritten in
//! place under its old id: the file defines no struck marker, so that
//! reuse is a reviewer's to catch in the diff (review f994b528, N1).
//!
//! The pointers are pinned with it: the reviewer and analyst rules and
//! the decision record each send a reader to the file, because a policy
//! nobody is told to read decides nothing (CLAUDE.md §Diagnosis, "a
//! check nobody reads is a check that is not running").
//!
//! tree-wide pin — it reads docs/ and infra/platform/documents/, which
//! no changed-file map attributes to this crate, so every scoped gate
//! runs it whatever its scope (`tree_wide_pins` in infra/gate.sh).

use boss_testing::repo_root;

const POLICY: &str = "docs/design/security-policy.md";
/// The design that published the policy; the file's head names it.
const AUTHORITY: &str = "e66050b2";
/// The clause counts the design published. A later design may strike
/// (never remove) or add; the floor only stops a clause going missing.
const PUBLISHED: [(char, u32); 3] = [('D', 7), ('L', 9), ('E', 10)];
/// Every reader the design named, each of which must point at the file.
const POINTERS: [&str; 3] = [
    "infra/platform/documents/reviewer-rules.md",
    "infra/platform/documents/analyst-rules.md",
    "docs/architecture-decisions.md",
];

fn read(rel: &str) -> String {
    std::fs::read_to_string(repo_root().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

/// One clause: its letter, its number, and its whole text — the head
/// line `- **D1. …` and every indented continuation line under it.
struct Clause {
    letter: char,
    number: u32,
    text: String,
}

/// A clause head is any line that OPENS with a bold clause id — `**`,
/// then D, L or E, then a digit — after any run of whitespace and list
/// or quote markers, whatever follows the digits: a full stop, a colon,
/// a space or the closing `**`. Until review f994b528 (B1, 2026-12-04)
/// only `- **<id>.` was read and every other spelling was skipped as
/// prose, so an uncited `- **D8 …**` stayed green: an unread clause must
/// count as a clause, never as no clause. A word like `**Destruction**`
/// has no digit after its letter and stays prose.
///
/// The markers are read by what they ARE, not by an enumerated spelling
/// (review c295a176, 2026-12-08): a bullet `-` `*` `+`, a quote `>`, or
/// an ordered `<digits>.` or `<digits>)`, each followed by any
/// whitespace, a tab included, or by none. The enumerated list read
/// `1) **D8` and `-<TAB>**D8` as prose, and both render as list items.
/// Reading a marker with no space after it as a marker (`-**D8`, which
/// renders as a paragraph) only ever counts one more line as a clause,
/// the direction the pin may err in.
fn head(line: &str) -> Option<(char, u32)> {
    let mut rest = line.trim_start();
    let rest = loop {
        let bold = rest.strip_prefix("**").filter(|r| {
            let mut c = r.chars();
            matches!(c.next(), Some('D' | 'L' | 'E'))
                && c.next().is_some_and(|d| d.is_ascii_digit())
        });
        if let Some(bold) = bold {
            break bold;
        }
        let unnumbered = rest.trim_start_matches(|c: char| c.is_ascii_digit());
        rest = rest
            .strip_prefix(['-', '*', '+', '>'])
            .or_else(|| {
                unnumbered
                    .strip_prefix(['.', ')'])
                    .filter(|_| unnumbered.len() < rest.len())
            })?
            .trim_start();
    };
    let letter = rest
        .chars()
        .next()
        .filter(|c| matches!(c, 'D' | 'L' | 'E'))?;
    let digits: String = rest[1..].chars().take_while(char::is_ascii_digit).collect();
    // An id too long for a u32 is still a head: it reads as u32::MAX,
    // which the numbering check then refuses, rather than as prose.
    (!digits.is_empty()).then(|| (letter, digits.parse().unwrap_or(u32::MAX)))
}

fn clauses(text: &str) -> Vec<Clause> {
    let mut out: Vec<Clause> = Vec::new();
    let mut open = false;
    for line in text.lines() {
        if let Some((letter, number)) = head(line) {
            out.push(Clause {
                letter,
                number,
                text: line.to_string(),
            });
            open = true;
        } else if open && line.starts_with("  ") {
            if let Some(c) = out.last_mut() {
                c.text.push('\n');
                c.text.push_str(line);
            }
        } else {
            open = false;
        }
    }
    out
}

/// A design id as the record writes one: eight lowercase hex digits,
/// standing alone (not inside a longer word or number). It is a floor,
/// not a lookup: the authority `e66050b2` itself, or any standalone
/// eight-digit number, passes as a citation (review f994b528, N3).
fn cites_a_design(text: &str) -> bool {
    let bytes = text.as_bytes();
    let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    let word = |b: u8| b.is_ascii_alphanumeric();
    (0..bytes.len().saturating_sub(7)).any(|i| {
        bytes[i..i + 8].iter().all(|&b| hex(b))
            && (i == 0 || !word(bytes[i - 1]))
            && bytes.get(i + 8).is_none_or(|&b| !word(b))
    })
}

#[test]
fn the_policy_names_its_authority_in_its_head() {
    let text = read(POLICY);
    let head: String = text.lines().take(12).collect::<Vec<_>>().join("\n");
    assert!(
        head.contains(AUTHORITY),
        "{POLICY} names design {AUTHORITY} as its authority in its head:\n{head}"
    );
}

#[test]
fn every_clause_id_is_unique_and_none_is_removed() {
    let all = clauses(&read(POLICY));
    for (letter, floor) in PUBLISHED {
        let mut numbers: Vec<u32> = all
            .iter()
            .filter(|c| c.letter == letter)
            .map(|c| c.number)
            .collect();
        numbers.sort_unstable();
        let mut seen = numbers.clone();
        seen.dedup();
        assert_eq!(
            numbers, seen,
            "{POLICY}: a {letter} id is used twice — a clause id is permanent and never reused"
        );
        let expected: Vec<u32> = (1..=numbers.len() as u32).collect();
        assert_eq!(
            numbers, expected,
            "{POLICY}: the {letter} ids run 1..n with no gap — a removed clause is struck, \
             keeping its line, never deleted"
        );
        assert!(
            numbers.len() as u32 >= floor,
            "{POLICY}: design {AUTHORITY} published {letter}1..{letter}{floor}; found {numbers:?}"
        );
    }
}

/// The D clauses and L limits in `text` that cite no design, by id.
fn uncited(text: &str) -> Vec<String> {
    clauses(text)
        .into_iter()
        .filter(|c| matches!(c.letter, 'D' | 'L') && !cites_a_design(&c.text))
        .map(|c| format!("{}{}", c.letter, c.number))
        .collect()
}

#[test]
fn every_deciding_clause_and_limit_cites_a_design() {
    let uncited = uncited(&read(POLICY));
    assert!(
        uncited.is_empty(),
        "{POLICY}: every D clause and L limit cites a design; none in {uncited:?}"
    );
}

#[test]
fn a_new_clause_in_any_head_spelling_is_held_to_a_citation() {
    // Review f994b528 (B1, 2026-12-04) measured this pin green with an
    // uncited `- **D8 …**` added after D7: the head had no full stop
    // after its id, so it read as prose and no check saw it. Design
    // e66050b2 itself writes its L heads that way, so it is the spelling
    // a later editor copies. Each mutation below adds one uncited clause
    // to the real file; the pin must name it.
    let policy = read(POLICY);
    let at = policy
        .find("\n- **L1")
        .unwrap_or_else(|| panic!("{POLICY}: no L1 head to insert before"));
    for (id, head) in [
        (
            "D8",
            "- **D8 Any cleanup an agent judges safe.** Covers every removal an",
        ),
        (
            "D8",
            "- **D8: Any cleanup an agent judges safe.** Covers every removal an",
        ),
        (
            "D8",
            "  - **D8. Any cleanup an agent judges safe.** Covers every removal an",
        ),
        (
            "D8",
            "**D8.** Any cleanup an agent judges safe. Covers every removal an",
        ),
        ("L10", "- **L10 Tidiness** Covers every removal an"),
        // Review c295a176 (2026-12-08) measured both of these read as
        // prose at 9319633c: a closing-parenthesis ordered marker, and a
        // tab after a bullet. Each renders as a list item.
        (
            "D8",
            "1) **D8 Any cleanup an agent judges safe.** Covers every removal an",
        ),
        (
            "D8",
            "-\t**D8 Any cleanup an agent judges safe.** Covers every removal an",
        ),
        (
            "D8",
            "12.\t**D8 Any cleanup an agent judges safe.** Covers every removal an",
        ),
        (
            "D8",
            "*   **D8 Any cleanup an agent judges safe.** Covers every removal an",
        ),
        (
            "D8",
            "> - **D8 Any cleanup an agent judges safe.** Covers every removal an",
        ),
    ] {
        let mutated = format!(
            "{}\n\n{head}\n  agent proposes.\n{}",
            &policy[..at],
            &policy[at..]
        );
        assert!(
            uncited(&mutated).iter().any(|u| u == id),
            "an uncited clause headed {head:?} must be refused, not read as prose"
        );
    }
}

#[test]
fn each_reader_the_design_named_points_at_the_policy() {
    for reader in POINTERS {
        assert!(
            read(reader).contains(POLICY),
            "{reader} points a reader at {POLICY} (design {AUTHORITY})"
        );
    }
}

#[test]
fn the_parser_reads_the_shapes_it_judges() {
    // A head, a continuation, a struck clause, every other head spelling
    // and prose that only looks like one — so a green above is a reading,
    // not a parser that matched nothing. The L1 line is the spelling
    // design e66050b2 itself uses; until review f994b528 this test pinned
    // it as ignored, which is the fail-open B1 named.
    let sample = "- **D1. A refusal added.** From 11e60367\n  and 308ccde1.\n\
                  - **D2. (struck)** never reused.\n\
                  **D3.** a bare bold head, not a list item.\n\
                  - **L1 Least privilege** has no full stop after its id.\n\
                  \x20 - **E2: indented**, with a colon, under L1.\n\
                  1. **L2** in a numbered list.\n\
                  2) **L3** after a closing parenthesis.\n\
                  -\t**E3** after a tab.\n\
                  > **E4** in a quote.\n\
                  Under D5, **Destruction** and **E** are prose.\n\
                  - **Decisions** are prose too.\n\
                  2026-12-08 **D9** opens with a date, not a marker.\n\
                  -**L4** with no space after its marker still counts.\n";
    let found = clauses(sample);
    let ids: Vec<String> = found
        .iter()
        .map(|c| format!("{}{}", c.letter, c.number))
        .collect();
    assert_eq!(
        ids,
        ["D1", "D2", "D3", "L1", "E2", "L2", "L3", "E3", "E4", "L4"]
    );
    assert!(
        found[0].text.contains("308ccde1"),
        "continuation lines belong to their clause"
    );
    assert!(
        !found[3].text.contains("indented"),
        "an indented head is a clause of its own, not its neighbour's continuation"
    );
    assert_eq!(head("- **D99999999999 overflow**"), Some(('D', u32::MAX)));
    assert!(cites_a_design("from 17835005 q1"));
    assert!(!cites_a_design("on 2026-12-03, train #2131"));
    assert!(
        !cites_a_design("sha 7bf29ba37"),
        "nine digits is not a design id"
    );
}

/// THE INDEPENDENCE LIMIT IS THE RULE THE REVIEW DOORS JUDGE (backlog
/// 3a591bc0, David 2026-12-11: "Only the latest editor is the new
/// rule"). L7 said nobody who filed, built or repaired a car reviews
/// it, while every door judged decision 197882a9's latest editor; the
/// sessions followed L7, and on 2026-12-11 three reviews the doors
/// admitted were refused by their own reviewers in eleven minutes. L7
/// is struck in place and L10 states the doors' rule, and this ties the
/// words to the predicate: a car built by one seat and repaired by
/// another names the repairer as the editor every door refuses.
#[test]
fn the_independence_limit_is_the_rule_the_review_doors_judge() {
    use boss_jobs::eligibility::{RunFact, latest_editor_of};

    let all = clauses(&read(POLICY));
    let limit = |n: u32| {
        all.iter()
            .find(|c| c.letter == 'L' && c.number == n)
            .map(|c| c.text.clone())
            .unwrap_or_else(|| panic!("{POLICY}: no L{n}"))
    };
    assert!(
        limit(7).contains("struck"),
        "{POLICY}: L7 (filer, builder or repairer) is struck, not live"
    );
    let l10 = limit(10);
    for words in ["most recent editor", "Earlier editors", "197882a9"] {
        assert!(l10.contains(words), "{POLICY}: L10 says {words:?}:\n{l10}");
    }
    let reviewer = read("infra/platform/documents/reviewer-rules.md");
    assert!(
        reviewer.contains("L10") && reviewer.contains("most recent editor"),
        "the reviewer rules state L10's rule, so a reviewer does not refuse what the doors admit"
    );

    let repaired = serde_json::json!({"built_by": "builder", "agent_run": "run-of-the-repair"});
    let editor = latest_editor_of(&repaired, RunFact::Read(Some("repairer")))
        .expect("a repaired car names an editor");
    assert_eq!(
        editor.actor, "repairer",
        "the doors refuse the most recent editor, so the original builder may review"
    );
}
