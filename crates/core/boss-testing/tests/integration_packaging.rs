//! Packaging is a gate cost: preserve cases while linking at most 32 integration executables.
//! tree-wide pin — new test files must not silently restore one executable per file.

use boss_testing::repo_root;
use std::process::{Command, Output};

const READER: &str = "infra/gate-runner/test-targets.py";

#[test]
fn pin_artifact_qualification_is_exact_and_fails_closed() {
    use serde_json::{Value, json};

    let scratch = boss_testing::scratch_dir("pin-artifact-qualification");
    let root = scratch.as_path();
    let target_dir = root.join("target");
    let capture = |package: &str, artifact: &str, fresh| {
        json!({
            "reason": "compiler-artifact",
            "package_id": format!("path+file://{}/{package}#1.0.0", root.display()),
            "target": {"name": "shared", "kind": ["test"], "src_path": root.join(package).join("tests/shared.rs")},
            "profile": {"test": true},
            "executable": target_dir.join("debug/deps").join(artifact),
            "features": ["same-crate-local-feature"],
            "fresh": fresh,
        })
    };
    let a = capture("alpha", "shared-1111111111111111", false);
    let b = capture("beta", "shared-2222222222222222", false);
    let metadata = json!({
        "workspace_root": root,
        "target_directory": target_dir,
        "workspace_members": [&a["package_id"], &b["package_id"]],
        "packages": [
            {"name": "alpha", "id": &a["package_id"], "targets": [&a["target"]]},
            {"name": "beta", "id": &b["package_id"], "targets": [&b["target"]]},
        ],
    });
    std::fs::write(root.join("metadata.json"), metadata.to_string()).unwrap();
    // The actual gate catalog has separate rows for pins sharing a target.
    std::fs::write(
        root.join("catalog"),
        "alpha test:shared pin_one\nalpha test:shared pin_two\nbeta test:shared pin_three\n",
    )
    .unwrap();
    let write_capture = |name, mut records: Vec<Value>, success| {
        records.push(json!({"reason": "build-finished", "success": success}));
        let jsonl = records.iter().map(Value::to_string).collect::<Vec<_>>();
        std::fs::write(root.join(name), jsonl.join("\n") + "\n").unwrap();
    };
    write_capture("grouped.jsonl", vec![a.clone(), b.clone()], true);
    let mut a_fresh = a.clone();
    a_fresh["fresh"] = json!(true);
    let mut b_fresh = b.clone();
    b_fresh["fresh"] = json!(true);
    write_capture("alpha.jsonl", vec![a_fresh.clone()], true);
    write_capture("beta.jsonl", vec![b_fresh.clone()], true);
    let run = || {
        let out = Command::new("python3")
            .args(["-I", "-B"])
            .arg(repo_root().join("infra/gate-runner/qualify-pin-artifacts.py"))
            .args([
                "catalog",
                "metadata.json",
                "grouped.jsonl",
                "alpha=alpha.jsonl",
                "beta=beta.jsonl",
            ])
            .current_dir(root)
            .output()
            .unwrap();
        let data: Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|err| panic!("{err}: {}", String::from_utf8_lossy(&out.stderr)));
        (out.status.code().unwrap(), data)
    };
    let (code, qualified) = run();
    assert_eq!(code, 0, "{qualified}");
    assert_eq!(qualified["state"], "reused");
    assert_eq!(qualified["targets"].as_array().unwrap().len(), 2);

    let changed = capture("alpha", "shared-3333333333333333", true);
    let new_build = capture("alpha", "shared-1111111111111111", false);
    for (records, success, state, cause) in [
        (vec![changed], true, "not-reused", "executable-changed"),
        (vec![new_build], true, "not-reused", "not-fresh"),
        (vec![], true, "unavailable", "missing"),
        (
            vec![a_fresh.clone(), a_fresh.clone()],
            true,
            "unavailable",
            "duplicate",
        ),
        (
            vec![a_fresh.clone(), b_fresh],
            true,
            "unavailable",
            "unexpected",
        ),
        (
            vec![a_fresh],
            false,
            "unavailable",
            "did not finish successfully",
        ),
    ] {
        write_capture("alpha.jsonl", records, success);
        let (code, report) = run();
        assert_ne!(code, 0, "{report}");
        assert_eq!(report["state"], state);
        assert!(report.to_string().contains(cause), "{report}");
    }
}

