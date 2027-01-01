//! Every clippy the gate runs, and the one the builder rules hand a
//! builder, checks every target `cargo build` compiles — lib AND bins in
//! their normal cfg — not only the test harnesses.
//!
//! MEASURED 2026-09-27 (backlog 7e535a67). `--tests` checks a binary
//! target only as a test harness, where dev-dependencies resolve, so a
//! crate a bin needs as a NORMAL dependency but carries only as a
//! dev-dependency passes clippy and fails the real build. It happened on
//! a car: boss-policy-client was only a dev-dependency of
//! boss-dispatcher-handlers, rule 2's `--tests` clippy was clean, and
//! only the whole handlers suite caught it before the push. Reproduced
//! by planting `use http_body_util as _;` (a boss-clock dev-dependency)
//! in the boss-clock-api bin: `--tests` exited 0, `--all-targets`
//! refused with E0432. On a warm tree the two cost the same within
//! noise (boss-jobs after a lib.rs touch: 16-20 s either way).
//!
//! CLAUDE.md §9a: the flags are not retyped here. The `--lint` door's
//! clippy line in `infra/gate.sh` is the definition — the gate's flags
//! over fewer crates (backlog 46e496d6) — and this
//! test holds the gate's other two clippy lines and rule 2 of the
//! builder rules to it, so a flag changed in one place fails HERE.

use boss_testing::repo_root;

/// The flags after the package scope on every `check "clippy"` line of
/// `infra/gate.sh`, in file order: `(line, flags)`.
fn gate_clippy_flags() -> Vec<(String, String)> {
    let gate = std::fs::read_to_string(repo_root().join("infra/gate.sh")).expect("infra/gate.sh");
    let lines: Vec<(String, String)> = gate
        .lines()
        .filter(|l| l.trim_start().starts_with("check \"clippy\""))
        .map(|l| {
            let (_, rest) = l
                .split_once("cargo clippy ")
                .unwrap_or_else(|| panic!("a clippy check runs `cargo clippy`: {l}"));
            // The scope is one word: `--workspace`, `"${SCOPE[@]}"` or
            // `"${LINT_CLIPPY[@]}"`; what follows it is the flag set.
            let (_, flags) = rest
                .split_once(' ')
                .unwrap_or_else(|| panic!("a clippy check names a scope, then flags: {l}"));
            (l.trim().to_string(), flags.trim().to_string())
        })
        .collect();
    assert!(
        lines.len() >= 3,
        "infra/gate.sh runs clippy in --lint, full and scoped modes; found {} lines",
        lines.len()
    );
    lines
}

#[test]
fn every_gate_clippy_checks_bins_in_their_normal_cfg() {
    for (line, flags) in gate_clippy_flags() {
        assert!(
            flags.split_whitespace().any(|f| f == "--all-targets"),
            "`{line}` must pass --all-targets: under --tests alone a bin is checked \
             as a test harness, where dev-dependencies resolve, so a bin missing a \
             normal dependency passes clippy and fails the build (backlog 7e535a67)"
        );
    }
}

#[test]
fn every_gate_clippy_runs_the_same_flags() {
    let all = gate_clippy_flags();
    let (first_line, first) = &all[0];
    for (line, flags) in &all[1..] {
        assert_eq!(
            flags, first,
            "`{line}` and `{first_line}` must run clippy with the same flags — the \
             --lint door predicts the gate only if it asks the same of a crate"
        );
    }
}

/// A core type's new field breaks a dependent TEST target, not its lib.
/// Run each actual gate invocation against that tiny offline workspace:
/// checking only the changed core crate cannot see the missing field.
/// `--lint` checks only that crate, by choice (backlog 46e496d6): it must
/// pass here, and every other clippy line, the gate's own, must not.
/// The repaired fixture is the allowed control, so a broken tool or a
/// command that always refuses cannot stand in for coverage (4669e9d7).
#[test]
fn the_gates_clippy_sees_a_new_core_field_in_a_dependents_test() {
    let root = boss_testing::scratch_dir("clippy-dependent-test-field");
    for dir in ["fixture-core/src", "fixture-dependent/src"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    std::fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"fixture-core\", \"fixture-dependent\"]\nresolver = \"3\"\n",
    )
    .unwrap();
    std::fs::write(
        root.join("fixture-core/Cargo.toml"),
        "[package]\nname = \"fixture-core\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    std::fs::write(
        root.join("fixture-dependent/Cargo.toml"),
        "[package]\nname = \"fixture-dependent\"\nversion = \"0.0.0\"\nedition = \"2024\"\n[dependencies]\nfixture-core = { path = \"../fixture-core\" }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("fixture-core/src/lib.rs"),
        "pub struct Datum { pub old: u32, pub added: u32 }\n",
    )
    .unwrap();
    let dependent = root.join("fixture-dependent/src/lib.rs");
    let run = |line: &str| {
        std::process::Command::new("bash")
            .arg("-c")
            .arg(format!(
                "set -e\ncheck() {{ shift; \"$@\"; }}\nSCOPE=(-p fixture-core)\nLINT_CLIPPY=(-p fixture-core)\n{line}\n"
            ))
            .current_dir(&root)
            .env("CARGO_TARGET_DIR", root.join("target"))
            .env("CARGO_BUILD_JOBS", "1")
            .env("CARGO_NET_OFFLINE", "true")
            .output()
            .expect("execute the gate's clippy in an isolated dependency-free workspace")
    };
    let (lint, gates): (Vec<_>, Vec<_>) = gate_clippy_flags()
        .into_iter()
        .map(|(line, _)| line)
        .partition(|line| line.contains("${LINT_CLIPPY[@]}"));
    assert_eq!(
        (lint.len(), gates.len() >= 2),
        (1, true),
        "{lint:?} {gates:?}"
    );
    for line in lint.iter().chain(&gates) {
        std::fs::write(
            &dependent,
            "#[cfg(test)] mod tests { #[test] fn datum() { let _ = fixture_core::Datum { old: 1 }; } }\n",
        )
        .unwrap();
        let red = run(line);
        let diagnostic = String::from_utf8_lossy(&red.stderr);
        if lint.contains(line) {
            assert!(
                red.status.success(),
                "`{line}` checks the changed crate alone: {diagnostic}"
            );
            continue;
        }
        assert!(
            !red.status.success() && diagnostic.contains("missing field `added`"),
            "`{line}` must find the dependent test's missing core field, not accept only the core crate or fail for another cause: {diagnostic}"
        );
        std::fs::write(
            &dependent,
            "#[cfg(test)] mod tests { #[test] fn datum() { let _ = fixture_core::Datum { old: 1, added: 2 }; } }\n",
        )
        .unwrap();
        let green = run(line);
        assert!(
            green.status.success(),
            "`{line}` must accept the corrected dependent fixture: {}",
            String::from_utf8_lossy(&green.stderr)
        );
    }
}

