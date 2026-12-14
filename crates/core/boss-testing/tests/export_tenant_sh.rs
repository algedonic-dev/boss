//! `export-tenant.sh` — the live registries come back to the tenant repo
//! as ONE reviewed branch, `export/<instance>/<tenant-main-sha12>`, and
//! never onto main (backlog 7be8a3ea, design 77e36e73).
//!
//! WHY. Measured 2026-09-25 and again 2026-09-27: `boss tenant export` of
//! prod into a fresh clone of the tenant repo changed 13 of 15 seed files
//! — the repo that bootstraps the instance was far behind it, and the
//! only way to bring it back was an operator running the export by hand
//! and pushing what it wrote. David, 2026-10-18: a hand-run ops command
//! is a coverage gap. Design 77e36e73 (decided 2026-11-14) makes the
//! export a bounded forge verb that reads prod and writes exactly one
//! thing, a branch, which reaches main only through `merge-tenant-main`
//! (an independent tenant-reviewer's release, then David's passkey). This
//! file pins that slice: its refusals, the rows it will not write, and —
//! since review ab386e53 — that it writes no branch at all until the
//! design's earlier cars give its judge a publish base (car a) and a
//! platform-baseline filter (car b). The branch-writing half is
//! re-qualified, with its own fixture, by the car that lets the judge
//! adopt a file.
//!
//! THE FIXTURE is merge_tenant_main_sh.rs's forge on disk — a bare tenant
//! repo at `<forge>/david/algedonic-llc.git`, the name the real
//! `infra/cluster/instances.toml` gives prod, and a stand-in BOSS
//! checkout whose `forgejo` remote is `<forge>/david/boss.git`, which is
//! how the converge and merge-tenant-main derive a tenant's URL — and
//! publish_tenant_sh.rs's stub CLI: `tenant check` passes unless the tree
//! says BROKEN, `tenant export` copies a directory standing in for the
//! live registries into the copy it runs in and names each file it read,
//! and every call logs a timestamped line to stderr as the real CLI does.

use std::path::{Path, PathBuf};
use std::process::Command;

use boss_testing::{repo_root, scratch_dir, write_exec, write_file};

fn script() -> PathBuf {
    repo_root().join("infra/forge/export-tenant.sh")
}

const DOOR: &str = "http://192.0.2.7:7900";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .envs(git_env())
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Identity and isolation for every git this file runs — the gate's uid
/// has no usable HOME.
fn git_env() -> Vec<(&'static str, String)> {
    vec![
        ("GIT_CONFIG_NOSYSTEM", "1".into()),
        ("GIT_CONFIG_GLOBAL", "/dev/null".into()),
        ("GIT_AUTHOR_NAME", "fixture".into()),
        ("GIT_AUTHOR_EMAIL", "fixture@example.invalid".into()),
        ("GIT_COMMITTER_NAME", "fixture".into()),
        ("GIT_COMMITTER_EMAIL", "fixture@example.invalid".into()),
    ]
}

fn put(p: &Path, body: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    write_file(p, body);
}

/// The stand-in CLI: `check` and `export` only — the export verb runs
/// nothing else, and a call it should not make exits 2.
const STUB: &str = r#"#!/usr/bin/env bash
echo "$*" >> "$STUB_LOG"
echo "$(date -u +%Y-%m-%dT%H:%M:%S.%NZ)  INFO boss_core::machine_token: machine token appeared dir=/etc/boss-doors/machine-token" >&2
[ "$1" = tenant ] || exit 2
case "$2" in
check)
    echo "boss tenant check $3"
    if grep -rq BROKEN .; then echo '0 ok, 0 missing, 1 invalid, 0 unknown — FAIL'; exit 1; fi
    echo '2 ok, 0 missing, 0 invalid, 0 unknown — PASS' ;;
export)
    [ -d "$STUB_LIVE" ] || { echo "GET /api/classes: connection refused" >&2; exit 1; }
    echo "boss tenant export $3 (tenant_id algedonic)"
    cp -r "$STUB_LIVE"/. .
    (cd "$STUB_LIVE" && find . -type f | sed 's#^\./##' | sort) | while read -r f; do
        printf '  %-9s %-24s  1 row(s)\n' changed "$f"
    done
    echo "0 added, 1 changed, 0 unchanged, 0 skipped — the instance is the truth; this directory is its bootstrap" ;;
*) exit 2 ;;
esac
"#;

/// Tenant main, hand-written: comments, its own key order and quoting.
const TREE_AGENTS: &str = "# The agents the company runs.\n[[agent]]\nid = \"agent-a\"\nrole = \"builder\"\ndisplay_name = \"Agent A\"\n";
const TREE_LOCATIONS: &str = "# One office. Hand-written: this comment, the key order and the\n# quoting are not the export's.\n[[location]]\nname = 'HQ'\nid = \"loc-algedonic-hq\"\n\ntimezone = \"UTC\"\n";
const TREE_CREDENTIALS: &str =
    "# Credentials the company holds.\n[[credential]]\nid = \"forge-token\"\nkind = \"token\"\n";
