//! `infra/lint/priority-is-read-through-its-reader.sh` is RUN, not read
//! — against fixture repositories, so the refusal is shown to refuse a
//! planted comparison rather than assumed to.
//!
//! WHY (backlog 9ca42fe5, design 67f17da0 D3; car 2a, 2026-12-06). The
//! design's one reader, `boss_core::priority`, replaces six rank tables
//! and about eight word tables that disagreed with each other, and D3
//! asks for "a lint [that] refuses a new `Priority::`, `'urgent'` or
//! `\"emergency\"` comparison outside the reader". Car 2a made it a
//! per-file ratchet against the trunk merge-base: no file may hold MORE
//! literal comparisons than it did. Car 2b-1 moved every Rust reader
//! onto the reader, so in Rust it became a REFUSAL — any such line, held
//! on the trunk or not. Car 2b-2a (2026-12-07) moved every web reader
//! onto the web's one reader, `apps/web/src/jobs/priority.ts`, so the web
//! is refused the same way and the ratchet, with its trunk, is gone.
//!
//! What is pinned: a comparison is refused even where the trunk holds
//! it, Rust and TypeScript alike, naming the line; a clean tree is
//! clean; a new file's first comparison is refused; removing one is
//! clean; the two readers themselves are exempt; a crate's tests/
//! directory, a `.test.ts` and a `scheduled` comparison (a credential's
//! rotation policy) are not read; and an uncommitted new file is seen
//! before it is added. Each shape the lint's header lists as counted, and
//! each it lists as not, is planted alone (reviews c2b417b9 and
//! fc5e3ba8).

use boss_testing::{git_config_isolated, repo_root, scratch};
use std::path::PathBuf;
use std::process::Command;

const LINT: &str = "infra/lint/priority-is-read-through-its-reader.sh";
const ESCALATION: &str = "crates/core/boss-jobs/src/escalation.rs";
const ONE_ARM: &str = "fn escalates(p: Priority) -> bool {\n    matches!(p, Priority::Urgent)\n}\n";
/// The web's last held comparison before car 2b-2a moved it onto the
/// web's reader, and the line it became.
const RECEIVING: &str = "apps/web/src/it/receiving/receiving.ts";
const ONE_LINE: &str =
    "export const urgent = (rows: Row[]) => rows.filter((r) => r.priority === 'urgent').length;\n";
const READ_LINE: &str =
    "export const urgent = (rows: Row[]) => rows.filter((r) => isUrgent(r.priority)).length;\n";

struct Repo(PathBuf);

impl Repo {
    /// A trunk on `main` holding one web file that reads through the
    /// reader, and a car branched from it.
    fn with_trunk(tag: &str) -> Repo {
        Repo::with_trunk_holding(tag, RECEIVING, READ_LINE)
    }

    /// A trunk on `main` holding `body` at `path`, and a car branched
    /// from it.
    fn with_trunk_holding(tag: &str, path: &str, body: &str) -> Repo {
        let root = scratch::scratch_dir(&format!("priority-reader-{tag}"));
        boss_testing::copy_lint_libs(&root);
        let lint = std::fs::read_to_string(repo_root().join(LINT))
            .unwrap_or_else(|e| panic!("read {LINT}: {e}"));
        scratch::write_exec(&root.join(LINT), &lint);
        let repo = Repo(root);
        repo.git(&["init", "-q", "-b", "main", "."]);
        repo.git(&["config", "user.email", "t@t"]);
        repo.git(&["config", "user.name", "t"]);
        repo.write(path, body);
        repo.commit("trunk");
        repo.git(&["checkout", "-q", "-b", "car"]);
        repo
    }

