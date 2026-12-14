//! `infra/gate.sh`'s disk floor refuses a run when `df` does not answer
//! for EVERY volume the run writes, and the receipt names the volume its
//! `free_gb` was measured on. Run, not read: a synthetic tree and a fake
//! `df` that answers per path the way GNU df does.
//!
//! THE DEFECT (backlog 8a08c00d, found by reviewer run 4030293f of car
//! 8997bf7b, 2026-10-19). Once the floor judged several volumes (backlog
//! 878e5a0f) it handed df every path at once, sent df's stderr to
//! /dev/null, and refused only when NO row came back. GNU df answers one
//! row per path it can read and, for one it cannot, prints the complaint
//! on stderr and no row — measured on the dev pod 2026-10-21:
//! `df -Pk /tmp /tmp /nonexistent-x /work` printed three rows for four
//! paths and exited 1. So with 900 GB on the target and "Permission
//! denied" on TMPDIR at a 12 GB floor, `--lint` passed the floor on the
//! one row that answered and labelled it with every writer, claiming a
//! volume was measured that was not. Before that car any df failure
//! refused.
//!
//! And the receipt's `free_gb` became the lowest free space across the
//! volumes, with nothing naming which — on the gate pod the smaller of
//! /gate-target and the node's /tmp.
//!
//! The fake below decides its answer from the PATH it is handed, so the
//! floor is judged on what it asked for, path by path.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const FLOOR_GB: &str = "12";

struct Fixture {
    dir: PathBuf,
    /// df cannot read anything under here: stderr, no row, exit 1.
    denied: PathBuf,
    /// Readable on df's first call, denied on every later one — a
    /// volume that goes away mid-run.
    later: PathBuf,
    /// 900 GB on df's first call, 1 GB on every later one.
    shrinks: PathBuf,
    /// 50 GB, always: `/roomy`.
    roomy: PathBuf,
}

impl Fixture {
    fn new(tag: &str) -> Fixture {
        let dir = boss_testing::scratch_dir(&format!("disk-floor-unanswered-{tag}"));
        let dir = dir.canonicalize().expect("a scratch dir canonicalizes");
        let denied = dir.join("denied");
        let later = dir.join("later");
        let shrinks = dir.join("shrinks");
        let roomy = dir.join("roomy");
        for d in [&denied, &later, &shrinks, &roomy] {
            boss_testing::create_dir(&d.join("tmp"));
        }
        let calls = dir.join("df-calls");
        // One row per path argument, in order, and for a path it cannot
        // read the complaint on stderr, no row, and exit 1 — GNU df's own
        // shape. The call count is per CALL, not per row, so "later"
        // models one poll seeing the volume and the next one not. The
        // stub resolves the path through the kernel (`cd -P`), never
        // GNU's `realpath -m`, which a runner's coreutils need not carry
        // (backlog 9b74c84b). A path this account cannot stat gets df's
        // own answer for it — the complaint and no row — as GNU df, which
        // stats every path it is handed, gives (backlog e9599816).
        boss_testing::write_exec(
            &dir.join("df"),
            &format!(
                "#!/usr/bin/env bash\n\
                 n=$(cat '{calls}' 2>/dev/null || echo 0)\n\
                 echo $((n+1)) > '{calls}'\n\
                 echo 'Filesystem 1024-blocks Used Available Capacity Mounted on'\n\
                 rc=0\n\
                 for a in \"$@\"; do\n\
                 if [ ! -e \"$a\" ]; then echo \"df: $a: Permission denied\" >&2; rc=1; continue; fi\n\
                 p=$(CDPATH='' cd -P -- \"$a\" 2>/dev/null && pwd -P) || p=$a\n\
                 case \"$p/\" in\n\
                 '{denied}'/*) echo \"df: $a: Permission denied\" >&2; rc=1 ;;\n\
                 '{later}'/*) if [ \"$n\" -lt 1 ]; then echo '/dev/later 1 1 943718400 1% /later'; \
                 else echo \"df: $a: Permission denied\" >&2; rc=1; fi ;;\n\
                 '{shrinks}'/*) if [ \"$n\" -lt 1 ]; then echo '/dev/shrinks 1 1 943718400 1% /shrinks'; \
                 else echo '/dev/shrinks 1 1 1048576 99% /shrinks'; fi ;;\n\
                 *) echo '/dev/roomy 1 1 52428800 50% /roomy' ;;\n\
                 esac\n\
                 done\n\
                 exit $rc\n",
                calls = calls.display(),
                denied = denied.display(),
                later = later.display(),
                shrinks = shrinks.display(),
            ),
        );
        Fixture {
            dir,
            denied,
            later,
            shrinks,
            roomy,
        }
    }