/// The instance, in the export's canonical form. agents holds one row
/// the tree declares differently (an operator's edit in /it/registry);
/// locations the SAME row in another layout; credentials the tree's row
/// AND one the tree does not declare.
const LIVE_AGENTS: &str = "# [[agent]] rows exported from the instance by `boss tenant export`.\n\n[[agent]]\ndisplay_name = \"Agent A\"\nid = \"agent-a\"\nrole = \"reviewer\"\n";
const LIVE_LOCATIONS: &str = "# [[location]] rows exported from the instance by `boss tenant export`.\n\n[[location]]\nid = \"loc-algedonic-hq\"\nname = \"HQ\"\ntimezone = \"UTC\"\n";
const LIVE_CREDENTIALS: &str = "# [[credential]] rows exported from the instance by `boss tenant export`.\n\n[[credential]]\nid = \"forge-token\"\nkind = \"token\"\n\n[[credential]]\nid = \"tunnel\"\nkind = \"token\"\n";

struct Fixture {
    root: PathBuf,
    work: PathBuf,
    bare: PathBuf,
    boss: PathBuf,
    live: PathBuf,
    sor_env: PathBuf,
    cli: PathBuf,
    log: PathBuf,
}

fn fixture() -> Fixture {
    let root = scratch_dir("export-tenant");
    let bare = root.join("forge/david/algedonic-llc.git");
    let work = root.join("work");
    let boss = root.join("boss");
    let live = root.join("live");
    std::fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "-q", "--bare", "-b", "main"]);

    std::fs::create_dir_all(&work).unwrap();
    git(&work, &["init", "-q", "-b", "main"]);
    put(
        &work.join("tenant.toml"),
        "[meta]\ntenant_id = \"algedonic\"\n",
    );
    put(&work.join("seeds/agents.toml"), TREE_AGENTS);
    put(&work.join("seeds/locations.toml"), TREE_LOCATIONS);
    put(&work.join("seeds/credentials.toml"), TREE_CREDENTIALS);
    put(
        &work.join("seeds/departments.toml"),
        "[[department]]\ncode = \"it\"\ndisplay_name = \"IT\"\n",
    );
    put(&work.join("README.md"), "the company's tenant\n");
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-q", "-m", "tenant main"]);
    git(&work, &["remote", "add", "forge", bare.to_str().unwrap()]);
    git(&work, &["push", "-q", "forge", "main"]);

    put(
        &live.join("tenant.toml"),
        "[meta]\ntenant_id = \"algedonic\"\n",
    );
    put(&live.join("seeds/agents.toml"), LIVE_AGENTS);
    put(&live.join("seeds/locations.toml"), LIVE_LOCATIONS);
    put(&live.join("seeds/credentials.toml"), LIVE_CREDENTIALS);

    std::fs::create_dir_all(&boss).unwrap();
    git(&boss, &["init", "-q", "-b", "main"]);
    let boss_remote = format!("file://{}/forge/david/boss.git", root.display());
    git(&boss, &["remote", "add", "forgejo", &boss_remote]);

    let sor_env = root.join("sor.env");
    put(&sor_env, &format!("BOSS_JOBS_URL={DOOR}\n"));
    let cli = root.join("boss-stub");
    write_exec(&cli, STUB);
    let log = root.join("cli.log");
    Fixture {
        root,
        work,
        bare,
        boss,
        live,
        sor_env,
        cli,
        log,
    }
}

impl Fixture {
    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let out = Command::new("bash")
            .arg(script())
            .args(args)
            .envs(git_env())
            .env("BOSS_TENANT_REMOTE_OF", &self.boss)
            .env_remove("BOSS_OPS_CHECKOUT")
            .env("BOSS_SOR_ENV", &self.sor_env)
            .env("BOSS_CLI", &self.cli)
            .env("STUB_LIVE", &self.live)
            .env("STUB_LOG", &self.log)
            .env("TMPDIR", &self.root)
            .output()
            .expect("the script runs");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn export(&self) -> (i32, String, String) {
        self.run(&["prod"])
    }

    fn main_sha(&self) -> String {
        git(&self.bare, &["rev-parse", "refs/heads/main"])
    }

    /// Every ref the tenant repo holds, `<sha> <ref>` per line.
    fn refs(&self) -> String {
        git(
            &self.bare,
            &["for-each-ref", "--format=%(objectname) %(refname)"],
        )
    }

    fn show(&self, rev: &str, path: &str) -> String {
        git(&self.bare, &["show", &format!("{rev}:{path}")])
    }

    /// Make the instance agree with the tree row by row (another layout).
    fn agree(&self) {
        put(
            &self.live.join("seeds/agents.toml"),
            &LIVE_AGENTS.replace("reviewer", "builder"),
        );
        put(&self.live.join("seeds/credentials.toml"), TREE_CREDENTIALS);
    }
}

/// The verb's own effect regex, judged by the runner's engine (jq).
fn effect_matches(line: &str) -> Option<bool> {
    let verb: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(repo_root().join("infra/ops/verbs/export-tenant.json")).unwrap(),
    )
    .unwrap();
    let re = verb["effect"]
        .as_str()
        .expect("export-tenant declares an effect");
    let out = Command::new("jq")
        .args([
            "-n",
            "--arg",
            "re",
            re,
            "--arg",
            "l",
            line,
            "$l | test($re)",
        ])
        .output()
        .ok()?;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(String::from_utf8_lossy(&out.stdout).trim() == "true")
}

fn last_line(out: &str) -> &str {
    out.lines().last().unwrap_or("")
}

