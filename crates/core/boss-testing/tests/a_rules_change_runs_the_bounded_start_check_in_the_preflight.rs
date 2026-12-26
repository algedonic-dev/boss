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

/// Run the crate-pin selection that preflight uses with a known changed
/// path and its implied crates, before running the selected test binaries.
fn preflight_crate_pins(changed_path: &str, implied_crates: &str) -> String {
    let gate = std::fs::read_to_string(repo_root().join("infra/gate.sh"))
        .unwrap_or_else(|e| panic!("infra/gate.sh: {e}"));
    let mut script: String = gate
        .lines()
        .filter(|l| l.starts_with("CRATE_PIN_") || l.starts_with("TREE_WIDE_FILE_PATTERN="))
        .map(|l| format!("{l}\n"))
        .collect();
    for name in [
        "tree_wide_bin_name",
        "tree_wide_target",
        "src_pin_records",
        "crate_pins",
        "file_input_scan",
        "start_source_pin_crates",
    ] {
        script.push_str(&gate_function(&gate, name));
    }
    let selection = gate
        .split_once("\n    CRATE_PINS=()\n")
        .and_then(|(_, rest)| rest.split_once("\n    while read -r cp_crate cp_sel cp_test; do"))
        .map(|(selection, _)| selection)
        .expect("gate.sh selects crate pins before reading them");
    let out = Command::new("bash")
        .arg("-euc")
        .arg(format!(
            "{script}changed_paths() {{ printf '%s\\n' \"$CHANGED_PATH\"; }}\n\
             LINT_NO_BASE=0\n{selection}\nprintf '%s\\n' \"$cp_records\"\n"
        ))
        .current_dir(repo_root())
        .env("LC_ALL", "C")
        .env("LINT_CRATES", implied_crates)
        .env("CHANGED_PATH", changed_path)
        .output()
        .expect("bash runs");
    assert!(
        out.status.success(),
        "the gate's crate-pin scan failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("the pin list is UTF-8")
}

/// A boss-cli change runs every profile's check: the renderer, the own-run
/// guidance and the fixture are boss-cli source.
#[test]
fn a_renderer_change_runs_every_profiles_bounded_start_check_in_the_preflight() {
    // A control: a crate known to declare pins is read as declaring them.
    assert!(
        !preflight_crate_pins(
            "crates/core/boss-dispatcher-handlers/src/lib.rs",
            "boss-dispatcher-handlers"
        )
        .trim()
        .is_empty(),
        "the scan reads no crate pin at all, so it cannot judge boss-cli's"
    );
    let named = preflight_crate_pins(
        "crates/orchestrators/boss-cli/src/start_inputs.rs",
        "boss-cli",
    );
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
fn shared_start_sources_select_the_cli_pins_without_dropping_implied_crates() {
    let shared_sources = [
        ("crates/core/boss-jobs/src/execution_inputs.rs", "boss-jobs"),
        ("crates/core/boss-jobs/src/probe.rs", "boss-jobs"),
        ("crates/core/boss-testing/src/test_db.rs", "boss-testing"),
        ("crates/core/boss-testing/src/scratch.rs", "boss-testing"),
        ("CLAUDE.md", ""),
    ];
    let second_crate = "boss-dispatcher-handlers";
    let second_path = "crates/core/boss-dispatcher-handlers/src/lib.rs";
    let second_pins = preflight_crate_pins(second_path, second_crate);
    assert!(
        !second_pins.trim().is_empty(),
        "{second_crate} declares pins"
    );
    let mut missing = Vec::new();
    for (path, owning_crate) in shared_sources {
        assert!(repo_root().join(path).is_file(), "source moved: {path}");
        let changed = format!("{path}\n{second_path}");
        let implied = format!("{owning_crate}\n{second_crate}");
        let selected = preflight_crate_pins(&changed, &implied);
        let with_cli = preflight_crate_pins(&changed, &format!("{implied}\nboss-cli"));
        for (name, pins) in [("selected", &selected), ("already implied", &with_cli)] {
            for pin in second_pins.lines() {
                assert_eq!(
                    pins.lines().filter(|line| *line == pin).count(),
                    1,
                    "{path} ({name}) must retain {pin}:\n{pins}"
                );
            }
            for (_, check) in PAIRS.iter().filter(|(path, _)| path.ends_with("-rules.md")) {
                let pin = format!("boss-cli bin:boss {check}");
                if pins.lines().filter(|line| *line == pin).count() != 1 {
                    missing.push(format!("{path} ({name}) must select {pin} exactly once"));
                }
            }
        }
    }
    assert!(missing.is_empty(), "{}", missing.join("\n"));
    let unrelated_jobs = preflight_crate_pins("crates/core/boss-jobs/src/lib.rs", "boss-jobs");
    for (_, check) in PAIRS
        .iter()
        .filter(|(input, _)| input.ends_with("-rules.md"))
    {
        let want = format!("boss-cli bin:boss {check}");
        assert!(
            !unrelated_jobs.lines().any(|line| line == want),
            "an unrelated boss-jobs change selected {check}:\n{unrelated_jobs}"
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