    /// A one-commit repository holding this tree's gate.sh and the one
    /// lint the roster refuses to run without.
    fn tree(&self) -> PathBuf {
        let tree = self.roomy.join("checkout");
        boss_testing::create_dir(&tree.join("infra/lint/lib"));
        boss_testing::copy_gate_sh(&tree);
        boss_testing::write_file(
            &tree.join("infra/lint/workspace-declares-what-it-runs.sh"),
            "#!/usr/bin/env bash\nexit 0\n",
        );
        git(&tree, &["init", "-q", "-b", "main"]);
        git(&tree, &["add", "."]);
        git(
            &tree,
            &[
                "-c",
                "user.email=disk-floor@test",
                "-c",
                "user.name=disk-floor",
                "commit",
                "-q",
                "-m",
                "the gate under test",
            ],
        );
        tree
    }

    fn receipt(&self) -> PathBuf {
        self.dir.join("receipt.json")
    }

    /// `gate.sh --lint` — the mode that writes two volumes, TMPDIR and
    /// the cargo target — with each placed where the case needs it.
    fn lint(&self, tmp: &Path, target: &Path) -> Output {
        let tree = self.tree();
        Command::new("bash")
            .arg(tree.join("infra/gate.sh"))
            .arg("--lint")
            .current_dir(&tree)
            .env("BOSS_GATE_DF_CMD", self.dir.join("df"))
            .env("BOSS_GATE_MIN_FREE_GB", FLOOR_GB)
            .env("BOSS_GATE_RECEIPT", self.receipt())
            .env("BOSS_GATE_TRUNK", "HEAD")
            .env("GIT_CEILING_DIRECTORIES", "")
            .env("TMPDIR", tmp)
            .env("CARGO_TARGET_DIR", target)
            .env_remove("CARGO_BUILD_JOBS")
            .env_remove("WT_JOBS")
            .output()
            .unwrap_or_else(|e| panic!("run gate.sh --lint in {}: {e}", tree.display()))
    }