/// Inert until design 77e36e73's cars (a) and (b) land (review ab386e53):
/// an instance that differs is read and judged, and with no publish base
/// and no ownership filter even an operator's edit and a live-only row
/// are held, named and left off the tenant repo. A file whose rows agree
/// is not named at all.
#[test]
fn a_differing_instance_is_read_and_named_and_pushes_nothing() {
    let f = fixture();
    let main = f.main_sha();
    let before = f.refs();
    let (code, out, err) = f.export();
    assert_eq!(code, 0, "{out}\n{err}");
    assert_eq!(f.main_sha(), main, "the export moved main");
    assert_eq!(f.refs(), before, "an inert export pushed a ref");
    assert!(
        out.contains("  held back seeds/agents.toml — ") && out.contains("agent[id=agent-a]"),
        "{out}"
    );
    assert!(
        out.contains("  held back seeds/credentials.toml — ")
            && out.contains("credential[id=tunnel]"),
        "{out}"
    );
    assert!(!out.contains("held back seeds/locations.toml"), "{out}");
    let line = last_line(&out);
    assert!(
        line.ends_with("— nothing exported, no branch pushed"),
        "{line}"
    );
    if let Some(m) = effect_matches(line) {
        assert!(m, "the verb's effect does not match its own line: {line}");
    }
    // The export ran through the door the SoR env names, and nothing
    // published.
    let calls = std::fs::read_to_string(&f.log).unwrap();
    assert!(
        calls.contains(&format!("tenant export . --door {DOOR}")),
        "{calls}"
    );
    assert!(!calls.contains("publish"), "{calls}");
}

/// Review ab386e53 (CHANGES on car 4739d541): the verb wrote what design
/// 77e36e73's Q1 and Q2 resolutions exclude. Its input, verbatim: the
/// tenant declares only loc-algedonic-hq, and the instance also holds the
/// platform's own defaults loc-hq, loc-field-default and
/// loc-remote-default, unchanged — Q1 drops those. And a row the repo
/// edited after the publish the instance still holds (the live row IS
/// the published base, the repo moved on) — Q2 keeps the repo's row. The
/// accepted car order puts the publish base (car a) and the ownership
/// filter (car b) before this verb, so until they land no branch may
/// carry either row: every branch the tenant repo holds after the run
/// lacks the defaults and keeps the repo's edit, and each held file is
/// named with the input it waits for.
#[test]
fn platform_defaults_and_a_repo_ahead_edit_never_reach_an_export_branch() {
    let f = fixture();
    let repo_edit = TREE_AGENTS.replace("builder", "reviewer");
    put(&f.work.join("seeds/agents.toml"), &repo_edit);
    git(
        &f.work,
        &["commit", "-q", "-am", "the repo moves agent-a on"],
    );
    git(&f.work, &["push", "-q", "forge", "main"]);
    // The instance still holds what was published: agent-a as a builder.
    put(
        &f.live.join("seeds/agents.toml"),
        &LIVE_AGENTS.replace("reviewer", "builder"),
    );
    put(&f.live.join("seeds/credentials.toml"), TREE_CREDENTIALS);
    let defaults = "\n[[location]]\nid = \"loc-field-default\"\nname = \"Field\"\ntimezone = \"UTC\"\n\n[[location]]\nid = \"loc-hq\"\nname = \"HQ\"\ntimezone = \"UTC\"\n\n[[location]]\nid = \"loc-remote-default\"\nname = \"Remote\"\ntimezone = \"UTC\"\n";
    put(
        &f.live.join("seeds/locations.toml"),
        &format!("{LIVE_LOCATIONS}{defaults}"),
    );
    let main = f.main_sha();
    let before = f.refs();
    let (code, out, err) = f.export();
    assert_eq!(code, 0, "{out}\n{err}");
    assert_eq!(f.main_sha(), main, "the export moved main");
    assert_eq!(
        f.refs(),
        before,
        "an export with nothing it may write pushed a ref"
    );
    for line in f.refs().lines() {
        let rev = line.split(' ').next().unwrap();
        let locations = f.show(rev, "seeds/locations.toml");
        for id in ["loc-hq", "loc-field-default", "loc-remote-default"] {
            assert!(
                !locations.contains(&format!("\"{id}\"")),
                "{line}: a platform default reached the tenant repo: {locations}"
            );
        }
        assert_eq!(f.show(rev, "seeds/agents.toml"), repo_edit.trim_end());
    }
    // Each held file names its rows and what it waits for.
    let held_locations = out
        .lines()
        .find(|l| l.starts_with("  held back seeds/locations.toml"))
        .unwrap_or_else(|| panic!("locations not held: {out}"));
    assert!(
        held_locations.contains("location[id=loc-hq]") && held_locations.contains("platform"),
        "{held_locations}"
    );
    let held_agents = out
        .lines()
        .find(|l| l.starts_with("  held back seeds/agents.toml"))
        .unwrap_or_else(|| panic!("agents not held: {out}"));
    assert!(
        held_agents.contains("agent[id=agent-a]") && held_agents.contains("publish base"),
        "{held_agents}"
    );
    let line = last_line(&out);
    assert!(
        line.ends_with("— nothing exported, no branch pushed"),
        "{line}"
    );
    if let Some(m) = effect_matches(line) {
        assert!(m, "{line}");
    }
}

#[test]
fn an_instance_that_agrees_row_by_row_pushes_nothing() {
    let f = fixture();
    f.agree();
    let before = f.refs();
    let (code, out, err) = f.export();
    assert_eq!(code, 0, "{out}\n{err}");
    assert_eq!(f.refs(), before, "an empty export pushed a ref");
    let line = last_line(&out);
    assert!(
        line.ends_with("— nothing exported, no branch pushed"),
        "{line}"
    );
    if let Some(m) = effect_matches(line) {
        assert!(m, "{line}");
    }
}

