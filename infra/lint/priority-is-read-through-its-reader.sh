#!/usr/bin/env bash
#
# priority-is-read-through-its-reader — no file gains a line holding a
# literal priority comparison: a priority is judged through
# boss_core::priority, never by matching a word or an enum variant where
# it is used.
#
# WHY (backlog 9ca42fe5, design 67f17da0 D3; car 2a, 2026-12-06). David
# decided on 2026-10-31 that priority is a NUMBER and its words are
# BANDS in a registry (infra/platform/priority-bands/), read by ONE
# reader. Measured when the design was filed: six rank tables and about
# eight word tables, which already disagreed on where `scheduled` sorts
# and on which words escalate (`regions/receiving.rs` and
# `http/sensor_regions.rs` tested `== Urgent` alone and missed
# `emergency`). D3: "A lint ... refuses a new `Priority::`, `'urgent'`
# or `"emergency"` comparison outside the reader and the registry, so
# the tables cannot grow back." Car 1 listed this lint as owed.
#
# IN RUST, A REFUSAL (car 2b-1, 2026-12-06). Car 2b-1 moved every Rust
# reader onto the reader — its `word`, `of_word`, `on_wire` and `rank`,
# the band's flags, and for the two questions narrower than a band
# `is_emergency` and `is_urgent` — so Rust holds no such line, and ANY line in
# Rust is refused, whether or not the trunk holds it: the trunk is not
# Rust's baseline, and this half needs no trunk to answer.
#
# IN THE WEB, A REFUSAL TOO (car 2b-2a, 2026-12-07). Until then the web
# was a per-file ratchet against the trunk merge-base, because its four
# rank tables still stood. Car 2b-2a moved every web reader onto the
# web's ONE reader, `apps/web/src/jobs/priority.ts` (`priorityRank`,
# `priorityRankOr`, `isUrgent`, `isStandard`; its word order held to the
# registry by the_web_priority_reader_ranks_as_the_registry.rs), so the
# web holds no such line either, and ANY line in either half is refused.
# Car 2b-2b-1 (2026-12-07) taught that reader the number the next car
# serves, and `escalates` (the Critical band) replaced `isUrgent`.
# With no ratchet there is no trunk to read: this lint no longer sources
# lib/trunk-ref.sh, and answers the same on the public mirror.
#
# WHAT COUNTS is a line holding one of these shapes (a heuristic, and
# grep is line-based — see NOT COUNTED for a shape split across lines).
# An OPERAND is a variant or a quoted word, bare or wrapped in `Some(…)`,
# the usual way this tree compares an Option or a JSON string field:
#   Rust   a variant operand — any of the four `Priority::` variants, bare
#          or path-qualified (`boss_core::job::Priority::Urgent`) — in
#          an equality `== Priority::Urgent`, `!= Some(Priority::Urgent)`,
#          `Priority::Urgent ==`, with the operand inside calls or behind
#          a reference on either side (`rank(p) == rank(Priority::Urgent)`,
#          `level(Priority::Emergency) !=`, `== &Priority::Urgent`); a
#          match arm `Priority::Urgent =>`, `Some(Priority::Urgent) =>`,
#          a guarded one `Priority::Urgent if held =>`, or
#          `Priority::Urgent |`; `matches!(…Priority::…)`; a let-pattern
#          `if let Some(Priority::Urgent) = …`, `while let …`,
#          `let Priority::Urgent = p else …`; the method equality with
#          the operand on either side, `.eq(&Priority::Urgent)`,
#          `.ne(…)`, `Priority::Urgent.eq(&p)`; and an import that names
#          the variants apart from their type, `use …Priority::*;`,
#          `use …Priority::{Urgent, …};`, `use …Priority as P;`, or one
#          variant alone, `use …Priority::Urgent;` or
#          `use …::{Job, Priority::Emergency};`, each with a path before
#          the type or none (`use Priority::Urgent;`, `use Priority::*;`),
#          after which no later line spells `Priority::` at all
#          (`p == Urgent`);
#   words  a word operand — only the two Critical words, `urgent` and
#          `emergency`, quoted — in Rust or TypeScript, in each shape a
#          word or rank table on the trunk takes:
#            an equality      `== "urgent"`, `'emergency' !==`,
#                             `== Some("urgent")`, `Some("urgent") !=`,
#                             and inside any call, `== json!("urgent")`;
#            a let-pattern    `if let Some("urgent") = …`;
#            a method         `.eq("urgent")`, `.ne(…)`,
#                             `.eq_ignore_ascii_case("emergency")`, and
#                             the word as its receiver, `"urgent".eq(w)`,
#                             `"emergency".eq_ignore_ascii_case(w)`;
#            a match arm      `"emergency" => 0` (top_board.rs),
#                             `Some("emergency") => 0`, and a guarded
#                             one `"urgent" if held => 1`;
#            a `matches!`     holding a word operand anywhere after its
#                             `(`, `matches!(p, Some("urgent"))` included;
#            an alternation   ONE bar between operands,
#                             `"emergency" | "urgent"`, in a `matches!`
#                             (dispatcher common.rs) or a TypeScript
#                             union (jobs/types.ts), and a union member
#                             on a line of its own (`  | 'urgent'`);
#            a switch case    `case 'urgent':`;
#            a rank pair      `("urgent", 1)` (train/cars.rs);
#            a rank key       `urgent: 1` or `'urgent': 1`, quoted on
#                             both sides or on neither (jobs/position.ts,
#                             me/assignments.ts).
#          `standard` and `scheduled` also name other things (a
#          credential's rotation policy is `scheduled`), and would read
#          every such line as a priority.
#   ALSO COUNTED, because a line cannot tell them from a rank table: a
#          counter's initialiser `Tally { urgent: 0, emergency: 0 }`, and
#          display text holding an unquoted key `"open urgent: 0"`. Each
#          is a loud refusal of a line that reads nothing, never a silent
#          pass; move the counter onto the band, or say why in the review.
#          And a variant of another type whose name ENDS in `Priority`,
#          compared: `BulletinPriority::Urgent == b` or
#          `BulletinPriority::Urgent.eq(&b)`, because a variant operand
#          has no left boundary (review 77be069f, N4; no line in the tree).
# NOT COUNTED: a word WRITTEN rather than compared — the value side of an
# arm (`Self::Urgent => "urgent"`), a JSON body's `"priority": "urgent"`,
# an argument (`file("urgent", t)`), an assignment
# (`let p = Some("urgent")`, a TypeScript enum member
# `Urgent = 'urgent'`), a field (`priority: Some("urgent")`), a default
# or closure behind a `||` or a closure's bars
# (`unwrap_or_else(|| "urgent")`, `given || 'urgent'`,
# `.map(|_| "urgent")`), and display text OPENING with a word
# (`"emergency: 0 open"`) — because those are writers, which car 2b
# moves; a list of the words with no rank beside them
# (`["emergency", "urgent"]`); a word AFTER a bar whose left operand is a
# bare name (`Priority | 'urgent'`; the word before the bar,
# `'urgent' | Priority`, is counted); and an arm or alternation split so
# that the word and its operator sit on different lines (`"urgent"` on
# one line and its `=>` on the next). Nor a variant RANKED rather than
# matched: an ordering of ranks, `rank(p) < rank(Priority::Standard)` or
# `<=`, is a genuine read of the scale (review 1157e2b7 named it so), an
# assignment `let floor = rank(Priority::Standard);` is a writer, and a
# variant passed beside an unrelated equality, `f(Priority::Urgent, a ==
# b)`, compares nothing. Nor a test's `assert_eq!(job.priority,
# Priority::Urgent)`, which pins a value rather than reads one; nor the
# type's own import, `use …::{Job, Priority};`, nor an import spread one
# name per line (`    Priority::Urgent,` inside a `use …::{` block),
# which a line cannot tell from a list. And these, which DO compare and
# pass all the same (review feca7480 named them; each is a reader the
# review must catch, not this scan): `Self::Urgent` inside an impl for
# `Priority` (`matches!(self, Self::Urgent | Self::Emergency)`), because
# a line cannot tell it from `BulletinPriority`'s own
# `Self::Urgent => 0`; a variant array used as a membership test,
# `[Priority::Urgent, Priority::Emergency].contains(&p)`; a variant
# reached through a name, `const HOT: Priority = Priority::Urgent;` then
# `p == HOT`, or `type P2 = Priority;` then `P2::Urgent`; the rank
# NUMBER, `rank(p) == 1`, which also goes wrong when car 2b-2 moves the
# numbers; a raw string, `== r"urgent"`; and a word in another case,
# `.eq_ignore_ascii_case("URGENT")`. Review 77be069f (2026-12-07) named
# three more, each one line:
#   N1  fully-qualified call syntax, `PartialEq::eq(&p, &Priority::Urgent)`,
#       `Priority::eq(…)`, `str::eq("urgent", w)` — no `.` before `eq`;
#   N2  a left operand followed by a method call,
#       `Priority::Urgent.word() == w`, `"urgent".to_owned() == w`;
#   N3  a WORD reached through a const, `const URGENT: &str = "urgent";`
#       then `w == URGENT`, as a variant's const above.
# Reviews c2b417b9 (B1), fc5e3ba8 (B2, N1), 1157e2b7 (B1, B2, N1),
# feca7480 (F1, F2; all 2026-12-06) and 77be069f (F3, 2026-12-07) each
# found a shape the claim named that the pattern did not see, or a
# writer it counted; every shape above, counted or not, is pinned by a
# fixture in
# crates/core/boss-testing/tests/priority_is_read_through_its_reader_sh.rs.
# Two lines outside job priority matched a shape too, both a content
# bulletin's own `'normal' | 'pinned' | 'urgent'`. Car 2b-1 read the Rust
# parser's `"urgent" =>` arm back through the bulletin's own `as_str`,
# and car 2b-2a derived the TypeScript union from a list, one table
# rather than two in each.
# WHERE: crates/*/src (Rust; crate tests/ directories excluded, a
# `#[cfg(test)]` module in src/ included) and apps/*/src (TypeScript and
# Svelte; *.test.ts excluded), both refused. The two readers,
# crates/core/boss-core/src/priority.rs and apps/web/src/jobs/priority.ts,
# are exempt: they are the places the words are allowed to be matched.
# Shell is not read: a script only WRITES a priority. The three that wrote
# `urgent` name the band `critical` since 2026-12-26.
#
# Usage: infra/lint/priority-is-read-through-its-reader.sh
# Exit:  0 no line in either half / 1 a line in either half / 3 git could
#        not answer (lib/git-answer.sh)

