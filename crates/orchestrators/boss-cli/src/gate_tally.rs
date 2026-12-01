//! Which tests fail across gates — a tally over the receipts' `fails`
//! (backlog 1a75675a), printed by `boss channels --stages`.
//!
//! WHY. Every red gate's receipt names the test that failed and where,
//! and nothing counted those names across gates: 76 of W42's 100 failed
//! gates failed check `test` alone. A test failing on many unrelated
//! branches was visible only to someone parsing receipts by hand, so the
//! flakes in the backlog were each found singly by a builder who hit one.
//!
//! WHAT IT DOES NOT SAY. A test on several branches is a candidate to
//! read, never a flake verdict: a common regression, a shared machine
//! fault and a relaunch of one head look the same from here. So the two
//! facts the record already holds are printed beside the count and not
//! folded into it: the reds a green at the SAME head answered
//! (`boss_jobs::flake`), and the reds recorded as a machine fault
//! (`boss_jobs::failure_facts`).
//!
//! ONE GATE COUNTS ONCE for a test however many entries name it, and a
//! name is held to its check and the file it panicked in, so two
//! binaries' tests of one name are listed apart. What a receipt does not
//! say is counted as unsaid: no receipt, one that is not JSON, a list the
//! runner cut, a failure naming no test.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use crate::stage_timing::{Lane, lane, picked, picked_str, verdict, verdict_step};

/// Tests listed per lane, most branches first; the rest are counted. The
/// output is pasted onto a retro's step, so it does not grow with a week.
const TESTS_LISTED: usize = 40;
/// Gate ids printed beside a test.
const IDS_LISTED: usize = 4;
/// Where [`mark`] records why a red gate has no receipt to read.
const STANDING: &str = "receipt_standing";

/// A test as a receipt names it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Test {
    pub(crate) check: String,
    pub(crate) name: String,
    /// The file it panicked in, or its spec file; empty when none is named.
    pub(crate) file: String,
}

/// The test one `fails` entry names, or `None`: a roll-up, a compile
/// error, a lint's own line. The shapes are infra/gate-runner/run.sh's
/// `detail`, and nothing is invented from a line that is not one of them.
pub(crate) fn test_of(entry: &str) -> Option<Test> {
    let check = boss_jobs::failure_facts::gate_check_names(&[entry.to_string()]).pop()?;
    let rest = entry.split_once(": ")?.1.trim_start();
    let found = |name: &str, file: &str| {
        Some(Test {
            check: check.clone(),
            name: name.trim().to_string(),
            file: file.trim().to_string(),
        })
    };
    // Playwright: `| ✘ 426 [chromium] › tests/x.spec.ts:61:3 › title (1.3s)`.
    // The ordinal, the line and the duration move between runs.
    if let Some(cross) = rest.strip_prefix("| ✘ ") {
        let mut parts = cross.splitn(3, " › ");
        let (_, at, title) = (parts.next()?, parts.next()?, parts.next()?);
        let title = title.rsplit_once(" (").map_or(title, |(t, _)| t);
        return found(title, at.split(':').next()?);
    }
    let (head, tail) = rest.split_once(" - ")?;
    // bun: `<file> - (fail) <title> [12.00ms] - <why>`. A title may hold
    // the separator, so the duration bun ends it with is looked for first.
    if let Some(said) = tail.strip_prefix("(fail) ") {
        let end = said
            .match_indices(" - ")
            .map(|(i, _)| i)
            .find(|i| said[..*i].ends_with("ms]"))
            .or_else(|| said.find(" - "))
            .unwrap_or(said.len());
        let title = said[..end]
            .rsplit_once(" [")
            .filter(|(_, d)| d.ends_with("ms]"))
            .map_or(&said[..end], |(t, _)| t);
        return found(title, head);
    }
    if tail.starts_with("exit ") && tail.contains(", run alone, with no (fail) line") {
        return found("(the whole file)", head);
    }
    // cargo: the name, then its panic, or the reason there is none.
    if tail.starts_with("FAILED, with no panic line") {
        return found(head, "");
    }
    let own = tail.strip_prefix("panicked at ").or_else(|| {
        tail.starts_with("after ")
            .then(|| tail.split_once("its own thread panicked at "))?
            .map(|(_, at)| at)
    })?;
    found(head, own.split(':').next()?)
}