#[test]
fn a_file_declaring_rows_the_instance_lacks_is_held_back_not_rewritten() {
    let f = fixture();
    // The repo is ahead: a location authored and not yet published. The
    // export would rewrite the file without it — deleting a row a person
    // wrote — so the file is held back and named with every reason.
    let ahead = format!(
        "{TREE_LOCATIONS}\n[[location]]\nid = \"loc-warehouse\"\nname = \"Warehouse\"\ntimezone = \"UTC\"\n"
    );
    put(&f.work.join("seeds/locations.toml"), &ahead);
    put(
        &f.live.join("seeds/locations.toml"),
        &format!(
            "{LIVE_LOCATIONS}\n[[location]]\nid = \"loc-hq\"\nname = \"Platform HQ\"\ntimezone = \"UTC\"\n"
        ),
    );
    git(&f.work, &["commit", "-q", "-am", "a warehouse"]);
    git(&f.work, &["push", "-q", "forge", "main"]);
    let before = f.refs();
    let (code, out, err) = f.export();
    assert_eq!(code, 0, "{out}\n{err}");
    assert_eq!(f.refs(), before, "a held file reached a branch");
    let held = out
        .lines()
        .find(|l| l.starts_with("  held back seeds/locations.toml — "))
        .unwrap_or_else(|| panic!("locations not held: {out}"));
    // Both reasons, not the first one found: the row the repo is ahead
    // on, and the live row that may be the platform's.
    assert!(
        held.contains("location[id=loc-warehouse]") && held.contains("location[id=loc-hq]"),
        "{held}"
    );
}

#[test]
fn an_unreadable_instance_pushes_nothing() {
    // The live read fails: exit 1, a failure, never an empty export.
    let f = fixture();
    std::fs::remove_dir_all(&f.live).unwrap();
    let before_dark = f.refs();
    let (code, out, err) = f.export();
    assert_eq!(code, 1, "{out}\n{err}");
    assert_eq!(f.refs(), before_dark);
    assert!(err.contains("FAILED"), "{err}");
}

#[test]
fn an_instance_the_door_does_not_reach_or_a_bad_argument_is_refused() {
    let f = fixture();
    let before = f.refs();
    // The playground is image-sourced; an unknown name is no instance; a
    // malformed name and a second argument are refused before any read.
    for args in [
        vec!["playground"],
        vec!["nowhere"],
        vec!["Prod"],
        vec!["prod", "main"],
        vec![],
    ] {
        let (code, out, err) = f.run(&args);
        assert_eq!(code, 78, "{args:?}: {out}\n{err}");
        assert!(err.contains("REFUSED"), "{args:?}: {err}");
    }
    assert_eq!(f.refs(), before);
    assert!(!f.log.exists(), "a refused argument still called the CLI");
}

/// Review 78081665 (CHANGES on car 4739d541): a tenant tree is data the
/// verb does not control, and git carries a symbolic link as a blob. The
/// verb unpacked it with its links intact and ran the export in it, and
/// the export writes each changed file with `std::fs::write`, which
/// follows a link — so a linked seed file, or a linked `seeds/`, sent the
/// write outside the scratch tree with the checkout owner's permissions,
/// even on a run the judge then held whole. Both shapes, each with the
/// stub CLI writing through whatever the tree holds as the real one does:
/// the verb refuses before the CLI runs, names the link, and nothing
/// outside the scratch tree changes.
#[test]
fn a_linked_path_in_the_tenant_tree_is_refused_before_the_export_writes() {
    for (shape, link_at, target_is_dir) in [
        ("a linked seed file", "seeds/locations.toml", false),
        ("a linked seeds directory", "seeds", true),
    ] {
        let f = fixture();
        let outside = f.root.join("outside");
        let victim = outside.join("locations.toml");
        put(&victim, "# outside the scratch tree — never written\n");
        let link = f.work.join(link_at);
        if link.is_dir() {
            std::fs::remove_dir_all(&link).unwrap();
        } else {
            std::fs::remove_file(&link).unwrap();
        }
        let target = if target_is_dir { &outside } else { &victim };
        std::os::unix::fs::symlink(target, &link).unwrap();
        git(&f.work, &["add", "-A"]);
        git(&f.work, &["commit", "-q", "-m", shape]);
        git(&f.work, &["push", "-q", "forge", "main"]);
        let before = f.refs();
        let (code, out, err) = f.export();
        // The out-of-tree write first: it is the harm, and the exit code
        // alone would not show it happened.
        assert_eq!(
            std::fs::read_to_string(&victim).unwrap(),
            "# outside the scratch tree — never written\n",
            "{shape}: the export wrote through the link\n{out}\n{err}"
        );
        let mut beside: Vec<_> = std::fs::read_dir(&outside)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        beside.sort();
        assert_eq!(
            beside,
            ["locations.toml"],
            "{shape}: the export wrote beside the link's target\n{out}\n{err}"
        );
        assert_eq!(code, 78, "{shape}: {out}\n{err}");
        assert!(
            err.contains("REFUSED") && err.contains(link_at),
            "{shape}: the refusal does not name the link: {err}"
        );
        assert!(
            !f.log.exists(),
            "{shape}: the CLI ran in a tree holding a link: {}",
            std::fs::read_to_string(&f.log).unwrap_or_default()
        );
        assert_eq!(f.refs(), before, "{shape}");
    }
}