    fn git(&self, args: &[&str]) {
        let out = git_config_isolated(&mut Command::new("git"))
            .args(args)
            .current_dir(&self.0)
            .output()
            .unwrap_or_else(|e| panic!("spawn git {args:?}: {e}"));
        assert!(
            out.status.success(),
            "fixture git {args:?} failed in {}: {}{}",
            self.0.display(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn write(&self, path: &str, body: &str) {
        let to = self.0.join(path);
        scratch::create_dir(to.parent().expect("a parent"));
        scratch::write_file(&to, body);
    }

    fn commit(&self, msg: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-qm", msg]);
    }

    fn run(&self) -> (i32, String) {
        let out = git_config_isolated(&mut Command::new("bash"))
            .arg(self.0.join(LINT))
            .current_dir(&self.0)
            // The fixture has only `main`; naming it keeps the test
            // independent of any remote-tracking ref.
            .env("BOSS_TRUNK_REF", "main")
            // Every case here is a car that has a trunk (backlog 2d28df78).
            .env_remove("BOSS_TRUNK")
            .output()
            .unwrap_or_else(|e| panic!("spawn {LINT}: {e}"));
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.code().unwrap_or(-1), text)
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn assert_clean(code: i32, out: &str, why: &str) {
    assert_eq!(code, 0, "{why}: the lint must pass:\n{out}");
    assert!(
        out.contains("priority-is-read-through-its-reader: clean"),
        "{why}: a pass says `clean`:\n{out}"
    );
}

fn assert_refused(code: i32, out: &str, path: &str, why: &str) {
    assert_eq!(code, 1, "{why}: the lint must refuse:\n{out}");
    assert!(
        out.contains("VIOLATION: priority-is-read-through-its-reader") && out.contains(path),
        "{why}: the refusal names {path}:\n{out}"
    );
    assert!(
        out.contains("boss_core::priority"),
        "{why}: the refusal names the reader to use:\n{out}"
    );
}

/// What a refusal says of the one planted line: Rust or TypeScript, the
/// file and line are named (car 2b-2a: the web lost its ratchet counts).
fn assert_counted(out: &str, path: &str, why: &str) {
    assert!(
        out.contains(&format!("{path}:")),
        "{why}: the line is named: {out}"
    );
}

/// Car 2b-1 (2026-12-06) moved every Rust reader onto
/// `boss_core::priority` and car 2b-2a (2026-12-07) every web reader onto
/// `apps/web/src/jobs/priority.ts`, so neither half holds such a line and
/// both refuse one — a comparison the trunk ALREADY holds included, since
/// the trunk is no baseline in either.
#[test]
fn a_comparison_is_refused_even_where_the_trunk_holds_it() {
    for (tag, path, body, line) in [
        (
            "rust-held",
            ESCALATION,
            ONE_ARM,
            "matches!(p, Priority::Urgent)",
        ),
        ("web-held", RECEIVING, ONE_LINE, "r.priority === 'urgent'"),
    ] {
        let repo = Repo::with_trunk_holding(tag, path, body);
        let (code, out) = repo.run();
        assert_refused(code, &out, path, tag);
        assert!(out.contains(line), "{tag}: the line: {out}");
    }
}

#[test]
fn a_clean_tree_is_clean_and_says_both_halves_hold_none() {
    let repo = Repo::with_trunk("unchanged");
    let (code, out) = repo.run();
    assert_clean(code, &out, "a clean tree");
    assert!(
        out.contains("Rust and the web hold no literal priority comparison"),
        "{out}"
    );
}

/// With no trunk to read, the refusal needs none: the lint answers the
/// same on a checkout whose only branch is the car, which is where the
/// public mirror stands (backlog 2d28df78) — so it no longer sources
/// `lib/trunk-ref.sh` or declares `BOSS_TRUNK=none`.
#[test]
fn the_refusal_needs_no_trunk() {
    let repo = Repo::with_trunk_holding("no-trunk", RECEIVING, ONE_LINE);
    repo.git(&["branch", "-q", "-D", "main"]);
    let (code, out) = repo.run();
    assert_refused(code, &out, RECEIVING, "no trunk in the checkout");
    let lint = std::fs::read_to_string(repo_root().join(LINT)).expect("read the lint");
    // Code, not the header's history, which names the lib it left.
    assert!(
        !lint
            .lines()
            .any(|l| !l.trim_start().starts_with('#') && l.contains("trunk-ref.sh")),
        "the lint sources no trunk lib"
    );
}

#[test]
fn a_new_files_first_comparison_is_refused_in_rust_and_typescript() {
    for (tag, path, body) in [
        (
            "new-rust",
            "crates/core/boss-jobs/src/outranks.rs",
            "let urgent = job.priority == \"urgent\";\n",
        ),
        (
            "new-ts",
            "apps/web/src/jobs/position.ts",
            "export const loud = (p: string) => p === 'emergency';\n",
        ),
        (
            "new-arm",
            "crates/core/boss-jobs/src/station_queue.rs",
            "match p {\n    Priority::Urgent => 1,\n    _ => 2,\n}\n",
        ),
    ] {
        let repo = Repo::with_trunk(tag);
        repo.write(path, body);
        repo.commit("car");
        let (code, out) = repo.run();
        assert_refused(code, &out, path, tag);
        assert_counted(&out, path, tag);
    }
}

/// The shapes the tree's word and RANK tables actually take, each planted
/// alone in a new file. Review c2b417b9 (B1, 2026-12-06) found the lint
/// counted only `==`/`!=` beside the two words, so a fresh
/// `match p { "emergency" => 0, "urgent" => 1, _ => 2 }` passed it clean
/// while the README said the tables could not grow back. Each case here
/// is copied from the shape of a table standing on the trunk:
/// `top_board.rs`'s `priority_rank` (a word match arm), the dispatcher's
/// `common.rs` (`matches!` over the words), `train/cars.rs` (a tuple rank
/// pair), `jobs/position.ts` and `me/assignments.ts` (an object rank
/// table), `jobs/types.ts` (a union of the words), and a TypeScript
/// `switch`.
#[test]
fn every_word_table_shape_is_refused_in_a_new_file() {
    for (tag, path, body) in [
        (
            "word-arm",
            "crates/orchestrators/boss-cli/src/rank.rs",
            "fn rank(p: &str) -> u8 {\n    match p {\n        \"emergency\" => 0,\n        _ => 2,\n    }\n}\n",
        ),
        (
            "word-matches",
            "crates/core/boss-dispatcher/src/escalate.rs",
            "let hot = matches!(from, \"standard\" | \"urgent\");\n",
        ),
        (
            "word-alternation-head",
            "crates/core/boss-dispatcher/src/loud.rs",
            "let hot = matches!(from, \"emergency\" | \"standard\");\n",
        ),
        (
            "ts-union",
            "apps/web/src/jobs/band.ts",
            "type Hot = 'standard' | 'urgent';\n",
        ),
        (
            "ts-case",
            "apps/web/src/jobs/switch.ts",
            "switch (p) {\n  case 'urgent':\n    return 1;\n}\n",
        ),
        (
            "tuple-rank",
            "crates/orchestrators/boss-cli/src/train/order.rs",
            "let ranks = [(\"standard\", 2), (\"urgent\", 1)];\n",
        ),
        (
            "object-rank",
            "apps/web/src/me/order.ts",
            "const RANK = {\n  standard: 2,\n  emergency: 0,\n};\n",
        ),
        (
            "quoted-object-rank",
            "apps/web/src/me/quoted.ts",
            "const RANK = { 'urgent': 1 };\n",
        ),
    ] {
        let repo = Repo::with_trunk(tag);
        repo.write(path, body);
        repo.commit("car");
        let (code, out) = repo.run();
        assert_refused(code, &out, path, tag);
        assert_counted(&out, path, tag);
    }
}

/// The Option-wrapped equality and arm, and the guarded arm. Review
/// fc5e3ba8 (B2, 2026-12-06) found every word form needed the quote next
/// to its operator, so `== Some("urgent")` — the usual way this tree
/// compares a JSON string field (`git grep -c -E '[=!]= Some\("'` counted
/// 588 lines in crates/*/src), and the shape of dispatcher `common.rs`'s
/// own `!= Some("scheduled")` two lines above a counted site — passed
/// clean while the header said an equality and an arm were counted. Each
/// case is one of that review's reproductions (C13-C17), plus the same
/// wrapping around an enum variant, which the header also claims.
#[test]
fn an_option_wrapped_or_guarded_comparison_is_refused_in_a_new_file() {
    for (tag, path, body) in [
        (
            "some-eq",
            "crates/core/boss-dispatcher/src/hot.rs",
            "if job.get(\"priority\").and_then(Value::as_str) == Some(\"urgent\") {\n}\n",
        ),
        (
            "some-ne",
            "crates/core/boss-dispatcher/src/cold.rs",
            "if job.get(\"priority\").and_then(Value::as_str) != Some(\"emergency\") {\n}\n",
        ),
        (
            "some-eq-left",
            "crates/core/boss-dispatcher/src/left.rs",
            "let hot = Some(\"urgent\") == p.as_deref();\n",
        ),
        (
            "some-arm",
            "crates/orchestrators/boss-cli/src/some_rank.rs",
            "match p.as_deref() {\n    Some(\"emergency\") => 0,\n    _ => 2,\n}\n",
        ),
        (
            "guarded-arm",
            "crates/orchestrators/boss-cli/src/guarded.rs",
            "match p {\n    \"urgent\" if held => 1,\n    _ => 2,\n}\n",
        ),
        (
            "some-matches",
            "crates/core/boss-dispatcher/src/one.rs",
            "let hot = matches!(p.as_deref(), Some(\"urgent\"));\n",
        ),
        (
            "some-variant-eq",
            "crates/core/boss-jobs/src/some_variant.rs",
            "let hot = job.priority == Some(Priority::Urgent);\n",
        ),
        (
            "some-variant-arm",
            "crates/core/boss-jobs/src/some_variant_arm.rs",
            "match p {\n    Some(Priority::Emergency) => 0,\n    _ => 2,\n}\n",
        ),
        (
            "guarded-variant-arm",
            "crates/core/boss-jobs/src/guarded_variant.rs",
            "match p {\n    Priority::Urgent if held => 1,\n    _ => 2,\n}\n",
        ),
        // Car 2b-1: a variant spelt with its path is the same comparison,
        // and passed clean before the variant pattern took a path.
        (
            "path-qualified-variant",
            "crates/core/boss-jobs/src/qualified.rs",
            "let hot = job.priority == boss_core::job::Priority::Urgent;\nlet cold = Some(boss_core::job::Priority::Scheduled) != p;\n",
        ),
        (
            "ts-word-before-a-name",
            "apps/web/src/jobs/named.ts",
            "type Hot = 'urgent' | Band;\n",
        ),
        (
            "ts-leading-bar-union",
            "apps/web/src/jobs/hot.ts",
            "type Hot =\n  | 'standard'\n  | 'urgent';\n",
        ),
        // Counted, and named so in the header: a counter's initialiser
        // has exactly a rank table's shape, and a line-based heuristic
        // cannot tell them apart. It is a loud false refusal, never a
        // silent pass.
        (
            "counter-initialiser",
            "crates/core/boss-jobs/src/tally.rs",
            "let t = Tally { urgent: 0, emergency: 0 };\n",
        ),
        (
            "unquoted-key-in-display-text",
            "crates/orchestrators/boss-cli/src/open.rs",
            "println!(\"open urgent: 0\");\n",
        ),
    ] {
        let repo = Repo::with_trunk(tag);
        repo.write(path, body);
        repo.commit("car");
        let (code, out) = repo.run();
        assert_refused(code, &out, path, tag);
        assert_counted(&out, path, tag);
    }
}

/// The shapes review 1157e2b7 (2026-12-06) found passing the Rust
/// refusal, each planted alone. B1: an operand wrapped in a call — `rank`
/// and `level` give each variant its own number, so
/// `rank(p) == rank(Priority::Urgent)` is exactly `p == Priority::Urgent`,
/// and five production readers on the car's head took that form (one of
/// them the receiving tally that still missed emergency). B2: Rust's
/// single-variant test is a pattern, `if let` / `let … else` /
/// `while let`, and `.eq` / `.ne` / `.eq_ignore_ascii_case` are the
/// equality as a method. N1: a glob, grouped or aliased import of the
/// variants hides every later arm from a line-based scan, so the import
/// itself is the line refused.
#[test]
fn a_wrapped_pattern_method_or_imported_comparison_is_refused_in_a_new_file() {
    for (tag, path, body) in [
        (
            "rank-wrapped-right",
            "crates/core/boss-jobs/src/wrapped.rs",
            "let hot = rank(j.priority) == rank(Priority::Urgent);\n",
        ),
        (
            "level-wrapped-left",
            "crates/core/boss-jobs/src/wrapped_left.rs",
            "if level(Priority::Emergency) != level(p) {\n}\n",
        ),
        (
            "path-call-on-its-own-line",
            "crates/core/boss-jobs/src/receiving_shape.rs",
            "let urgent = boss_core::priority::rank(j.priority)\n    == boss_core::priority::rank(boss_core::job::Priority::Urgent);\n",
        ),
        (
            "some-of-a-call",
            "crates/orchestrators/boss-cli/src/drain.rs",
            "if on_wire(v).map(rank) == Some(rank(Priority::Urgent)) {\n}\n",
        ),
        (
            "a-reference",
            "crates/core/boss-jobs/src/by_ref.rs",
            "let hot = p == &Priority::Urgent;\n",
        ),
        (
            "if-let-some",
            "crates/core/boss-jobs/src/if_let.rs",
            "if let Some(Priority::Urgent) = job.priority {\n}\n",
        ),
        (
            "if-let-bare",
            "crates/core/boss-jobs/src/if_let_bare.rs",
            "if let Priority::Emergency = p {\n}\n",
        ),
        (
            "let-else",
            "crates/core/boss-jobs/src/let_else.rs",
            "let Priority::Urgent = p else { return };\n",
        ),
        (
            "while-let",
            "crates/core/boss-jobs/src/while_let.rs",
            "while let Some(Priority::Urgent) = it.next() {\n}\n",
        ),
        (
            "if-let-word",
            "crates/core/boss-jobs/src/if_let_word.rs",
            "if let Some(\"urgent\") = p.as_deref() {\n}\n",
        ),
        (
            "eq-variant",
            "crates/core/boss-jobs/src/eq_variant.rs",
            "let hot = p.eq(&Priority::Urgent);\n",
        ),
        (
            "ne-variant",
            "crates/core/boss-jobs/src/ne_variant.rs",
            "let cold = p.ne(&Priority::Scheduled);\n",
        ),
        (
            "eq-word",
            "crates/core/boss-jobs/src/eq_word.rs",
            "let hot = w.eq(\"urgent\");\n",
        ),
        (
            "eq-ignore-case-word",
            "crates/core/boss-jobs/src/eq_case.rs",
            "let hot = word.eq_ignore_ascii_case(\"emergency\");\n",
        ),
        (
            "glob-import",
            "crates/core/boss-jobs/src/glob.rs",
            "use boss_core::job::Priority::*;\nfn r(p: Priority) -> u8 {\n    match p {\n        Urgent | Emergency => 0,\n        _ => 1,\n    }\n}\n",
        ),
        (
            "grouped-import",
            "crates/core/boss-jobs/src/grouped.rs",
            "use boss_core::job::Priority::{Emergency, Urgent};\n",
        ),
        (
            "alias-import",
            "crates/core/boss-jobs/src/alias.rs",
            "use boss_core::job::Priority as P;\nfn r(p: P) -> u8 {\n    match p {\n        P::Urgent => 0,\n        _ => 1,\n    }\n}\n",
        ),
    ] {
        let repo = Repo::with_trunk(tag);
        repo.write(path, body);
        repo.commit("car");
        let (code, out) = repo.run();
        assert_refused(code, &out, path, tag);
        assert_counted(&out, path, tag);
    }
}

/// Review feca7480 (F1, F2; 2026-12-06) found two shapes the header
/// claimed that the pattern did not see. F1: the method equality counted
/// only an operand inside the call's parens, so the same equality with
/// the operand as the RECEIVER — `Priority::Urgent.eq(&p)`,
/// `"emergency".eq_ignore_ascii_case(w)` — passed, while `==` already
/// counted either side. F2: the import rule counted a glob, a group or an
/// alias of the type, but not an import naming ONE variant, after which
/// `p == Urgent` is invisible to a line scan; the import is the line
/// refused, and the comparison after it rides on that refusal.
#[test]
fn a_receiver_side_method_or_a_single_variant_import_is_refused_in_a_new_file() {
    for (tag, path, body) in [
        (
            "variant-receiver-eq",
            "crates/core/boss-jobs/src/receiver_eq.rs",
            "let a1 = Priority::Urgent.eq(&p);\n",
        ),
        (
            "path-variant-receiver-ne",
            "crates/core/boss-jobs/src/receiver_ne.rs",
            "let a2 = boss_core::job::Priority::Emergency.ne(&p);\n",
        ),
        (
            "word-receiver-eq",
            "crates/core/boss-jobs/src/receiver_word_eq.rs",
            "let a3 = \"urgent\".eq(w);\n",
        ),
        (
            "word-receiver-eq-ignore-case",
            "crates/core/boss-jobs/src/receiver_word_case.rs",
            "let a4 = \"emergency\".eq_ignore_ascii_case(w);\n",
        ),
        (
            "single-variant-import",
            "crates/core/boss-jobs/src/one_variant.rs",
            "use boss_core::job::Priority::Urgent;\nfn hot(p: Priority) -> bool {\n    p == Urgent\n}\n",
        ),
        (
            "single-variant-in-a-group",
            "crates/core/boss-jobs/src/one_variant_grouped.rs",
            "use boss_core::job::{Job, Priority::Emergency};\n",
        ),
    ] {
        let repo = Repo::with_trunk(tag);
        repo.write(path, body);
        repo.commit("car");
        let (code, out) = repo.run();
        assert_refused(code, &out, path, tag);
        assert_counted(&out, path, tag);
    }
}

/// Review 77be069f (F3, 2026-12-07) found every import shape passing
/// when its path BEGINS with the type's own name — `use Priority::Urgent;`,
/// its group, its glob and its alias — which is how this tree most often
/// imports an enum's variants (`use RegionState::{Attention, Full,
/// Troubled};` in region_states.rs; 19 of 30 variant imports in
/// crates/*/src measured by the review). The import alternative wanted
/// `::`, `{`, a comma or a space before `Priority`, and `use` had already
/// taken the only space. Each form is planted with the comparison it
/// hides after it, and the refusal must name the import, line 1, as the
/// line counted.
#[test]
fn an_import_whose_path_begins_with_the_type_is_refused_in_a_new_file() {
    for (tag, path, body) in [
        (
            "bare-single-variant",
            "crates/core/boss-jobs/src/bare_one.rs",
            "use Priority::Urgent;\nfn hot(p: Priority) -> bool {\n    p == Urgent\n}\n",
        ),
        (
            "bare-group",
            "crates/core/boss-jobs/src/bare_group.rs",
            "use Priority::{Emergency, Urgent};\nfn r(p: Priority) -> u8 {\n    match p {\n        Urgent | Emergency => 0,\n        _ => 1,\n    }\n}\n",
        ),
        (
            "bare-glob",
            "crates/core/boss-jobs/src/bare_glob.rs",
            "use Priority::*;\nfn hot(p: Priority) -> bool {\n    p == Urgent\n}\n",
        ),
        (
            "bare-alias",
            "crates/core/boss-jobs/src/bare_alias.rs",
            "use Priority as P;\nfn r(p: P) -> u8 {\n    match p {\n        P::Urgent => 0,\n        _ => 1,\n    }\n}\n",
        ),
        (
            "bare-pub-crate-single-variant",
            "crates/core/boss-jobs/src/bare_pub.rs",
            "pub(crate) use Priority::Scheduled;\n",
        ),
    ] {
        let repo = Repo::with_trunk(tag);
        repo.write(path, body);
        repo.commit("car");
        let (code, out) = repo.run();
        assert_refused(code, &out, path, tag);
        let import = body.lines().next().expect("an import line");
        assert!(
            out.contains(&format!("{path}:1:{import}")),
            "{tag}: the refusal names the import as the line counted:\n{out}"
        );
    }
}

/// The other side of F3's fix: an import that begins with a name which
/// only ENDS or BEGINS with `Priority` — `BulletinPriority`'s own
/// variants, a `PriorityBand` type — and the type's own import, written
/// bare or through a path, stay uncounted.
#[test]
fn a_bare_import_of_another_type_or_of_the_type_itself_is_not_read() {
    for (tag, path, body) in [
        (
            "bare-bulletin-variant",
            "crates/core/boss-content/src/bulletin_use.rs",
            "use BulletinPriority::Urgent;\nuse BulletinPriority::{Normal, Pinned};\nuse BulletinPriority::*;\nuse BulletinPriority as B;\n",
        ),
        (
            "bare-type-beginning-with-the-name",
            "crates/core/boss-jobs/src/band_use.rs",
            "use PriorityBand::Critical;\nuse PriorityBands::*;\n",
        ),
        (
            "the-type-itself",
            "crates/core/boss-jobs/src/type_use.rs",
            "use boss_core::job::Priority;\nuse boss_core::job::{Job, Priority};\npub use crate::job::Priority;\n",
        ),
    ] {
        let repo = Repo::with_trunk(tag);
        repo.write(path, body);
        repo.commit("car");
        let (code, out) = repo.run();
        assert_clean(code, &out, tag);
    }
}

/// Review 77be069f's non-blocking notes, held where the header puts them
/// so the lists stay true. N1-N3 compare and pass, listed under NOT
/// COUNTED: fully-qualified call syntax (`PartialEq::eq(&p,
/// &Priority::Urgent)`, `Priority::eq(…)`, `str::eq("urgent", w)`), a
/// left operand followed by a method call (`Priority::Urgent.word() ==
/// w`, `"urgent".to_owned() == w`), and a WORD reached through a const.
#[test]
fn qualified_calls_a_method_on_the_left_and_a_word_const_are_not_read() {
    for (tag, path, body) in [
        (
            "fully-qualified-call",
            "crates/core/boss-jobs/src/ufcs.rs",
            "let a = PartialEq::eq(&p, &Priority::Urgent);\nlet b = Priority::eq(&p, &Priority::Urgent);\nlet c = str::eq(\"urgent\", w);\n",
        ),
        (
            "left-operand-then-a-method",
            "crates/core/boss-jobs/src/left_method.rs",
            "let a = Priority::Urgent.word() == w;\nlet b = \"urgent\".to_owned() == w;\n",
        ),
        (
            "word-through-a-const",
            "crates/core/boss-jobs/src/word_const.rs",
            "const URGENT: &str = \"urgent\";\nlet hot = w == URGENT;\n",
        ),
    ] {
        let repo = Repo::with_trunk(tag);
        repo.write(path, body);
        repo.commit("car");
        let (code, out) = repo.run();
        assert_clean(code, &out, tag);
    }
}

/// Review 77be069f's N4, listed under ALSO COUNTED: a variant operand has
/// no left boundary, so `BulletinPriority::Urgent` compared by `==` or by
/// the method is refused as if it were `Priority::Urgent`. No line in the
/// tree has the shape; a loud refusal, never a silent pass.
#[test]
fn a_bulletin_variant_compared_is_counted_as_a_priority() {
    for (tag, path, body) in [
        (
            "bulletin-receiver-eq",
            "crates/core/boss-content/src/bulletin_eq.rs",
            "let hot = BulletinPriority::Urgent.eq(&b);\n",
        ),
        (
            "bulletin-left-of-equality",
            "crates/core/boss-content/src/bulletin_cmp.rs",
            "let hot = BulletinPriority::Urgent == b;\n",
        ),
    ] {
        let repo = Repo::with_trunk(tag);
        repo.write(path, body);
        repo.commit("car");
        let (code, out) = repo.run();
        assert_refused(code, &out, path, tag);
        assert_counted(&out, path, tag);
    }
}

/// What review feca7480 named as passing but not disclaimed, now listed
/// under the header's NOT COUNTED and pinned here so the list stays true:
/// `Self::` inside an impl for the type (a line cannot tell it from
/// `BulletinPriority`'s own `Self::Urgent => 0`), a variant array's
/// `.contains(&p)`, indirection through a const or a type alias, a
/// comparison of the rank NUMBER, a raw string, and a capitalised word.
/// Beside them, the receiver-side widening's writers: a variant or word
/// receiving any other method, and a variant named in an expression
/// rather than an import; and the single-variant import's edges: an
/// import spread one name per line, a name that only begins with a
/// variant's, and `BulletinPriority`'s own variant.
#[test]
fn self_variants_a_variant_array_and_indirection_are_not_read() {
    for (tag, path, body) in [
        (
            "self-in-an-impl",
            "crates/core/boss-core/src/job_impl.rs",
            "impl Priority {\n    fn hot(self) -> bool {\n        matches!(self, Self::Urgent | Self::Emergency)\n    }\n}\n",
        ),
        (
            "variant-array-contains",
            "crates/core/boss-jobs/src/array.rs",
            "let hot = [Priority::Urgent, Priority::Emergency].contains(&p);\n",
        ),
        (
            "through-a-const",
            "crates/core/boss-jobs/src/through_const.rs",
            "const HOT: Priority = Priority::Urgent;\nlet hot = p == HOT;\n",
        ),
        (
            "through-a-type-alias",
            "crates/core/boss-jobs/src/through_alias.rs",
            "type P2 = boss_core::job::Priority;\nlet hot = matches!(p, P2::Urgent);\n",
        ),
        (
            "the-rank-number",
            "crates/core/boss-jobs/src/rank_number.rs",
            "let hot = rank(p) == 1;\n",
        ),
        (
            "raw-or-capitalised-word",
            "crates/core/boss-jobs/src/raw_word.rs",
            "let a = w == r\"urgent\";\nlet b = w.eq_ignore_ascii_case(\"URGENT\");\n",
        ),
        (
            "receiver-of-another-method",
            "crates/core/boss-jobs/src/other_method.rs",
            "let w = \"urgent\".to_string();\nlet s = Priority::Urgent.word();\n",
        ),
        (
            "variant-in-an-expression-not-an-import",
            "crates/core/boss-jobs/src/expression.rs",
            "let used = vec![Priority::Urgent];\n",
        ),
        (
            "import-spread-one-name-per-line",
            "crates/core/boss-jobs/src/spread_import.rs",
            "use boss_core::job::{\n    Job,\n    Priority::Urgent,\n};\n",
        ),
        (
            "a-variant-named-like-a-prefix",
            "crates/core/boss-jobs/src/prefix.rs",
            "use boss_core::job::Priority::UrgentLike;\nuse boss_content::BulletinPriority::Urgent;\n",
        ),
    ] {
        let repo = Repo::with_trunk(tag);
        repo.write(path, body);
        repo.commit("car");
        let (code, out) = repo.run();
        assert_clean(code, &out, tag);
    }
}

/// The other side of review 1157e2b7's widening: a variant WRITTEN or
/// RANKED is not a comparison. An assignment of a variant or of its rank,
/// an ordering of ranks (`<`, which the review read as a genuine rank
/// read), a let-else binding no variant, a variant passed beside an
/// unrelated `==`, the ordinary import of the type, and a test's
/// `assert_eq!`, which pins a value rather than reads one.
#[test]
fn a_rank_ordering_a_written_variant_and_the_type_import_are_not_read() {
    for (tag, path, body) in [
        (
            "assigned-variant",
            "crates/core/boss-jobs/src/assigned.rs",
            "let p = Priority::Urgent;\nlet floor = rank(Priority::Standard);\n",
        ),
        (
            "rank-ordering",
            "crates/core/boss-jobs/src/ordering.rs",
            "if rank(p) < rank(Priority::Standard) {\n}\nlet first = level(p) <= level(Priority::Urgent);\n",
        ),
        (
            "let-else-no-variant",
            "crates/core/boss-jobs/src/let_else_plain.rs",
            "let Some(p) = on_wire(v) else { return };\n",
        ),
        (
            "variant-beside-an-equality",
            "crates/core/boss-jobs/src/beside.rs",
            "file(Priority::Urgent, a == b);\n",
        ),
        (
            "type-import",
            "crates/core/boss-jobs/src/import.rs",
            "use boss_core::job::{Job, Priority};\nuse boss_core::job::Priority;\n",
        ),
        (
            "test-assert",
            "crates/core/boss-jobs/src/pinned.rs",
            "assert_eq!(job.priority, Priority::Urgent);\n",
        ),
    ] {
        let repo = Repo::with_trunk(tag);
        repo.write(path, body);
        repo.commit("car");
        let (code, out) = repo.run();
        assert_clean(code, &out, tag);
    }
}

/// The writer side of the bar and of the rank key. Review fc5e3ba8 (N1,
/// 2026-12-06) found the alternation form counted any bar before the
/// word, so a closure or a default that WRITES the word — an argument or
/// an assignment, which the header says are not counted — was refused
/// as a comparison, and the rank-key form counted display text that
/// opens with the word. Each is planted alone, beside the Option-wrapped
/// writers the B2 widening must not start counting.
#[test]
fn a_closure_or_default_writing_the_word_is_not_read() {
    for (tag, path, body) in [
        (
            "closure-default",
            "crates/core/boss-gateway/src/default.rs",
            "let p = given.unwrap_or_else(|| \"urgent\");\n",
        ),
        (
            "ts-or-default",
            "apps/web/src/jobs/default.ts",
            "const p = given || 'urgent';\n",
        ),
        (
            "closure-map",
            "crates/core/boss-gateway/src/map.rs",
            "let words = rows.iter().map(|_| \"urgent\").collect::<Vec<_>>();\n",
        ),
        (
            "display-text",
            "crates/orchestrators/boss-cli/src/say.rs",
            "println!(\"emergency: 0 open\");\n",
        ),
        (
            "some-assigned",
            "crates/core/boss-gateway/src/some_word.rs",
            "let p = Some(\"urgent\");\nlet row = Row { priority: Some(\"emergency\"), title };\n",
        ),
    ] {
        let repo = Repo::with_trunk(tag);
        repo.write(path, body);
        repo.commit("car");
        let (code, out) = repo.run();
        assert_clean(code, &out, tag);
    }
}

/// The rest of the header's NOT COUNTED list, each planted alone so the
/// prose cannot claim a boundary no fixture holds: a TypeScript enum
/// member (an assignment), a list of the words with no rank, a word after
/// a bar whose left operand is a bare type name, and a match arm split so
/// that the word and its `=>` sit on different lines.
#[test]
fn a_list_a_name_union_an_enum_member_and_a_split_arm_are_not_read() {
    for (tag, path, body) in [
        (
            "ts-enum-member",
            "apps/web/src/jobs/word.ts",
            "enum P {\n  Urgent = 'urgent',\n}\n",
        ),
        (
            "word-list",
            "crates/core/boss-gateway/src/words.rs",
            "const HOT: [&str; 2] = [\"emergency\", \"urgent\"];\n",
        ),
        (
            "name-then-word",
            "apps/web/src/jobs/loose.ts",
            "type Loose = Band | 'urgent';\n",
        ),
        (
            "split-arm",
            "crates/orchestrators/boss-cli/src/split.rs",
            "match p {\n    \"urgent\"\n        => 1,\n    _ => 2,\n}\n",
        ),
    ] {
        let repo = Repo::with_trunk(tag);
        repo.write(path, body);
        repo.commit("car");
        let (code, out) = repo.run();
        assert_clean(code, &out, tag);
    }
}

/// The boundary on the other side: a word WRITTEN — the value of a match
/// arm that serialises the enum, a JSON body's `"priority": "urgent"`, a
/// plain argument — is a writer, which car 2b moves, not a comparison.
/// Counting it would ratchet every alarm filer as a table.
#[test]
fn a_word_written_as_a_value_is_not_read() {
    let repo = Repo::with_trunk("writers");
    repo.write(
        "crates/core/boss-jobs/src/word.rs",
        "fn word(self) -> &'static str {\n    match self {\n        Self::Urgent => \"urgent\",\n        _ => \"emergency\",\n    }\n}\n",
    );
    repo.write(
        "crates/core/boss-gateway/src/alarm.rs",
        "let body = json!({\"title\": t, \"priority\": \"urgent\"});\nfile(\"urgent\", t);\n",
    );
    repo.commit("car");
    let (code, out) = repo.run();
    assert_clean(code, &out, "a word written, not compared");
}

#[test]
fn an_uncommitted_new_file_is_seen_before_it_is_added() {
    let repo = Repo::with_trunk("untracked");
    repo.write(
        "apps/web/src/me/assignments.ts",
        "const hot = row.priority === 'urgent';\n",
    );
    let (code, out) = repo.run();
    assert_refused(code, &out, "apps/web/src/me/assignments.ts", "untracked");
}

#[test]
fn removing_a_comparison_is_clean() {
    let repo = Repo::with_trunk("removed");
    repo.write(
        RECEIVING,
        "export const urgent = (rows: Row[]) => rows.filter((r) => r.priority_band?.first_dispatch_guard).length;\n",
    );
    repo.commit("car");
    let (code, out) = repo.run();
    assert_clean(code, &out, "a comparison moved onto the reader");
}

#[test]
fn the_reader_tests_and_other_scheduled_words_are_not_read() {
    let repo = Repo::with_trunk("exempt");
    repo.write(
        "crates/core/boss-core/src/priority.rs",
        "match p {\n    Priority::Emergency => 0,\n    Priority::Urgent => 1,\n}\n",
    );
    repo.write(
        "apps/web/src/jobs/priority.ts",
        "export const isUrgent = (p: unknown): boolean => p === 'urgent';\n",
    );
    repo.write(
        "crates/core/boss-jobs/tests/escalation.rs",
        "assert!(job.priority == Priority::Urgent);\n",
    );
    repo.write(
        "apps/web/src/jobs/position.test.ts",
        "expect(row.priority === 'urgent').toBe(true);\n",
    );
    repo.write(
        "apps/web/src/it/credentials/credentials.ts",
        "if (c.rotationPolicy === 'scheduled') {}\n",
    );
    repo.commit("car");
    let (code, out) = repo.run();
    assert_clean(
        code,
        &out,
        "the two readers, a tests/ file, a .test.ts and a rotation policy",
    );
}