/// The pre-flight lints the crates it names and no other (backlog
/// e21561d4). A dependency compiled with fewer features than the gate's
/// workspace build has unused items, and clippy denies those too unless it
/// is told `--no-deps`. The same fault in the named crate is still refused.
#[test]
fn the_pre_flights_clippy_is_not_failed_by_a_dependencys_missing_feature() {
    let gate = std::fs::read_to_string(repo_root().join("infra/gate.sh")).expect("infra/gate.sh");
    let scope: Vec<&str> = gate
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("LINT_CLIPPY=("))
        .collect();
    assert_eq!(
        scope,
        ["LINT_CLIPPY=(--no-deps)", "LINT_CLIPPY=(--workspace)"]
    );
    let line = gate_clippy_flags()
        .into_iter()
        .map(|(line, _)| line)
        .find(|line| line.contains("${LINT_CLIPPY[@]}"))
        .expect("the pre-flight's clippy line");
    let root = boss_testing::scratch_dir("clippy-dependency-feature");
    for (path, text) in [
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"fixture-dep\", \"fixture-named\"]\nresolver = \"3\"\n",
        ),
        (
            "fixture-dep/Cargo.toml",
            "[package]\nname = \"fixture-dep\"\nversion = \"0.0.0\"\nedition = \"2024\"\n[features]\nfull = []\n",
        ),
        (
            "fixture-dep/src/lib.rs",
            "#[cfg(feature = \"full\")]\npub fn door() { helper() }\nfn helper() {}\n",
        ),
        (
            "fixture-named/Cargo.toml",
            "[package]\nname = \"fixture-named\"\nversion = \"0.0.0\"\nedition = \"2024\"\n[dependencies]\nfixture-dep = { path = \"../fixture-dep\" }\n",
        ),
        ("fixture-named/src/lib.rs", "pub use fixture_dep;\n"),
    ] {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let run = |scope: &str| {
        let out = std::process::Command::new("bash")
            .arg("-c")
            .arg(format!(
                "set -e\ncheck() {{ shift; \"$@\"; }}\n{scope}\nLINT_CLIPPY+=(-p fixture-named)\n{line}\n"
            ))
            .current_dir(&root)
            // The wide test runner sets this for the test binary. Nested
            // Cargo must assign it only to the fixture's selected package.
            .env_remove("CARGO_PRIMARY_PACKAGE")
            .env("CARGO_TARGET_DIR", root.join("target"))
            .env("CARGO_BUILD_JOBS", "1")
            .env("CARGO_NET_OFFLINE", "true")
            .output()
            .expect("execute the pre-flight's clippy in an isolated workspace");
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let (ok, said) = run(scope[0]);
    assert!(
        ok,
        "a dependency's unused item is not this change's: {said}"
    );
    let (ok, said) = run("LINT_CLIPPY=()");
    assert!(!ok && said.contains("`helper` is never used"), "{said}");
    std::fs::write(
        root.join("fixture-named/src/lib.rs"),
        "pub use fixture_dep;\nfn unused() {}\n",
    )
    .unwrap();
    let (ok, said) = run(scope[0]);
    assert!(!ok && said.contains("`unused` is never used"), "{said}");
}

#[test]
fn rule_two_hands_a_builder_the_gates_clippy_flags() {
    let rules =
        std::fs::read_to_string(repo_root().join("infra/platform/documents/builder-rules.md"))
            .expect("the builder rules are readable");
    let (_, flags) = &gate_clippy_flags()[0];
    let spelled = format!("wt-cargo clippy -p <crate> {flags}");
    assert!(
        rules.contains(&spelled),
        "the builder rules must hand a builder the gate's own clippy, `{spelled}` — \
         rule 2's `--tests` spelling missed a bin's missing dependency on 2026-09-27 \
         (backlog 7e535a67)"
    );
}
