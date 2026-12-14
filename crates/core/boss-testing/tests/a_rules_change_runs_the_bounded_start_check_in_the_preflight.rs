//! A change to the builder rules runs the bounded START's size check in
//! the pre-flight, not first at the gate's test step.
//!
//! MEASURED 2026-11-16 (backlog f99ef3bb): gate-run 2c48eda4 went red on
//! three boss-cli `dispatch::wire_tests::bounded_start` tests because the
//! native-shaped builder START measured 131,184 bytes against its
//! 131,072-byte bound, and the car's only addition to it was a 571-byte
//! rule in infra/platform/documents/builder-rules.md. Its author learned
//! that after a full build, at the test step. `infra/gate.sh --lint`
//! already runs every src/ test that reads a changed file by literal
//! (`reader_tests`, backlog 136d6b5b), but the renderer reads the rules
//! through a const in documents.rs, so the reader map tied no START test
//! to the document: measured on origin/main 78454f176 (2026-12-04), its
//! two boss-cli readers of builder-rules.md were a freshness test and
//! none rendered a START.
//!
//! boss-cli's `a_builder_rules_change_reads_its_bounded_start_headroom_before_the_gate`
//! reads the document by name, which is what puts it in that map. This
//! pin holds it there through the gate's OWN scanner, extracted the way
//! infra/tests/gate-input-scope-test.py extracts it: a rename or a moved
//! literal would drop the check from the pre-flight in silence, and
//! silence is the one failure this exists to refuse.
//!
//! The builder's rules were one of three inputs design cc50af09 named
//! (2026-12-11, run 3ca6b08d): the analyst's and the reviewer's rules
//! documents render into their profiles' STARTs the same way, and the
//! invariant sources render into every START, and on origin/main
//! 73abe3d44 no test that renders a START read any of them — analyst-
//! rules.md had no boss-cli reader at all. Each now has a reader that
//! renders its bounded START, and the table below holds every pair.
//!
//! THE RENDERER IS AN INPUT TOO (design cc50af09 names it and the run
//! suffix). 330 bytes of receipt prose in start_inputs.rs took the same
//! START over its bound at gate 88210f08, and the reader map skips every
//! crates/ path, so a boss-cli change rendered no START in `--lint`
//! (measured 2026-12-13 on origin/main a82f1ac29: `crate_pins boss-cli`
//! named none). Each profile's check declares itself a crate pin, which
//! `--lint` runs whenever the tree implies boss-cli.
//!
//! tree-wide pin — a rename in boss-cli changes no file this crate
//! reads, so only a pin every scoped gate runs can see the map lose it
//! (`tree_wide_pins` in infra/gate.sh).

use boss_testing::repo_root;
use std::process::Command;

const READER_FILE: &str = "crates/orchestrators/boss-cli/src/dispatch.rs";

/// `(input, the boss-cli test that renders a bounded START over it)`. One
/// invariant source stands for all of them here: the reader's own
/// assertion holds its list to every source the rendered START cites.
const PAIRS: [(&str, &str); 4] = [
    (
        "infra/platform/documents/builder-rules.md",
        "a_builder_rules_change_reads_its_bounded_start_headroom_before_the_gate",
    ),
    (
        "infra/platform/documents/analyst-rules.md",
        "an_analyst_rules_change_reads_its_bounded_start_headroom_before_the_gate",
    ),
    (
        "infra/platform/documents/reviewer-rules.md",
        "a_reviewer_rules_change_reads_its_bounded_start_headroom_before_the_gate",
    ),
    (
        "infra/dev/pod-build.env",
        "an_invariant_source_change_reads_its_bounded_start_headroom_before_the_gate",
    ),
];

/// The gate's file-input scanner, as the gate defines it: the global
/// marker line and the `file_input_scan` function, cut out of gate.sh.
fn scanner() -> String {
    let gate = std::fs::read_to_string(repo_root().join("infra/gate.sh"))
        .unwrap_or_else(|e| panic!("infra/gate.sh: {e}"));
    let marker = gate
        .lines()
        .find(|l| l.starts_with("TREE_WIDE_FILE_PATTERN="))
        .expect("gate.sh declares TREE_WIDE_FILE_PATTERN");
    let body = gate
        .split_once("\nfile_input_scan() {")
        .and_then(|(_, rest)| rest.split_once("\n}\n"))
        .map(|(body, _)| body)
        .expect("gate.sh defines file_input_scan");
    format!("{marker}\nfile_input_scan() {{{body}\n}}\nfile_input_scan 1\n")
}