    fn read_receipt(&self, t: &str) -> serde_json::Value {
        let body = std::fs::read_to_string(self.receipt())
            .unwrap_or_else(|e| panic!("a mid-run refusal writes a receipt ({e}):\n{t}"));
        serde_json::from_str(&body)
            .unwrap_or_else(|e| panic!("the receipt must be JSON ({e}): {body}\n{t}"))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|e| panic!("git {args:?} in {}: {e}", dir.display()));
    assert!(
        out.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn keyed_unanswered_reader_preserves_the_actual_target_and_writer() {
    let f = Fixture::new("keyed-target-reader");
    let source = std::fs::read_to_string(boss_testing::repo_root().join("infra/gate.sh")).unwrap();
    let mut script = String::from("set -euo pipefail\nQUICK=0\nLINT=1\n");
    for name in [
        "gate_floor_volumes",
        "gate_existing_path",
        "gate_unanswered_volumes",
    ] {
        let start = source.find(&format!("{name}() {{\n")).unwrap();
        let end = source[start..].find("\n}\n").unwrap() + start + 3;
        script.push_str(&source[start..end]);
    }
    script.push_str("gate_unanswered_volumes\n");
    let target = f.denied.join("target");
    let out = Command::new("bash")
        .arg("-c")
        .arg(script)
        .env("TMPDIR", f.roomy.join("tmp"))
        .env("CARGO_TARGET_DIR", &target)
        .env("BOSS_GATE_DF_CMD", f.dir.join("df"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!("{}\tthe cargo target\n", target.display()),
        "the keyed roster must hand df the actual path and conserve the writer: {}",
        text(&out)
    );
}

#[test]
fn keyed_unmeasured_fallback_preserves_every_actual_path_and_writer() {
    let f = Fixture::new("keyed-fallback");
    let source = std::fs::read_to_string(boss_testing::repo_root().join("infra/gate.sh")).unwrap();
    let mut script = String::from("set -euo pipefail\nQUICK=0\nLINT=1\nGITHUB_ACTIONS=false\n");
    for name in [
        "gate_floor_volumes",
        "gate_existing_path",
        "gate_unanswered_volumes",
        "gh_escape_data",
        "gh_annotate_refusal",
        "gate_refuse_unmeasured",
    ] {
        let start = source.find(&format!("{name}() {{")).unwrap();
        let end = source[start..].find("\n}\n").unwrap() + start + 3;
        script.push_str(&source[start..end]);
    }
    script.push_str("gate_refuse_unmeasured 'to start'\n");
    let tmp = f.roomy.join("tmp");
    let target = f.roomy.join("target");
    let out = Command::new("bash")
        .arg("-c")
        .arg(script)
        .env("TMPDIR", &tmp)
        .env("CARGO_TARGET_DIR", &target)
        .env("BOSS_GATE_DF_CMD", f.dir.join("df"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    let t = text(&out);
    assert!(
        t.contains(&format!(
            "{} — the lint roster's scratch (TMPDIR)",
            tmp.display()
        )),
        "{t}"
    );
    assert!(
        t.contains(&format!("{} — the cargo target", target.display())),
        "{t}"
    );
    assert!(
        !t.lines().any(|line| line.trim_start().starts_with("tmp — ")
            || line.trim_start().starts_with("target — ")),
        "keys are not paths: {t}"
    );
}

/// The reviewer's own case: the target answers well over the floor and
/// TMPDIR answers "Permission denied". The floor has not measured
/// TMPDIR, so it refuses — and names the path it could not read and
/// what writes there.
#[test]
fn one_failed_df_row_refuses_the_floor_and_names_the_path() {
    let f = Fixture::new("tmp-denied");
    let tmp = f.denied.join("tmp");
    let out = f.lint(&tmp, &f.roomy.join("target"));
    let t = text(&out);
    assert_eq!(
        out.status.code(),
        Some(2),
        "a volume df did not answer for is a refusal (exit 2), not a pass on the volumes \
         that did answer (backlog 8a08c00d):\n{t}"
    );
    assert!(
        !t.contains("pre-flight: not run here"),
        "the run must not start on a floor it never measured:\n{t}"
    );
    let named = t
        .lines()
        .any(|l| l.contains(&tmp.display().to_string()) && l.contains("TMPDIR"));
    assert!(
        named,
        "the refusal names the path df did not answer for, and what writes there:\n{t}"
    );
    assert!(
        t.contains("Permission denied"),
        "df's own complaint reaches the log — it is the only copy of WHY:\n{t}"
    );
}

/// The receipt names the volume its `free_gb` was read on, and carries
/// every volume measured, so the number is not a minimum over volumes
/// nobody can tell apart.
#[test]
fn the_receipt_names_the_volume_free_gb_measured() {
    let f = Fixture::new("receipt-volume");
    let target = f.shrinks.join("target");
    let out = f.lint(&f.roomy.join("tmp"), &target);
    let t = text(&out);
    assert_eq!(
        out.status.code(),
        Some(2),
        "the target's volume shrank to 1 GB after startup, so the run refuses to continue:\n{t}"
    );
    assert!(t.contains("Refusing to continue"), "{t}");
    let r = f.read_receipt(&t);
    assert_eq!(r["verdict"], "refused", "{r}");
    assert_eq!(r["free_gb"], 1, "free_gb is the binding volume's: {r}");
    assert_eq!(
        r["free_gb_on"], "/shrinks",
        "the receipt names the volume free_gb was measured on: {r}"
    );
    let volumes = r["free_volumes"]
        .as_array()
        .unwrap_or_else(|| panic!("the receipt carries every volume measured: {r}"));
    let on = |mount: &str| {
        volumes
            .iter()
            .find(|v| v["mount"] == mount)
            .unwrap_or_else(|| panic!("no {mount} in free_volumes: {r}"))
    };
    assert_eq!(on("/roomy")["free_gb"], 50, "{r}");
    assert!(
        on("/roomy")["writes"]
            .as_str()
            .is_some_and(|w| w.contains("TMPDIR")),
        "each volume says what writes there: {r}"
    );
    assert_eq!(on("/shrinks")["free_gb"], 1, "{r}");
    assert!(
        on("/shrinks")["writes"].as_str().is_some_and(
            |w| w.contains("cargo target") && w.contains(&target.display().to_string())
        ),
        "each volume says what writes there: {r}"
    );
}

/// The same hole one poll later: TMPDIR answered at startup and stops
/// answering mid-run. The run refuses to continue, and the receipt it
/// leaves says so — a refusal, naming the path — and stays JSON, with
/// `free_gb` null rather than a number nobody measured.
#[test]
fn a_volume_that_stops_answering_mid_run_refuses_with_a_receipt() {
    let f = Fixture::new("tmp-later");
    let tmp = f.later.join("tmp");
    let out = f.lint(&tmp, &f.roomy.join("target"));
    let t = text(&out);
    assert_eq!(
        out.status.code(),
        Some(2),
        "a volume df stopped answering for mid-run is a refusal:\n{t}"
    );
    let r = f.read_receipt(&t);
    assert_eq!(r["verdict"], "refused", "{r}");
    assert!(
        r["refused_because"]
            .as_str()
            .is_some_and(|w| w.contains(&tmp.display().to_string())),
        "the refusal names the path df did not answer for: {r}"
    );
    assert!(
        r["free_gb"].is_null(),
        "free_gb is null when a volume went unmeasured, never a minimum over the rest: {r}"
    );
}

/// A directory under the fixture this account cannot search, holding
/// `tmp`, or None when the account searches it anyway (root): then no
/// path below it is unreadable and there is nothing to model. The gate
/// runs as uid 65534, so its run always models it.
fn sealed(f: &Fixture) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let dir = f.dir.join("sealed");
    boss_testing::create_dir(&dir.join("tmp"));
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    if std::fs::metadata(dir.join("tmp")).is_ok() {
        unseal(&dir);
        eprintln!("this account searches a mode-0 directory (root): not modelled here");
        return None;
    }
    Some(dir)
}

fn unseal(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    // mode-bits-ok: a directory given its search bit back so Drop can remove it; nothing execs it
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).expect("chmod");
}

/// `gate_existing_path` over each path, in order, one line each.
fn existing_paths(paths: &[&Path]) -> Output {
    let source = std::fs::read_to_string(boss_testing::repo_root().join("infra/gate.sh")).unwrap();
    let start = source.find("gate_existing_path() {\n").unwrap();
    let end = source[start..].find("\n}\n").unwrap() + start + 3;
    let mut script = String::from("set -euo pipefail\n");
    script.push_str(&source[start..end]);
    script.push_str("for p in \"$@\"; do gate_existing_path \"$p\"; done\n");
    Command::new("bash")
        .arg("-c")
        .arg(script)
        .arg("gate_existing_path")
        .args(paths)
        .output()
        .unwrap()
}

/// A symbolic link in the readable fixture directory.
fn link(f: &Fixture, name: &str, to: &Path) -> PathBuf {
    let at = f.dir.join(name);
    std::os::unix::fs::symlink(to, &at).expect("symlink");
    at
}

/// The nearest-existing-ancestor walk is for a path that is MISSING —
/// a cold target dir — and only for that (backlog e9599816, found by
/// review 5b87e9e7). `[ -e ]` is false for a path this account may not
/// stat as well, and the walk then handed df the unreadable directory's
/// readable parent, so the floor recorded the parent's volume as the
/// path's. A path below a directory nobody here can search is handed to
/// df as itself; a missing one below a searchable directory still walks.
#[test]
fn an_unreadable_path_is_not_walked_up_as_if_missing() {
    let f = Fixture::new("existing-path-denied");
    let Some(sealed) = sealed(&f) else {
        return;
    };
    let denied = sealed.join("tmp/cargo");
    let cold = f.roomy.join("target/debug");
    let out = existing_paths(&[&denied, &cold]);
    unseal(&sealed);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!("{}\n{}\n", denied.display(), f.roomy.display()),
        "an unreadable path goes to df as itself; a missing one walks to its nearest \
         existing ancestor: {}",
        text(&out)
    );
}

/// A link whose target this account cannot inspect is not a missing path
/// either (review 7ea9fd07 F1): `[ -e ]` follows it and answers false, and
/// the walk then left the link behind for the searchable directory that
/// holds it, on the link's own filesystem. Where the link leads is
/// unknown, so the path goes to df as itself — the link, a path below it,
/// and the link with the trailing slash that makes `[ -L ]` follow it too.
#[test]
fn a_link_to_an_unreadable_target_is_not_walked_past() {
    let f = Fixture::new("existing-path-link-denied");
    let Some(sealed) = sealed(&f) else {
        return;
    };
    let at = link(&f, "link", &sealed.join("tmp"));
    let slashed = PathBuf::from(format!("{}/", at.display()));
    let below = at.join("target/debug");
    let out = existing_paths(&[&at, &slashed, &below]);
    unseal(&sealed);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!(
            "{}\n{}\n{}\n",
            at.display(),
            slashed.display(),
            below.display()
        ),
        "a link this account cannot resolve is never answered by the directory that \
         holds it: {}",
        text(&out)
    );
}

/// The controls beside it, which any account models: a cold path below a
/// link that resolves still walks, to the link and so to its target's
/// volume; a link that resolves to nothing is handed to df, which gives
/// it no row — its target's volume is not the link's, and `mkdir -p`
/// creates nothing through it.
#[test]
fn a_cold_path_below_a_link_that_resolves_still_walks() {
    let f = Fixture::new("existing-path-link-cold");
    let warm = link(&f, "warm", &f.roomy);
    let cold = warm.join("target/debug");
    let dangling = link(&f, "dangling", &f.dir.join("nowhere")).join("target");
    let out = existing_paths(&[&cold, &dangling]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!("{}\n{}\n", warm.display(), dangling.display()),
        "{}",
        text(&out)
    );
}

/// The reviewer's measurement through the floor's own readers: TMPDIR
/// inside a directory the run may not search, named directly and through
/// a link the run can read (review 7ea9fd07 F1). The report holds no
/// measurement (a row short is unmeasured), and the unanswered list
/// names TMPDIR, so the floor refuses by name rather than passing on the
/// parent's volume. Through the readers, not `--lint`: a TMPDIR the run
/// cannot write stops `--lint` at its first mktemp, before the floor.
#[test]
fn a_tmpdir_the_run_cannot_read_is_unmeasured_and_named() {
    let f = Fixture::new("tmp-sealed");
    let Some(sealed) = sealed(&f) else {
        return;
    };
    let source = std::fs::read_to_string(boss_testing::repo_root().join("infra/gate.sh")).unwrap();
    let mut script = String::from("set -euo pipefail\nQUICK=0\nLINT=1\n");
    for name in [
        "gate_floor_volumes",
        "gate_existing_path",
        "gate_free_report",
        "gate_unanswered_volumes",
    ] {
        let start = source.find(&format!("{name}() {{\n")).unwrap();
        let end = source[start..].find("\n}\n").unwrap() + start + 3;
        script.push_str(&source[start..end]);
    }
    script.push_str("echo \"report=[$(gate_free_report)]\"\ngate_unanswered_volumes\n");
    let direct = sealed.join("tmp");
    let linked = link(&f, "link", &direct);
    let runs = [direct, linked].map(|tmp| {
        let out = Command::new("bash")
            .arg("-c")
            .arg(&script)
            .env("TMPDIR", &tmp)
            .env("CARGO_TARGET_DIR", f.roomy.join("target"))
            .env("BOSS_GATE_DF_CMD", f.dir.join("df"))
            .output()
            .unwrap();
        (tmp, out)
    });
    unseal(&sealed);
    for (tmp, out) in runs {
        let t = text(&out);
        assert!(out.status.success(), "{t}");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            format!(
                "report=[]\n{}\tthe lint roster's scratch (TMPDIR)\n",
                tmp.display()
            ),
            "a TMPDIR the run cannot read is unmeasured and named, never measured on the \
             volume of a directory it does not name (backlog e9599816): {t}"
        );
        assert!(
            t.contains("Permission denied"),
            "df's own complaint reaches the log: {t}"
        );
    }
}