fn read_membership(root: &std::path::Path) -> Output {
    Command::new("python3")
        .arg(repo_root().join(READER))
        .arg("--json")
        .current_dir(root)
        .output()
        .unwrap()
}

struct ProcessCalls(bool);
impl<'ast> syn::visit::Visit<'ast> for ProcessCalls {
    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        // A test that re-runs its own binary for ONE exact test path
        // (boss_testing::reexec) names that path without the module a
        // group prefixes it with, so its child runs nothing: two of
        // boss-jobs' files failed that way when grouped (backlog 0ce148fc,
        // run b6d2260e).
        if let syn::Expr::Path(path) = &*call.func
            && path.path.segments.iter().any(|s| s.ident == "ReExec")
        {
            self.0 = true;
        }
        if let syn::Expr::Path(path) = &*call.func
            && path.path.segments.last().is_some_and(|s| {
                // Construct this inspected name without spelling a subscriber
                // call in this detector's own source: the separate capture
                // ownership pin intentionally scans source text.
                s.ident == ["set", "global", "default"].join("_")
                    || matches!(
                        s.ident.to_string().as_str(),
                        "current_exe" | "set_current_dir" | "set_var" | "remove_var"
                    )
            })
        {
            self.0 = true;
        }
        syn::visit::visit_expr_call(self, call);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if matches!(call.method.to_string().as_str(), "init" | "try_init") {
            self.0 = true;
        }
        syn::visit::visit_expr_method_call(self, call);
    }
}

fn owns_process_state(text: &str) -> bool {
    let ast = syn::parse_file(text).unwrap();
    let mut calls = ProcessCalls(false);
    syn::visit::Visit::visit_file(&mut calls, &ast);
    calls.0
}

#[test]
fn method_subscriber_initializers_own_their_process() {
    for method in ["init", "try_init"] {
        let fixture = format!("fn sample() {{ tracing_subscriber::fmt().{method}(); }}");
        assert!(
            owns_process_state(&fixture),
            "{method} installs process state"
        );
    }
}

#[test]
fn every_original_file_has_exactly_one_compiled_owner() {
    let out = read_membership(&repo_root());
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let membership: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    // Both grouped crates are read: the reader finds them by their own
    // `autotests = false`, and a crate that loses it would silently
    // return to one program per file (backlog 0ce148fc).
    for package in ["boss-testing", "boss-jobs"] {
        assert!(
            membership[package]["groups"]
                .as_object()
                .is_some_and(|groups| !groups.is_empty()),
            "{package} links its plain test files as groups"
        );
    }
    for (package, crate_membership) in membership.as_object().unwrap() {
        let dir = repo_root().join(crate_membership["dir"].as_str().unwrap());
        let owners = &crate_membership["owners"];
        assert!(!owners.as_object().unwrap().is_empty(), "{package}");
        let manifest: toml::Value =
            toml::from_str(&std::fs::read_to_string(dir.join("Cargo.toml")).unwrap()).unwrap();
        for target in manifest["test"].as_array().unwrap() {
            if target.get("required-features").is_some() {
                let name = target["name"].as_str().unwrap();
                assert_eq!(
                    owners[name], name,
                    "{package}: feature gates stay on their original target"
                );
                assert_eq!(
                    target["required-features"].as_array().unwrap(),
                    &[toml::Value::String("postgres".into())]
                );
            }
        }
        for (name, owner) in owners.as_object().unwrap() {
            let file = dir.join("tests").join(format!("{name}.rs"));
            if owns_process_state(&std::fs::read_to_string(file).unwrap()) {
                assert_eq!(
                    owner, name,
                    "{package}: {name} owns process state and must remain dedicated"
                );
            }
        }
    }
    // These callers address an exact unprefixed test name in their own
    // current executable; a module prefix would silently select no test.
    for name in [
        "gate_sh",
        "the_build_floor_lives_once",
        "integration_packaging",
    ] {
        assert_eq!(membership["boss-testing"]["owners"][name], name);
    }
}