/// Did the runner cut this receipt's list: a check's names past its
/// bound, or the list at the receipt's own? The unread names are unknown.
fn cut(fails: &[&str]) -> bool {
    fails.len() >= boss_jobs::failure_facts::RECEIPT_TOTAL_ENTRIES
        || fails.iter().any(|f| {
            // Anchored on the runner's own marker, so a failing test that
            // quotes one in its message does not read as a cut.
            let said = f.split_once(": ").map_or(*f, |(_, rest)| rest);
            (f.starts_with("+ ") || said.starts_with("+ ")) && said.contains(" more ")
        })
}

/// Is this a red whose receipt the listing's pick found nothing of?
pub(crate) fn unpicked(gate: &Value) -> bool {
    let step = verdict_step(gate);
    verdict(gate) == "failed"
        && picked(step, "receipt.checks").is_null()
        && picked(step, "receipt.fails").is_null()
}

/// Record on the row why, from the whole packet: no receipt, or one that
/// is not the runner's document.
pub(crate) fn mark(gate: &mut Value, whole: &Value) {
    let raw = crate::stage_timing::step(whole, "record-verdict")
        .and_then(|s| s.pointer("/metadata/receipt"));
    let blank = match raw {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.trim().is_empty(),
        Some(_) => false,
    };
    gate[STANDING] = json!(if blank { "missing" } else { "unreadable" });
}

/// One test's failures.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Hits {
    /// The failing gate-runs, each once.
    pub(crate) gates: BTreeSet<String>,
    pub(crate) branches: BTreeSet<String>,
    /// Of those, the ones a later green at the same head answered.
    pub(crate) green_at_head: usize,
    /// Of those, the ones recorded as the machine's.
    pub(crate) equipment: usize,
}

/// One lane's red gates, each in exactly one of the five places.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Tally {
    pub(crate) failed: usize,
    pub(crate) missing: usize,
    pub(crate) unreadable: usize,
    pub(crate) unmarked: usize,
    pub(crate) naming: usize,
    pub(crate) unnamed: usize,
    /// Of the ones read, the receipts whose list was cut.
    pub(crate) cut: usize,
    pub(crate) tests: BTreeMap<Test, Hits>,
    /// Each failing check: gates it failed, and gates it alone failed.
    pub(crate) checks: BTreeMap<String, (usize, usize)>,
}