set -uo pipefail
LINT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$LINT_DIR/../.." || exit 1
# shellcheck source=infra/lint/lib/git-answer.sh
. "$LINT_DIR/lib/git-answer.sh" || exit 3
# shellcheck source=infra/lint/lib/scanned.sh
. "$LINT_DIR/lib/scanned.sh" || exit 3

LINT=priority-is-read-through-its-reader

# A variant may carry its path: `== boss_core::job::Priority::Urgent` is
# the same comparison as `== Priority::Urgent` (car 2b-1).
VARIANT='([[:alnum:]_]+::)*Priority::(Emergency|Urgent|Standard|Scheduled)'
WORD="[\"'](urgent|emergency)[\"']"
# An operand is the bare variant or word, or the same wrapped in `Some(…)`
# — the usual way this tree compares an Option or a JSON string field
# (review fc5e3ba8, B2: `[=!]= Some\("` matched 588 lines in crates/*/src).
SOME='Some\([[:space:]]*'
SHUT='[[:space:]]*\)'
O_VARIANT="(${VARIANT}|${SOME}${VARIANT}${SHUT})"
O_WORD="(${WORD}|${SOME}${WORD}${SHUT})"
# BEHIND AN EQUALITY, an operand may sit inside any calls or behind a
# reference: `rank(Priority::Urgent)`, `Some(rank(Priority::Urgent))`,
# `&Priority::Urgent`, `json!("urgent")`. `rank` gives each variant its
# own number, so `rank(p) == rank(Priority::Urgent)` IS
# `p == Priority::Urgent`, and five readers on car 2b-1's head took that
# form past the refusal (review 1157e2b7, B1). On the equality's left,
# the operand is followed by the calls' closing parens.
CALLS='(([[:alnum:]_:.!]*\(|&)[[:space:]]*)*'
CLOSE='[)[:space:]]*'
# A let-pattern: `let`, a pattern holding the operand, and ONE `=` —
# `if let`, `while let` and `let … else` all test a single variant this
# way (review 1157e2b7, B2). The pattern stops at the first `=` or `;`,
# so `let p = Priority::Urgent;`, an assignment, is not one.
LET='(^|[^[:alnum:]_])let[[:space:]]+[^=;]*'
ONE_EQ='[^=;]*=([^=>]|$)'
# A guarded arm: the operand, `if`, its guard, and the arm's `=>` on the
# same line — the `=>` keeps prose such as `say "urgent" if …` out.
GUARD='[[:space:]]+if[[:space:]].*=>'
# One alternative per shape the header lists, in its order.
VARIANT_FORMS="[=!]=[[:space:]]*${CALLS}${VARIANT}|${VARIANT}${CLOSE}[=!]="
VARIANT_FORMS+="|${O_VARIANT}([[:space:]]*(=>|[|])|${GUARD})"
VARIANT_FORMS+="|matches!\(.*${VARIANT}"
VARIANT_FORMS+="|${LET}${VARIANT}${ONE_EQ}"
# The method equality counts the operand on either side, as `==` does:
# inside the call's parens, or as the receiver, `Priority::Urgent.eq(&p)`
# and `"urgent".eq(w)` (review feca7480, F1).
VARIANT_FORMS+="|\.(eq|ne)\([[:space:]]*${CALLS}${VARIANT}|${VARIANT}${CLOSE}\.(eq|ne)\("
# An import that names the variants without their type — a glob, a
# group, the type under another name, or ONE variant
# (`use …Priority::Urgent;`, `use …::{Job, Priority::Emergency};`) —
# hides every later arm and equality from a line-based scan
# (`Urgent | Emergency =>`, `P::Urgent`, `p == Urgent`), so the import
# is the line counted (review 1157e2b7, N1; review feca7480, F2). The
# path before `Priority` is optional, so an import that BEGINS with the
# type, `use Priority::Urgent;`, counts too: `use` took the one space, and
# requiring a separator after it let all four shapes pass (review
# 77be069f, F3). A separator still bounds the name, so
# `BulletinPriority` is not read.
VARIANT_FORMS+="|^[[:space:]]*(pub(\([^)]*\))?[[:space:]]+)?use[[:space:]]+(.*(::|[{,[:space:]]))?Priority(::([*{]|(Emergency|Urgent|Standard|Scheduled)([^[:alnum:]_]|$))|[[:space:]]+as[[:space:]])"
WORD_FORMS="[=!]==?[[:space:]]*${CALLS}${WORD}|${WORD}${CLOSE}[=!]==?"
WORD_FORMS+="|${LET}${WORD}${ONE_EQ}"
WORD_FORMS+="|\.(eq|ne|eq_ignore_ascii_case)\([[:space:]]*${CALLS}${WORD}"
WORD_FORMS+="|${WORD}${CLOSE}\.(eq|ne|eq_ignore_ascii_case)\("
WORD_FORMS+="|${O_WORD}([[:space:]]*=>|${GUARD})"
WORD_FORMS+="|matches!\(.*${O_WORD}"
# An alternation is ONE bar between operands. A bar after the word must not
# be `||`; a bar before it must follow a quote or a closing paren (another
# operand) or open the line (a union written one member per line), so
# `|| "urgent"` and the closure `|_| "urgent"` — writers — are not read
# (review fc5e3ba8, N1).
WORD_FORMS+="|${O_WORD}[[:space:]]*[|]([^|]|$)"
WORD_FORMS+="|(^[[:space:]]*|[\"')][[:space:]]*)[|][[:space:]]*${O_WORD}"
WORD_FORMS+="|case[[:space:]]+${WORD}"
WORD_FORMS+="|\([[:space:]]*${WORD}[[:space:]]*,[[:space:]]*[0-9]"
# A rank key is quoted on both sides or on neither: `"emergency: 0 open"`,
# a string OPENING with the word, is display text (review fc5e3ba8, N1).
WORD_FORMS+="|([\"'](urgent|emergency)[\"']|(^|[^[:alnum:]_.\"'])(urgent|emergency))[[:space:]]*:[[:space:]]*[0-9]"
PATTERN="(${VARIANT_FORMS}|${WORD_FORMS})"
RUST_PATHS=(
    'crates/*/src/*.rs'
    ':!crates/core/boss-core/src/priority.rs'
)
WEB_PATHS=(
    'apps/*/src/*.ts'
    'apps/*/src/*.svelte'
    ':!apps/*.test.ts'
    ':!apps/web/src/jobs/priority.ts'
)