/// The records `gate.sh` derives for a reader test or a crate pin name a
/// tests/ file's OWN target (`boss-jobs test:<file> <file>`). Once the
/// file links into a group cargo has no target of that name, so the map
/// must answer the group, which the runner then filters to `<file>::`
/// (backlog 0ce148fc). Every boss-jobs file, through the reader's stdin.
#[test]
fn every_jobs_file_maps_to_the_target_that_links_it() {
    use std::io::Write;
    let out = read_membership(&repo_root());
    assert!(out.status.success());
    let membership: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let owners = membership["boss-jobs"]["owners"].as_object().unwrap();
    let records: String = owners
        .keys()
        .map(|file| format!("boss-jobs test:{file} {file}\n"))
        .collect();
    let mut child = Command::new("python3")
        .arg(repo_root().join(READER))
        .current_dir(repo_root())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Written from a thread of its own: the records and their answer are
    // each near a pipe's buffer, and a full stdout pipe would stop the
    // reader taking more stdin.
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || stdin.write_all(records.as_bytes()));
    let mapped = child.wait_with_output().unwrap();
    writer.join().unwrap().unwrap();
    assert!(mapped.status.success());
    let lines: Vec<String> = String::from_utf8(mapped.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    let want: Vec<String> = owners
        .iter()
        .map(|(file, owner)| format!("boss-jobs test:{} {file}", owner.as_str().unwrap()))
        .collect();
    assert_eq!(lines, want);
    assert!(
        lines.iter().any(|l| l.contains("test:group_")),
        "some boss-jobs file maps into a group"
    );
}