/// The tally over one lane of `gates`. `read` is every gate fetched: the
/// green that answered a red may have opened after the window.
pub(crate) fn tally(gates: &[&Value], read: &[Value], of: Lane) -> Tally {
    let answered: BTreeSet<&str> = read
        .iter()
        .filter_map(|g| picked_str(g, boss_jobs::flake::FLAKE_OF))
        .collect();
    let mut t = Tally::default();
    for g in gates
        .iter()
        .filter(|g| lane(g) == of && verdict(g) == "failed")
    {
        t.failed += 1;
        let step = verdict_step(g);
        if unpicked(g) {
            match g[STANDING].as_str() {
                Some("missing") => t.missing += 1,
                Some("unreadable") => t.unreadable += 1,
                _ => t.unmarked += 1,
            }
            continue;
        }
        let receipt = json!({
            "checks": picked(step, "receipt.checks"),
            "fails": picked(step, "receipt.fails"),
        });
        // Only a list of checks names checks: without one that reader
        // answers the `fails` text itself.
        if receipt["checks"].is_array() {
            let failing = boss_jobs::flake::failing_checks(&receipt).unwrap_or_default();
            for check in &failing {
                let n = t.checks.entry(check.clone()).or_default();
                n.0 += 1;
                n.1 += usize::from(failing.len() == 1);
            }
        }
        let fails: Vec<&str> = receipt["fails"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        t.cut += usize::from(cut(&fails));
        let named: BTreeSet<Test> = fails.iter().filter_map(|f| test_of(f)).collect();
        if named.is_empty() {
            t.unnamed += 1;
            continue;
        }
        t.naming += 1;
        let id = g["id"].as_str().unwrap_or("?");
        let equipment = [
            boss_jobs::failure_facts::EQUIPMENT_FAULT,
            boss_jobs::failure_facts::MACHINE_FAULT,
        ]
        .iter()
        .any(|k| picked(step, k).is_object());
        for test in named {
            let h = t.tests.entry(test).or_default();
            h.gates.insert(id.to_string());
            h.branches
                .insert(picked_str(g, "branch").unwrap_or("(no branch)").to_string());
            h.green_at_head += usize::from(answered.contains(id));
            h.equipment += usize::from(equipment);
        }
    }
    t
}

fn test_line(test: &Test, h: &Hits) -> String {
    let ids: Vec<String> = h
        .gates
        .iter()
        .take(IDS_LISTED)
        .map(|id| id.chars().take(8).collect())
        .collect();
    let more = h.gates.len().saturating_sub(IDS_LISTED);
    let facts: String = [
        (h.green_at_head, "green again at the same head"),
        (h.equipment, "recorded a machine fault"),
    ]
    .iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, what)| format!("; {n} {what}"))
    .collect();
    format!(
        "    {} branch(es), {} gate(s)  {}: {}{}{facts} [{}{}]",
        h.branches.len(),
        h.gates.len(),
        test.check,
        test.name,
        if test.file.is_empty() {
            " (no file named)".to_string()
        } else {
            format!(" ({})", test.file)
        },
        ids.join(" "),
        if more > 0 {
            format!(" +{more}")
        } else {
            String::new()
        },
    )
}