# What a refusal says to do instead, in either half.
say_the_reader() {
    echo "    Priority is a number with named bands, read through ONE reader,"
    echo "    boss_core::priority (design 67f17da0 D3; infra/platform/priority-bands/):"
    echo "    read a row's priority with on_wire, spell one with word, rank one with"
    echo "    rank, or ask for its band (band_of) and read the band's"
    echo "    flags (outranks_standard, triggers_escalation, first_dispatch_guard),"
    echo "    or, for one word inside a band, ask is_emergency or is_urgent,"
    echo "    instead of matching a word or an enum variant where you use it. In the"
    echo "    web the reader is apps/web/src/jobs/priority.ts (priorityRank,"
    echo "    priorityRankOr, priorityBand, escalates, isStandard, priorityText),"
    echo "    or a read's priority_band. Six"
    echo "    tables that did that already disagreed with each other (backlog 9ca42fe5)."
}

git_can_answer "$LINT" || exit $?

# What is read: a scanner says how much it read even where no comparison
# is made (lib/scanned.sh).
SCANNED=$(git_answer "$LINT" 0 ls-files -- "${RUST_PATHS[@]}" "${WEB_PATHS[@]}") || exit $?
lint_scanned "$LINT" "$(printf '%s\n' "$SCANNED" | awk 'NF' | wc -l | tr -d ' ')" "Rust, TypeScript and Svelte source file(s)"

# Both halves at once, and with no trunk: every line is refused, held on
# the trunk or not. `git grep` exits 1 on no match, which is the clean
# answer. The working tree is read with --untracked, so a builder's
# pre-flight sees a new file before it is added; the gate's checkout is
# the pushed commit, so there the two are one.
LINES=$(git_answer "$LINT" 0,1 grep -n --untracked -E "$PATTERN" -- "${RUST_PATHS[@]}" "${WEB_PATHS[@]}") ||
    { [ $? -eq 1 ] || exit "$LINT_CANNOT_ANSWER"; }
if [ -n "$LINES" ]; then
    echo "VIOLATION: $LINT"
    echo "    Rust and the web compare a priority only through their readers (cars 2b-1"
    echo "    and 2b-2a of design 67f17da0 moved every reader there); each line below"
    echo "    compares one literally, and is refused whether or not the trunk holds it:"
    printf '%s\n' "$LINES" | sed 's/^/      /'
    say_the_reader
    exit 1
fi
echo "$LINT: Rust and the web hold no literal priority comparison"
echo "$LINT: clean"
exit 0