#[test]
fn the_verb_is_one_forge_word_with_no_repo_door_or_branch_parameter() {
    let p = repo_root().join("infra/ops/verbs/export-tenant.json");
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
    assert_eq!(v["hosts"], serde_json::json!(["forge"]));
    assert_eq!(
        v["argv"],
        serde_json::json!(["infra/forge/export-tenant.sh", "{1}"])
    );
    let names: Vec<&str> = v["params"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["instance"],
        "the repo, the door and the branch are never parameters"
    );
    assert!(v["about"].as_str().unwrap().contains("MUTATING"));
    // Unattended by design (it writes only a branch); main's two locks
    // are merge-tenant-main's, not this verb's.
    assert_ne!(v["requires_approval"], true);
    // The only push names an export/ branch; the script never names a
    // refspec onto the tenant's main.
    let body = std::fs::read_to_string(script()).unwrap();
    let pushes: Vec<&str> = body
        .lines()
        .filter(|l| {
            !l.trim_start().starts_with('#') && (l.contains("g push ") || l.contains("git push"))
        })
        .collect();
    assert_eq!(pushes.len(), 1, "{pushes:?}");
    assert!(pushes[0].contains("refs/heads/$BRANCH"), "{pushes:?}");
    assert!(
        body.contains("BRANCH=\"export/$INSTANCE/"),
        "the branch is not export/<instance>/…"
    );
}