/// The tally as printed: per lane its coverage, its failing checks, then
/// its tests, the one on most branches first.
pub(crate) fn lines(gates: &[&Value], read: &[Value]) -> Vec<String> {
    let mut out = vec![
        "  FAILING TESTS — off the receipts of failed gates; several branches make a test a \
         candidate to read, not a flake"
            .to_string(),
    ];
    for l in Lane::ALL {
        let t = tally(gates, read, l);
        if t.failed == 0 {
            out.push(format!("   {} gates: none failed", l.label()));
            continue;
        }
        out.push(format!(
            "   {} gates: {} failed — {} name a test, {} name none, {} carry no receipt, {} an \
             unreadable one, {} not looked up; {} of the lists read were cut by the runner",
            l.label(),
            t.failed,
            t.naming,
            t.unnamed,
            t.missing,
            t.unreadable,
            t.unmarked,
            t.cut
        ));
        let mut checks: Vec<_> = t.checks.iter().collect();
        checks.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(a.0.cmp(b.0)));
        out.extend(checks.into_iter().map(|(check, (n, alone))| {
            format!("    check {check}: {n} gate(s), alone on {alone}")
        }));
        let mut tests: Vec<_> = t.tests.iter().collect();
        tests.sort_by(|a, b| {
            (b.1.branches.len(), b.1.gates.len())
                .cmp(&(a.1.branches.len(), a.1.gates.len()))
                .then(a.0.cmp(b.0))
        });
        out.extend(
            tests
                .iter()
                .take(TESTS_LISTED)
                .map(|(t, h)| test_line(t, h)),
        );
        let rest = tests.get(TESTS_LISTED..).unwrap_or_default();
        if !rest.is_empty() {
            out.push(format!(
                "    {} more test(s), {} of them on more than one gate",
                rest.len(),
                rest.iter().filter(|(_, h)| h.gates.len() > 1).count()
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate(id: &str, branch: &str, verdict: &str, checks: &[&str], fails: &[&str]) -> Value {
        let checks: Vec<Value> = checks
            .iter()
            .map(|c| json!({"name": c, "result": "fail", "seconds": 9}))
            .chain([json!({"name": "fmt", "result": "pass", "seconds": 1})])
            .collect();
        json!({"id": id, "status": "closed", "opened_on": "2026-10-12",
            "picked": {"branch": branch},
            "steps": [{"spec_slug": "record-verdict", "status": "completed",
                "picked": {"verdict": verdict, "receipt.verdict": verdict,
                           "receipt.checks": checks, "receipt.fails": fails}}]})
    }

    fn refs(rows: &[Value]) -> Vec<&Value> {
        rows.iter().collect()
    }

    fn cars(rows: &[Value]) -> Tally {
        tally(&refs(rows), rows, Lane::Car)
    }

    fn named(check: &str, name: &str, file: &str) -> Test {
        Test {
            check: check.into(),
            name: name.into(),
            file: file.into(),
        }
    }

    const A: &str = "test: prove::tests::a - panicked at crates/orchestrators/boss-cli/src/prove.rs:9:5: left != right";

    /// Every shape the runner writes, read off real receipts where one
    /// was to hand (gate-runs e9384fc1, 7c913c2c, 81f53a54 and 9d75c925
    /// of 2026-11-28 to 12-01) and off `detail` where none was.
    #[test]
    fn a_test_is_read_off_the_runners_own_entry_shapes() {
        for (entry, want) in [
            (
                "test: receipt::tests::exact_ref_readers_share_one_predicate - panicked at \
                 crates/orchestrators/boss-cli/src/receipt.rs:659:9: dispatch.rs::x still has - one",
                Some(named(
                    "test",
                    "receipt::tests::exact_ref_readers_share_one_predicate",
                    "crates/orchestrators/boss-cli/src/receipt.rs",
                )),
            ),
            (
                "test: t::a - FAILED, with no panic line for it in this check's output",
                Some(named("test", "t::a", "")),
            ),
            (
                "test: t::b - after 2 panic(s) on other threads ('tokio-rt-worker panicked-at \
                 x.rs:1:1' first, quoted in the excerpt), its own thread panicked at \
                 crates/core/boss-jobs/src/lib.rs:4:2: assertion failed",
                Some(named("test", "t::b", "crates/core/boss-jobs/src/lib.rs")),
            ),
            (
                "web unit: src/a.test.ts - (fail) the board - draws one lane [12.50ms] - error: \
                 expect(received) - and more",
                Some(named(
                    "web unit",
                    "the board - draws one lane",
                    "src/a.test.ts",
                )),
            ),
            (
                "web unit: src/b.test.ts - exit 1, run alone, with no (fail) line: error: x",
                Some(named("web unit", "(the whole file)", "src/b.test.ts")),
            ),
            (
                "web-suite (unit+build+mocked): | ✘ 426 [chromium] › \
                 tests/mocked/human-queues.mocked.spec.ts:61:3 › Recovery explains legacy work (1.3s)",
                Some(named(
                    "web-suite (unit+build+mocked)",
                    "Recovery explains legacy work",
                    "tests/mocked/human-queues.mocked.spec.ts",
                )),
            ),
            ("web-suite (unit+build+mocked): | 1 failed", None),
            (
                "web-suite (unit+build+mocked): | Error: expect(received).toBe(expected) // Object.is equality",
                None,
            ),
            (
                "clippy: | error[E0061]: this function takes 7 arguments (crates/core/x.rs:2590:24)",
                None,
            ),
            (
                "test: nothing this parser recognises - no failing test, no panic, no error line; \
                 last 1 of 1 line(s) quoted verbatim:",
                None,
            ),
            (
                "test: panicked at crates/x.rs:1:1: boom (no failing test name in this check's output)",
                None,
            ),
            (
                "test: + 3 more failing test(s) not named here (8 failed in all)",
                None,
            ),
            ("an entry with no check", None),
        ] {
            assert_eq!(test_of(entry), want, "{entry}");
        }
    }

    /// A Playwright spec's ordinal, line and duration move between runs;
    /// two receipts of one spec are one test.
    #[test]
    fn one_spec_on_two_receipts_is_one_test() {
        let spec = |n: u32, line: u32, s: &str| {
            format!(
                "web-suite: | ✘ {n} [chromium] › tests/a.spec.ts:{line}:3 › opens (the) page ({s})"
            )
        };
        assert_eq!(
            test_of(&spec(426, 61, "1.3s")),
            test_of(&spec(388, 63, "971ms"))
        );
        assert_eq!(
            test_of(&spec(1, 2, "1.0s")),
            Some(named("web-suite", "opens (the) page", "tests/a.spec.ts"))
        );
    }

    /// One name on three gates of two branches; a gate naming it twice
    /// counts once; another test on one of them stays apart.
    #[test]
    fn a_test_counts_distinct_gates_and_branches() {
        let rows = vec![
            gate(
                "g1",
                "fix/a",
                "failed",
                &["test"],
                &[A, A, "test: t::other - FAILED, with no panic line"],
            ),
            gate("g2", "fix/a", "failed", &["test"], &[A]),
            gate("g3", "fix/b", "failed", &["test", "clippy"], &[A]),
            gate("g4", "fix/c", "green", &[], &[]),
        ];
        let t = cars(&rows);
        assert_eq!((t.failed, t.naming, t.unnamed), (3, 3, 0));
        let hit = &t.tests[&test_of(A).unwrap()];
        assert_eq!((hit.gates.len(), hit.branches.len()), (3, 2));
        assert_eq!(t.tests.len(), 2);
        assert_eq!(
            t.checks["test"],
            (3, 2),
            "alone on the two that failed only it"
        );
        assert_eq!(t.checks["clippy"], (1, 0));
        assert!(
            !t.checks.contains_key("fmt"),
            "a passed check failed nothing"
        );
    }

    /// Two binaries' tests of one name are two tests, and one name under
    /// two checks is too.
    #[test]
    fn one_name_in_two_files_is_two_tests() {
        let at = |check: &str, file: &str| {
            format!("{check}: boots - panicked at crates/core/{file}:9:5: no")
        };
        let (a, b, c) = (
            at("test", "boss-jobs/tests/a.rs"),
            at("test", "boss-nats/tests/a.rs"),
            at("tree-wide pins", "boss-jobs/tests/a.rs"),
        );
        let t = cars(&[
            gate("g1", "fix/a", "failed", &["test"], &[&a]),
            gate("g2", "fix/b", "failed", &["test"], &[&b]),
            gate("g3", "fix/c", "failed", &["tree-wide pins"], &[&c]),
        ]);
        assert_eq!(t.tests.len(), 3);
        assert!(t.tests.values().all(|h| h.gates.len() == 1));
    }

    /// A train's red and main's are never counted as a car's.
    #[test]
    fn lanes_are_tallied_apart() {
        let mut train = gate("g2", "train/x", "failed", &["test"], &[A]);
        train["picked"]["train_gate"] = json!(true);
        let mut main = gate("g3", "main", "failed", &["test"], &[A]);
        main["picked"]["main_gate"] = json!(true);
        let rows = vec![gate("g1", "fix/a", "failed", &["test"], &[A]), train, main];
        for (lane, branch) in [
            (Lane::Car, "fix/a"),
            (Lane::Train, "train/x"),
            (Lane::Main, "main"),
        ] {
            let t = tally(&refs(&rows), &rows, lane);
            assert_eq!(t.failed, 1);
            assert_eq!(
                t.tests[&test_of(A).unwrap()].branches,
                BTreeSet::from([branch.to_string()])
            );
        }
    }

    /// Every red lands in exactly one place, and nothing that judged
    /// nothing is a red: a refusal in either vocabulary, a lost run, a
    /// withdrawn one, one still running.
    #[test]
    fn every_red_is_counted_once_and_what_is_unsaid_is_counted_as_unsaid() {
        let bare = |id: &str, verdict: &str| {
            let mut g = gate(id, "fix/x", verdict, &[], &[]);
            g["steps"][0]["picked"] = json!({"verdict": verdict});
            g
        };
        let receipt = |r: Value| json!({"steps": [{"spec_slug": "record-verdict", "metadata": {"receipt": r}}]});
        let mut missing = bare("g1", "failed");
        mark(
            &mut missing,
            &json!({"steps": [{"spec_slug": "record-verdict", "metadata": {}}]}),
        );
        let mut blank = bare("g2", "failed");
        mark(&mut blank, &receipt(json!("  ")));
        let mut prose = bare("g3", "failed");
        mark(&mut prose, &receipt(json!("the environment died")));
        let mut old_refusal = gate("g7", "fix/x", "failed", &["disk"], &["disk: no"]);
        old_refusal["steps"][0]["picked"]["receipt.verdict"] = json!("refused");
        let mut running = bare("g8", "failed");
        running["steps"][0]["picked"] = json!({});
        running["status"] = json!("open");
        let rows = vec![
            missing,
            blank,
            prose,
            bare("g4", "failed"),
            gate(
                "g5",
                "fix/a",
                "failed",
                &["clippy"],
                &["clippy: | error: no"],
            ),
            gate("g6", "fix/a", "failed", &["test"], &[A]),
            old_refusal,
            running,
            bare("g9", "lost"),
            bare("g10", "refused"),
            bare("g11", "withdrawn"),
        ];
        assert_eq!(
            rows.iter().filter(|g| unpicked(g)).count(),
            4,
            "what the verb reads whole"
        );
        let t = cars(&rows);
        assert_eq!(
            (
                t.failed,
                t.missing,
                t.unreadable,
                t.unmarked,
                t.naming,
                t.unnamed
            ),
            (6, 2, 1, 1, 1, 1)
        );
        assert_eq!(
            t.failed,
            t.missing + t.unreadable + t.unmarked + t.naming + t.unnamed
        );
        // A list alone names no check: its text is not a check's name.
        let mut only_fails = gate("g12", "fix/a", "failed", &[], &[A]);
        only_fails["steps"][0]["picked"]["receipt.checks"] = Value::Null;
        let t = cars(&[only_fails]);
        assert_eq!((t.naming, t.checks.len()), (1, 0));
    }

    /// A list the runner cut is said so; a test quoting the marker in its
    /// own message did not cut anything.
    #[test]
    fn a_cut_list_is_counted_and_a_quoted_marker_is_not() {
        let cut = |fails: &[&str]| cars(&[gate("g", "fix/a", "failed", &["test"], fails)]).cut;
        assert_eq!(cut(&[A]), 0);
        assert_eq!(
            cut(&[
                A,
                "test: + 3 more failing test(s) not named here (8 failed in all) - the Job log"
            ]),
            1
        );
        assert_eq!(
            cut(&[
                A,
                "+ 9 more entries omitted - this receipt caps `fails` at 40"
            ]),
            1
        );
        assert_eq!(
            cut(&["test: t::a - panicked at x.rs:1:1: said + 2 more entries omitted"]),
            0
        );
        let full: Vec<String> = (0..boss_jobs::failure_facts::RECEIPT_TOTAL_ENTRIES)
            .map(|n| format!("test: t::n{n} - FAILED, with no panic line"))
            .collect();
        let full: Vec<&str> = full.iter().map(String::as_str).collect();
        assert_eq!(
            cut(&full),
            1,
            "a list at the bound may have lost its marker"
        );
    }

    /// The record's own two facts ride beside the count and change no
    /// count: a red a same-head green answered — even one opened after
    /// the window — and a red recorded as the machine's.
    #[test]
    fn the_same_head_green_and_the_equipment_fault_are_separate_facts() {
        let mut fault = gate("g2", "fix/b", "failed", &["test"], &[A]);
        fault["steps"][0]["picked"]["equipment_fault"] = json!({"kind": "stall-deadline"});
        let mut later = gate("g9", "fix/a", "green", &[], &[]);
        later["picked"]["flake_of"] = json!("g1");
        let window = vec![gate("g1", "fix/a", "failed", &["test"], &[A]), fault];
        let read: Vec<Value> = window.iter().cloned().chain([later]).collect();
        let t = tally(&refs(&window), &read, Lane::Car);
        let hit = &t.tests[&test_of(A).unwrap()];
        assert_eq!(
            (hit.gates.len(), hit.green_at_head, hit.equipment),
            (2, 1, 1)
        );
        let said = lines(&refs(&window), &read);
        assert!(
            said.iter().any(|l| l.contains("2 branch(es), 2 gate(s)")
                && l.contains("1 green again at the same head")
                && l.contains("1 recorded a machine fault")
                && l.contains("[g1 g2]")),
            "{said:#?}"
        );
    }

    /// The most branches first, then gates, then the name, whatever order
    /// the rows came in; what the bound leaves out is counted, and how
    /// many of those repeat is said.
    #[test]
    fn the_order_is_fixed_and_the_list_is_bounded() {
        let one = |n: usize| format!("test: t::single{n:02} - FAILED, with no panic line");
        let b = "test: t::one_branch - FAILED, with no panic line";
        let mut rows = vec![
            gate("g1", "fix/a", "failed", &["test"], &[b]),
            gate("g2", "fix/a", "failed", &["test"], &[b]),
            gate("g3", "fix/b", "failed", &["test"], &[A]),
            gate("g4", "fix/c", "failed", &["test"], &[A]),
        ];
        let singles: Vec<String> = (0..TESTS_LISTED + 1).map(one).collect();
        rows.extend(
            singles
                .iter()
                .enumerate()
                .map(|(n, f)| gate(&format!("s{n:02}"), "fix/d", "failed", &["test"], &[f])),
        );
        let said = lines(&refs(&rows), &rows);
        let mut back = rows.clone();
        back.reverse();
        assert_eq!(
            said,
            lines(&refs(&back), &back),
            "row order decides nothing"
        );
        let tests: Vec<&String> = said
            .iter()
            .filter(|l| l.contains(" branch(es), "))
            .collect();
        assert!(
            tests[0].contains("2 branch(es), 2 gate(s)  test: prove::tests::a"),
            "{said:#?}"
        );
        assert!(tests[1].contains("1 branch(es), 2 gate(s)  test: t::one_branch (no file named)"));
        assert!(tests[2].contains("t::single00"));
        assert_eq!(tests.len(), TESTS_LISTED);
        assert!(
            said.iter()
                .any(|l| l == "    3 more test(s), 0 of them on more than one gate"),
            "{said:#?}"
        );
        assert!(said.iter().any(|l| l == "   train gates: none failed"));
    }

    /// Many gates of one test print a bounded line.
    #[test]
    fn a_test_on_many_gates_lists_a_few_ids_and_counts_the_rest() {
        let rows: Vec<Value> = (0..7)
            .map(|n| {
                gate(
                    &format!("g{n}"),
                    &format!("fix/{n}"),
                    "failed",
                    &["test"],
                    &[A],
                )
            })
            .collect();
        let said = lines(&refs(&rows), &rows);
        assert!(
            said.iter().any(|l| l.ends_with("[g0 g1 g2 g3 +3]")),
            "{said:#?}"
        );
    }
}