/// boss-jobs' plain (not `postgres`) test programs stay few (backlog
/// 0ce148fc). One program per file made a boss-jobs source edit relink
/// 285 of them, about 80% of a check lane's compile (run b6d2260e); the
/// grouping left 42 — four groups and 38 files that cannot join one yet
/// (each named with its reason in boss-jobs' Cargo.toml). A new plain
/// file joins a group, so this bound moves only with a reason written
/// beside the target it adds.
#[test]
fn the_jobs_plain_test_programs_stay_few() {
    let manifest: toml::Value = toml::from_str(
        &std::fs::read_to_string(repo_root().join("crates/core/boss-jobs/Cargo.toml")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        manifest["package"]["autotests"].as_bool(),
        Some(false),
        "boss-jobs compiles only the targets it names"
    );
    let plain = manifest["test"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|target| target.get("required-features").is_none())
        .count();
    assert!(
        plain <= 42,
        "{plain} plain boss-jobs test programs exceed the bound of 42: put a new file in a tests/groups/<area>.rs"
    );
}

#[test]
fn unread_missing_duplicate_and_mixed_membership_refuse() {
    for (tag, group, extra) in [
        ("missing", "#[path = \"../a.rs\"]\nmod a;\n", true),
        (
            "duplicate",
            "#[path = \"../a.rs\"]\nmod a;\n#[path = \"../a.rs\"]\nmod a;\n",
            false,
        ),
        ("unread", "include!(\"../a.rs\");\n", false),
        ("harness", "#[path = \"../a.rs\"]\nmod a;\n", false),
        (
            "mixed",
            "#[path = \"../a.rs\"]\nmod a;\n#[path = \"../b.rs\"]\nmod b;\n",
            true,
        ),
    ] {
        let root = boss_testing::scratch_dir(&format!("integration-membership-{tag}"));
        let crate_dir = root.join("crates/core/boss-testing");
        boss_testing::create_dir(&crate_dir.join("tests/groups"));
        boss_testing::write_file(
            &crate_dir.join("Cargo.toml"),
            "[package]\nname=\"boss-testing\"\nautotests=false\n[[test]]\nname=\"group\"\npath=\"tests/groups/group.rs\"\n",
        );
        boss_testing::write_file(
            &crate_dir.join("tests/a.rs"),
            "//! tree-wide pin\n#[test]\nfn a() {}\n",
        );
        if tag == "harness" {
            let manifest = crate_dir.join("Cargo.toml");
            let text = std::fs::read_to_string(&manifest).unwrap() + "harness=false\n";
            boss_testing::write_file(&manifest, &text);
        }
        if extra {
            boss_testing::write_file(&crate_dir.join("tests/b.rs"), "#[test]\nfn b() {}\n");
        }
        boss_testing::write_file(&crate_dir.join("tests/groups/group.rs"), group);
        let out = read_membership(&root);
        assert!(
            !out.status.success(),
            "{tag} must refuse, got {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
}

#[test]
fn integration_executable_count_stays_bounded() {
    let root = repo_root().join("crates/core/boss-testing");
    let manifest: toml::Value =
        toml::from_str(&std::fs::read_to_string(root.join("Cargo.toml")).unwrap()).unwrap();
    let explicit = manifest["test"].as_array().unwrap().len();
    let automatic = manifest["package"]
        .get("autotests")
        .and_then(toml::Value::as_bool)
        .unwrap_or(true);
    let count = if automatic {
        std::fs::read_dir(root.join("tests"))
            .unwrap()
            .map(Result::unwrap)
            .filter(|e| e.path().extension().is_some_and(|x| x == "rs"))
            .count()
    } else {
        explicit
    };
    assert!(
        count <= 32,
        "{count} integration executables exceed the 32-target packaging budget"
    );
}

#[test]
fn group_members_are_sorted_and_missing_sources_name_the_placement_door() {
    let root = boss_testing::scratch_dir("integration-sorted-guidance");
    let dir = root.join("crates/core/boss-testing");
    boss_testing::create_dir(&dir.join("tests/groups"));
    boss_testing::write_file(
        &dir.join("Cargo.toml"),
        "[package]\nname=\"boss-testing\"\nautotests=false\n[[test]]\nname=\"group\"\npath=\"tests/groups/area.rs\"\n",
    );
    for name in ["a", "b"] {
        boss_testing::write_file(
            &dir.join(format!("tests/{name}.rs")),
            "#[test]\nfn sample() {}\n",
        );
    }
    let group = dir.join("tests/groups/area.rs");
    boss_testing::write_file(
        &group,
        "#[path = \"../b.rs\"]\nmod b;\n#[path = \"../a.rs\"]\nmod a;\n",
    );
    let out = read_membership(&root);
    assert!(!out.status.success(), "unsorted group must refuse");
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        error.contains("sorted") && error.contains("area.rs"),
        "{error}"
    );
    boss_testing::write_file(
        &group,
        "#[path = \"../a.rs\"]\nmod a;\n#[path = \"../b.rs\"]\nmod b;\n",
    );
    assert!(read_membership(&root).status.success());
    boss_testing::write_file(&dir.join("tests/c.rs"), "#[test]\nfn sample() {}\n");
    let out = read_membership(&root);
    assert!(!out.status.success());
    let error = String::from_utf8_lossy(&out.stderr);
    for guidance in [
        "missing=['c']",
        "tests/groups/",
        "alphabetical",
        "process",
        "[[test]]",
    ] {
        assert!(error.contains(guidance), "missing {guidance:?}: {error}");
    }
    for name in ["no-session", "no_service"] {
        boss_testing::write_file(
            &dir.join(format!("tests/{name}.rs")),
            "#[test]\nfn sample() {}\n",
        );
    }
    boss_testing::write_file(
        &group,
        "#[path = \"../a.rs\"]\nmod a;\n#[path = \"../b.rs\"]\nmod b;\n#[path = \"../c.rs\"]\nmod c;\n#[path = \"../no-session.rs\"]\nmod no_session;\n#[path = \"../no_service.rs\"]\nmod no_service;\n",
    );
    let formatted = Command::new("rustfmt")
        .args(["--edition", "2024", "--emit", "files"])
        .arg(&group)
        .output()
        .unwrap();
    assert!(
        formatted.status.success(),
        "{}",
        String::from_utf8_lossy(&formatted.stderr)
    );
    let actual = std::fs::read_to_string(&group).unwrap();
    assert!(actual.find("mod no_service;").unwrap() < actual.find("mod no_session;").unwrap());
    let out = read_membership(&root);
    assert!(
        out.status.success(),
        "actual rustfmt module order must be accepted: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}