/// `gate.sh`'s `<name>` function, whole, from its opening line to the
/// first `}` at the margin.
fn gate_function(gate: &str, name: &str) -> String {
    gate.split_once(&format!("\n{name}() {{"))
        .and_then(|(_, rest)| rest.split_once("\n}\n"))
        .map(|(body, _)| format!("{name}() {{{body}\n}}\n"))
        .unwrap_or_else(|| panic!("gate.sh defines {name}"))
}

/// A boss-cli change runs every profile's check, through the gate's own
/// crate-pin scan: the renderer, the own-run guidance and the fixture
/// are boss-cli source, which the reader map above leaves out.
#[test]
fn a_renderer_change_runs_every_profiles_bounded_start_check_in_the_preflight() {
    let gate = std::fs::read_to_string(repo_root().join("infra/gate.sh"))
        .unwrap_or_else(|e| panic!("infra/gate.sh: {e}"));
    let mut script: String = gate
        .lines()
        .filter(|l| l.starts_with("CRATE_PIN_"))
        .map(|l| format!("{l}\n"))
        .collect();
    for name in [
        "tree_wide_bin_name",
        "tree_wide_target",
        "src_pin_records",
        "crate_pins",
    ] {
        script.push_str(&gate_function(&gate, name));
    }
    let pins_of = |crates: &str| -> String {
        let out = Command::new("bash")
            .arg("-c")
            .arg(format!("{script}crate_pins {crates}\n"))
            .current_dir(repo_root())
            .env("LC_ALL", "C")
            .output()
            .expect("bash runs");
        assert!(
            out.status.success(),
            "the gate's crate-pin scan failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    // A control: a crate known to declare pins is read as declaring them.
    assert!(
        !pins_of("boss-dispatcher-handlers").is_empty(),
        "the scan reads no crate pin at all, so it cannot judge boss-cli's"
    );
    let named = pins_of("boss-cli");
    for (input, check) in PAIRS.iter().filter(|(i, _)| i.ends_with("-rules.md")) {
        let want = format!("boss-cli bin:boss {check}");
        assert!(
            named.lines().any(|l| l == want),
            "a change to the renderer in boss-cli renders no {input} START in `infra/gate.sh \
             --lint`: declare {check} with a `// crate pin — <why>` line above it (backlog \
             f99ef3bb). boss-cli's crate pins now:\n{named}"
        );
    }
}

#[test]
fn the_preflight_reader_map_ties_each_start_input_to_its_bounded_start_check() {
    let out = Command::new("bash")
        .arg("-c")
        .arg(scanner())
        .current_dir(repo_root())
        .env("LC_ALL", "C")
        .output()
        .expect("bash runs");
    assert!(
        out.status.success(),
        "the gate's scanner failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rows = String::from_utf8_lossy(&out.stdout);
    assert!(
        rows.lines()
            .any(|l| l.starts_with(&format!("{} ", PAIRS[0].0))),
        "the scanner tied no test to {}, so this pin cannot judge the map:\n{rows:.2000}",
        PAIRS[0].0
    );
    let missing: Vec<String> = PAIRS
        .iter()
        .filter(|(input, reader)| {
            let want = [*input, "boss-cli", READER_FILE, *reader];
            !rows.lines().any(|l| l.split(' ').take(4).eq(want))
        })
        .map(|(input, reader)| {
            let now: Vec<&str> = rows
                .lines()
                .filter(|l| l.starts_with(&format!("{input} ")))
                .collect();
            format!(
                "{input} -> {reader}; its readers now:\n  {}",
                now.join("\n  ")
            )
        })
        .collect();
    assert!(
        missing.is_empty(),
        "`infra/gate.sh --lint` runs the tests that read a changed file, and no row ties these \
         inputs to the boss-cli test in {READER_FILE} that renders a bounded START over them, \
         so a change that pushes that START over its bound is found first at the gate's test \
         step (backlog f99ef3bb). Keep each test reading its input by a `.join(` literal:\n{}",
        missing.join("\n")
    );
}