fn rows(tree: &[(&str, &str)], live: &[(&str, &str)], read: &str) -> (i32, String, String) {
    let root = scratch_dir("tenant-rows-export");
    for (side, files) in [("tree", tree), ("live", live)] {
        std::fs::create_dir_all(root.join(side)).unwrap();
        for (file, body) in files {
            put(&root.join(side).join(file), body);
        }
    }
    let out = Command::new("python3")
        .arg("-I")
        .arg(repo_root().join("infra/forge/tenant-rows.py"))
        .arg("export")
        .arg(root.join("tree"))
        .arg(root.join("live"))
        .arg(read)
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn only_unchanged_undeclared_platform_locations_are_exclusion_candidates() {
    let python = r#"
import json
import runpy
import subprocess
import sys

judge = runpy.run_path(sys.argv[1])["unchanged_platform_location_ids"]
inventory = json.loads(subprocess.check_output(["bash", sys.argv[2], "seeds"]))
example_id = inventory["locations"][0]
seeded = [
    {"id": "baseline", "name": "Baseline", "capacity": 2.0},
    {"id": "declared", "name": "Declared"},
    {"id": "changed", "name": "Original"},
    {"id": "extra-field", "name": "Original"},
    {"id": example_id, "name": "Example"},
]
tree = [{"id": "declared", "name": "Declared"}]
live = [
    {"capacity": 2, "name": "Baseline\n", "id": "baseline"},
    {"id": "declared", "name": "Declared"},
    {"id": "changed", "name": "Changed"},
    {"id": "extra-field", "name": "Original", "kind": "tenant-added"},
    {"id": example_id, "name": "Example"},
    {"id": "unknown", "name": "Unknown"},
]
assert judge(tree, live, seeded, inventory) == ["baseline"]
for invalid, bad_rows in [({}, seeded), ({"locations": []}, seeded),
                          (inventory, seeded + [seeded[0]])]:
    try:
        judge(tree, live, bad_rows, invalid)
    except ValueError:
        continue
    raise AssertionError("an unread or ambiguous reference is not evidence")
"#;
    let out = Command::new("python3")
        .arg("-I")
        .args(["-c", python])
        .arg(repo_root().join("infra/forge/tenant-rows.py"))
        .arg(repo_root().join("infra/postgres/example-reference-rows.sh"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn three_way_comparison_distinguishes_repo_edits_from_live_edits() {
    let python = r#"
import runpy
import sys

judge = runpy.run_path(sys.argv[1])["three_way_rows"]

def step(slug, title):
    return {"slug": slug, "title": title}

def workflow(kind, title, steps):
    return {"kind": kind, "title": title, "steps": steps}

base = [
    workflow("repo", "Published", [step("decide", "Original")]),
    workflow("live", "Published", [step("decide", "Original")]),
    workflow("both", "Published", [step("decide", "Original")]),
    {"kind": "same", "version": 1.0},
]
repo = [
    workflow("both", "Repo title", [step("decide", "Original")]),
    workflow("live", "Published", [step("decide", "Original")]),
    workflow("repo", "Published", [step("decide", "Repo step")]),
    workflow("repo-added", "New declaration", []),
    {"kind": "same", "version": 1, "note": "agreed\n", "optional": []},
]
live = [
    workflow("live", "Published", [step("decide", "Live step")]),
    workflow("both", "Published", [step("decide", "Live step")]),
    workflow("repo", "Published", [step("decide", "Original")]),
    workflow("live-added", "New live row", []),
    {"kind": "same", "version": 1, "note": "agreed"},
]
changes = judge(base, repo, live, "workflow")
assert [(ident, change["kind"]) for ident, change in changes.items()] == [
    ("workflow[kind=both]", "conflict"),
    ("workflow[kind=live-added]", "live-only"),
    ("workflow[kind=live]", "live-only"),
    ("workflow[kind=repo-added]", "repo-only"),
    ("workflow[kind=repo]", "repo-only"),
], changes
conflict = changes["workflow[kind=both]"]
assert 'title = "Published"' in conflict["base"]
assert 'title = "Repo title"' in conflict["repo"]
assert 'steps[slug=decide].title = "Original"' in conflict["repo"]
assert 'steps[slug=decide].title = "Live step"' in conflict["live"]
assert 'steps[slug=decide].title = "Repo step"' in changes["workflow[kind=repo]"]["repo"]
assert changes["workflow[kind=repo-added]"]["live"] is None
assert changes["workflow[kind=live-added]"]["base"] is None
assert judge(base[::-1], repo[::-1], live[::-1], "workflow") == changes
ambiguous = judge(None, repo, live, "workflow")
assert ambiguous.keys() == changes.keys()
assert {change["kind"] for change in ambiguous.values()} == {"ambiguous"}
assert judge([], [], live[:1], "workflow")["workflow[kind=live]"]["kind"] == "live-only"

# Match the publisher when the live reader fills an undeclared default.
published = {"workflow": [{"kind": "visit", "steps": [{"kind": "task", "label": "Visit"}]}]}
live_default = {"workflow": [{"kind": "visit", "steps": [
    {"kind": "task", "label": "Visit", "executor_provenance": "advisory"},
]}]}
repo_edit = {"workflow": [{"kind": "visit", "steps": [{"kind": "task", "label": "Repo edit"}]}]}
ident = "workflow[kind=visit]"
assert judge(published, published, live_default, "workflows") == {}
assert judge(None, published, live_default, "workflows") == {}
change = judge(published, repo_edit, live_default, "workflows")[ident]
assert change["kind"] == "repo-only", change
assert 'steps[kind=task].executor_provenance = "advisory"' in change["live"]

# A field declared in the base still matters if the repo removed it
# and the live instance independently changed it.
repo_removal = {"workflow": [{"kind": "visit", "steps": [{"kind": "task"}]}]}
live_edit = {"workflow": [{"kind": "visit", "steps": [
    {"kind": "task", "label": "Live edit", "executor_provenance": "advisory"},
]}]}
assert judge(published, repo_removal, live_default, "workflows")[ident]["kind"] == "repo-only"
assert judge(published, repo_removal, live_edit, "workflows")[ident]["kind"] == "conflict"

# Publish expands plural grant axes before matching, keeping scope as a value.
def grants(**axes):
    return {"grants": [{"role": "viewer", "resource": "workflow", **axes}]}

policy = judge(
    grants(actions=["read", "list"], scope="all"),
    grants(actions=["read", "list"], scope="department"),
    grants(action="read", scope="self"),
    "policy_rules",
)
read = policy["grants[role=viewer,resource=workflow,action=read]"]
assert read["kind"] == "conflict"
assert 'scope = "department"' in read["repo"]
assert 'scope = "self"' in read["live"]
"#;
    let out = Command::new("python3")
        .arg("-I")
        .args(["-c", python])
        .arg(repo_root().join("infra/forge/tenant-rows.py"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn location_plan_composes_the_baseline_and_publish_base() {
    let python = r#"
import json
import pathlib
import subprocess
import sys

script, scratch = sys.argv[1:]
fixture = pathlib.Path(scratch) / "locations.json"

def location(ident, name):
    return {"id": ident, "name": name}

plain = location("loc-platform", "Platform")
declared = location("loc-declared", "Declared")
example = location("loc-example", "Example")
edited_seed = location("loc-edited", "Seeded")
removed = location("loc-removed", "Previously declared")
repo_base = location("loc-repo", "Published")
live_base = location("loc-live", "Published")
both_base = location("loc-conflict", "Published")
snapshot = {
    "base": [declared, removed, repo_base, live_base, both_base],
    "repo": [declared, location("loc-repo", "Repository edit"), live_base,
             location("loc-conflict", "Repository edit")],
    "live": [plain, declared, example, location("loc-edited", "Instance edit"),
             removed, repo_base, location("loc-live", "Instance edit"),
             location("loc-conflict", "Instance edit")],
    "seeded": [plain, declared, example, edited_seed, removed],
    "example_inventory": {"locations": ["loc-example"]},
}

def invoke(inputs):
    fixture.write_text(json.dumps(inputs), encoding="utf-8")
    return subprocess.run([sys.executable, "-I", script, "plan-locations", fixture],
                          capture_output=True, text=True)

def plan(inputs):
    result = invoke(inputs)
    assert result.returncode == 0, result.stderr
    return result.stdout, json.loads(result.stdout)

out, result = plan(snapshot)
assert result["excluded_baseline_ids"] == ["loc-platform"], result
changes = result["changes"]
assert {ident: change["kind"] for ident, change in changes.items()} == {
    "locations[id=loc-conflict]": "conflict",
    "locations[id=loc-edited]": "live-only",
    "locations[id=loc-example]": "live-only",
    "locations[id=loc-live]": "live-only",
    "locations[id=loc-removed]": "repo-only",
    "locations[id=loc-repo]": "repo-only",
}, changes
conflict = changes["locations[id=loc-conflict]"]
assert 'name = "Published"' in conflict["base"]
assert 'name = "Repository edit"' in conflict["repo"]
assert 'name = "Instance edit"' in conflict["live"]
assert changes["locations[id=loc-removed]"]["repo"] is None
_, declared_edit = plan(dict(snapshot, live=[
    location("loc-declared", "Instance edit") if row == declared else row
    for row in snapshot["live"]
]))
assert declared_edit["changes"]["locations[id=loc-declared]"]["kind"] == "live-only"
permuted = {key: value[::-1] if isinstance(value, list) else value
            for key, value in reversed(tuple(snapshot.items()))}
assert plan(permuted)[0] == out

_, first = plan(dict(snapshot, base=None))
assert {change["kind"] for change in first["changes"].values()} == {"ambiguous"}
assert first["excluded_baseline_ids"] == ["loc-platform", "loc-removed"]
_, empty = plan(dict(snapshot, base=[], repo=[], live=[]))
assert empty == {"changes": {}, "excluded_baseline_ids": []}
_, known_empty_base = plan(dict(snapshot, base=[], repo=[], live=[example]))
assert known_empty_base["changes"]["locations[id=loc-example]"]["kind"] == "live-only"

for key in snapshot:
    unread = invoke({name: value for name, value in snapshot.items() if name != key})
    assert unread.returncode != 0 and unread.stdout == "" and unread.stderr, unread
for invalid in (dict(snapshot, live=None), dict(snapshot, base=[removed, removed]),
                dict(snapshot, example_inventory={"locations": []})):
    refused = invoke(invalid)
    assert refused.returncode != 0 and refused.stdout == "" and refused.stderr, refused
"#;
    let scratch = scratch_dir("tenant-location-plan");
    let out = Command::new("python3")
        .arg("-I")
        .args(["-c", python])
        .arg(repo_root().join("infra/forge/tenant-rows.py"))
        .arg(scratch)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn materialized_location_export_keeps_repo_rows_when_live_cannot_replace_them() {
    let python = r#"
import json
import pathlib
import subprocess
import sys

script, scratch = sys.argv[1:]
fixture = pathlib.Path(scratch) / "locations.json"

def location(ident, name):
    return {"id": ident, "name": name}

repo_only = location("loc-repo", "Repository edit\n")
conflict = location("loc-conflict", "Repository edit")
missing_live = location("loc-missing", "Published")
live_edit = location("loc-live", "Instance edit")
example = location("loc-example", "Example")
platform = location("loc-platform", "Platform")
edited_platform = location("loc-edited-platform", "Instance edit")
snapshot = {
    "base": [location("loc-repo", "Published"), location("loc-conflict", "Published"),
             missing_live, location("loc-live", "Published")],
    "repo": [repo_only, conflict, missing_live, location("loc-live", "Published")],
    "live": [location("loc-repo", "Published"), location("loc-conflict", "Instance edit"),
             live_edit, platform, example, edited_platform],
    "seeded": [platform, example, location("loc-edited-platform", "Platform")],
    "example_inventory": {"locations": ["loc-example"]},
}

def invoke(inputs):
    fixture.write_text(json.dumps(inputs), encoding="utf-8")
    return subprocess.run([sys.executable, "-I", script, "materialize-locations", fixture],
                          capture_output=True, text=True)

result = invoke(snapshot)
assert result.returncode == 0, result.stderr
candidate = json.loads(result.stdout)
assert candidate["excluded_baseline_ids"] == ["loc-platform"], candidate
assert candidate["adopted_ids"] == ["loc-edited-platform", "loc-example", "loc-live"], candidate
assert candidate["held_absent_ids"] == ["loc-missing"], candidate
assert candidate["rows"] == [conflict, edited_platform, example, live_edit, missing_live,
                             repo_only], candidate
assert candidate["changes"]["locations[id=loc-conflict]"]["kind"] == "conflict"
assert candidate["changes"]["locations[id=loc-repo]"]["kind"] == "repo-only"
assert invoke({key: value[::-1] if isinstance(value, list) else value
               for key, value in snapshot.items()}).stdout == result.stdout

first = invoke(dict(snapshot, base=None))
assert first.returncode == 0, first.stderr
candidate = json.loads(first.stdout)
assert candidate["adopted_ids"] == [] and candidate["held_absent_ids"] == [], candidate
assert candidate["rows"] == sorted(snapshot["repo"], key=lambda row: row["id"]), candidate
assert all(change["kind"] == "ambiguous" for change in candidate["changes"].values())

for invalid in (dict(snapshot, live=None), dict(snapshot, repo=[repo_only, repo_only]),
                {key: value for key, value in snapshot.items() if key != "base"}):
    refused = invoke(invalid)
    assert refused.returncode == 2 and refused.stdout == "" and refused.stderr, refused

mixed_identity = [dict(row, subject_kind="location") if row["id"] == "loc-conflict"
                  else row for row in snapshot["live"]]
refused = invoke(dict(snapshot, live=mixed_identity))
assert refused.returncode == 2 and refused.stdout == "" and "subject_kind" in refused.stderr, refused

unstable_identity = [dict(row, id="loc-live\n") if row["id"] == "loc-live"
                     else row for row in snapshot["live"]]
refused = invoke(dict(snapshot, live=unstable_identity))
assert refused.returncode == 2 and refused.stdout == "" and "newline" in refused.stderr, refused
"#;
    let scratch = scratch_dir("materialize-tenant-locations");
    let out = Command::new("python3")
        .arg("-I")
        .args(["-c", python])
        .arg(repo_root().join("infra/forge/tenant-rows.py"))
        .arg(scratch)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// One normaliser (design 77e36e73 decision 4): a row the publish plan
/// calls the same is the same here — layout, key order and an undeclared
/// live default are not a difference — and a declared value, an
/// undeclared live row and a declared row the instance lacks are.
#[test]
fn the_export_judges_rows_with_the_publish_plans_normaliser() {
    let file = "seeds/workflows.toml";
    let tree = "[[workflow]]\nkind = 'visit'\n[[workflow.steps]]\nkind = 'task'\nlabel = 'Visit'\n";
    let defaults = "[[workflow]]\nkind = \"visit\"\n\n[[workflow.steps]]\nexecutor_provenance = \"advisory\"\nkind = \"task\"\nlabel = \"Visit\"\n";
    let (code, out, err) = rows(&[(file, tree)], &[(file, defaults)], file);
    assert_eq!(code, 0, "{err}");
    assert!(out.is_empty(), "an undeclared live default exported: {out}");

    // A declared value that differs is a difference — held, with no
    // publish base to say whether the repo or the instance moved it.
    let changed = defaults.replace("Visit", "Visit the site");
    let (code, out, err) = rows(&[(file, tree)], &[(file, &changed)], file);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        out,
        "held\tseeds/workflows.toml\t1 declared row(s) differ live (workflow[kind=visit]) — no publish base is recorded (design 77e36e73 car a), so the repo's edit cannot be told from the instance's, and the repo row is kept; not exported\n"
    );

    // A file only the instance has is a difference — held, because its
    // rows may be the platform's.
    let tax = "seeds/tax.toml";
    let (code, out, err) = rows(&[], &[(tax, "[[tax_kind]]\ncode = 'vat'\n")], tax);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        out,
        "held\tseeds/tax.toml\t1 live row(s) the tree does not declare (tax_kind[code=vat]) — the platform-baseline filter (car b) is not built, so a platform default cannot be told from a tenant row; not exported\n"
    );

    // A declared row the instance lacks holds the whole file back.
    let loc = "seeds/locations.toml";
    let (code, out, err) = rows(
        &[(loc, "[[location]]\nid = 'a'\n[[location]]\nid = 'b'\n")],
        &[(loc, "[[location]]\nid = 'a'\n[[location]]\nid = 'c'\n")],
        loc,
    );
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("held\tseeds/locations.toml\tdeclares 1 row(s) the instance does not hold (location[id=b])"), "{out}");
    assert!(
        out.contains("1 live row(s) the tree does not declare (location[id=c])"),
        "{out}"
    );

    // A file the export has no read of is never judged.
    let (code, out, err) = rows(
        &[(loc, "[[location]]\nid = 'a'\n")],
        &[(loc, "[[location]]\nid = 'z'\n")],
        "seeds/agents.toml",
    );
    assert_eq!(code, 0, "{err}");
    assert!(out.is_empty(), "{out}");
}

/// Review ab386e53, at the judge: no row the decided rules cannot yet
/// place is ever adopted. An undeclared live row may be a platform
/// default (Q1's filter is car b), and a declared row that differs may be
/// the repo's edit (Q2's base is car a), so either holds its file.
#[test]
fn the_judge_adopts_no_row_it_cannot_place_without_the_base_and_filter() {
    let loc = "seeds/locations.toml";
    let tree = "[[location]]\nid = 'loc-algedonic-hq'\n";
    let live = "[[location]]\nid = 'loc-algedonic-hq'\n[[location]]\nid = 'loc-hq'\n[[location]]\nid = 'loc-field-default'\n";
    let (code, out, err) = rows(&[(loc, tree)], &[(loc, live)], loc);
    assert_eq!(code, 0, "{err}");
    assert!(!out.contains("adopt\t"), "{out}");
    assert!(
        out.starts_with("held\tseeds/locations.toml\t") && out.contains("location[id=loc-hq]"),
        "{out}"
    );
    let agents = "seeds/agents.toml";
    let (code, out, err) = rows(
        &[(agents, "[[agent]]\nid = 'a'\nrole = 'reviewer'\n")],
        &[(agents, "[[agent]]\nid = 'a'\nrole = 'builder'\n")],
        agents,
    );
    assert_eq!(code, 0, "{err}");
    assert!(
        out.starts_with("held\tseeds/agents.toml\t") && out.contains("publish base"),
        "{out}"
    );
}

/// Classes declared in TOML are compared with the JSON the export
/// renders, and never adopted: the branch would carry two class files.
#[test]
fn toml_classes_that_differ_are_held_back_not_doubled() {
    let (code, out, err) = rows(
        &[(
            "seeds/classes.toml",
            "[[class]]\nsubject_kind = 'employee'\ncode = 'engineer'\ndisplay_name = 'Tree'\n",
        )],
        &[(
            "seeds/classes.json",
            r#"[{"subject_kind":"employee","code":"engineer","display_name":"Live"}]"#,
        )],
        "seeds/classes.json",
    );
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("held\tseeds/classes.toml\t"), "{out}");
    assert!(out.contains("seeds/classes.json"), "{out}");
}

/// A bounded record (builder rule 21.1): a file with many differing
/// rows names twenty and counts the rest.
#[test]
fn a_file_with_many_differing_rows_names_twenty_and_counts_the_rest() {
    let loc = "seeds/locations.toml";
    let live: String = (0..45)
        .map(|i| format!("[[location]]\nid = 'l{i:02}'\n"))
        .collect();
    let (code, out, err) = rows(&[], &[(loc, &live)], loc);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.contains("45 live row(s) the tree does not declare (location[id=l00]"),
        "{out}"
    );
    assert!(out.contains("and 25 more"), "{out}");
    assert!(!out.contains("l44"), "{out}");
}
