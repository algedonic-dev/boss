//! THE PUBLISHED DOOR READS ITS OWN TRUST AREAS (backlog 05e0bccd).
//!
//! `boss triage --trust-boundary` and `boss mark` read
//! infra/platform/trust-areas.toml from the worktree they run in, else
//! from `BOSS_TREE`, else from the checkout the binary was built from
//! (trust_boundary.rs). An analyst runs them from its scratch run
//! directory, which is no worktree. Measured 2026-11-20 (run a718b1b3):
//! with dev isolation on, every such triage was REFUSED for want of the
//! list, and naming `BOSS_TREE=/work/boss` by hand changed nothing. The
//! shim execs the published door before it exports `BOSS_TREE`; the
//! door rebuilds the environment from its own allowlist, which does not
//! carry it; the published generation shipped no list; and the image
//! CLI's build checkout is not on the pod.
//!
//! So the generation ships the list, and the door names the generation
//! as the tree — SET, never inherited, because a caller choosing which
//! list judges its own trust mark is the hole a trust list exists to
//! close. This test publishes a generation the way the image does
//! (control-artifact.py `pack` over control-files.txt, then `extract`),
//! runs the REAL frontend (control-tools.py) and the REAL CLI from a
//! scratch directory outside any worktree, and reads which list judged
//! the mark. The generation's list names an area no other list names,
//! so an answer from the forged list, or from the checkout this binary
//! was built from, is told apart from the right one.

use std::path::{Path, PathBuf};
use std::process::Command;

const COMMIT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const LIST: &str = "infra/platform/trust-areas.toml";

/// A list of one area, named so no other list can be mistaken for it.
fn a_list_of(area: &str) -> String {
    format!("[[area]]\nname = \"{area}\"\nwhat = \"the fixture's only area\"\n")
}

fn write(path: &Path, body: &str) {
    boss_testing::create_dir(path.parent().expect("a parent"));
    boss_testing::write_file(path, body);
}

fn python(args: &[&std::ffi::OsStr]) {
    let out = Command::new("/usr/bin/python3")
        .arg("-I")
        .args(args)
        .output()
        .expect("run python3");
    assert!(
        out.status.success(),
        "python3 {args:?} failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A published generation of exactly the closure control-files.txt
/// declares, with the real CLI behind its bin/boss. Only the data that
/// points outward is replaced: the system of record answers on no port,
/// the machine-token directory is an empty one of this test's own, and
/// the list is the fixture's — so nothing here can reach the estate.
fn a_published_generation(root: &Path) -> PathBuf {
    let repo = boss_testing::repo_root();
    let source = root.join("source");
    let roster = std::fs::read_to_string(repo.join("infra/dev/control-files.txt"))
        .expect("read the published closure");
    for line in roster
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        let to = source.join(line);
        boss_testing::create_dir(to.parent().expect("a parent"));
        std::fs::copy(repo.join(line), &to).unwrap_or_else(|e| panic!("copy {line}: {e}"));
    }
    let tokens = root.join("no-token");
    boss_testing::create_dir(&tokens);
    for (name, body) in [
        (
            "infra/dev/machine-token-dir".to_string(),
            format!("{}\n", tokens.display()),
        ),
        ("infra/dev/sor-url".into(), "http://127.0.0.1:9\n".into()),
        (
            "infra/dev/sor-read-url".into(),
            "http://127.0.0.1:9\n".into(),
        ),
        (LIST.into(), a_list_of("published-area")),
    ] {
        write(&source.join(name), &body);
    }

    // bin/boss runs the real CLI, and only on the fixture's own token
    // directory — the one the door hands on from machine-token-dir above —
    // so this test can never put the mounted estate token in front of a
    // CLI (backlog 2ee29275).
    let binaries = root.join("binaries");
    boss_testing::create_dir(&binaries);
    boss_testing::write_exec(
        &binaries.join("boss"),
        &format!(
            "#!/bin/sh\n[ \"${var}\" = '{tokens}' ] || {{ echo \"the door handed the CLI \
             {var}=${var}, not the fixture's\" >&2; exit 99; }}\nexec '{bin}' \"$@\"\n",
            bin = env!("CARGO_BIN_EXE_boss"),
            var = boss_core::machine_token::TOKEN_DIR_ENV,
            tokens = tokens.display(),
        ),
    );
    boss_testing::write_exec(&binaries.join("kubectl"), "#!/bin/sh\nexit 0\n");

    let artifact = source.join("infra/dev/control-artifact.py");
    let archive = root.join("dev-control.tar");
    python(&[
        artifact.as_os_str(),
        "pack".as_ref(),
        source.as_os_str(),
        binaries.as_os_str(),
        archive.as_os_str(),
        COMMIT.as_ref(),
    ]);
    let generation = root.join("generations").join(COMMIT);
    python(&[
        artifact.as_os_str(),
        "extract".as_ref(),
        archive.as_os_str(),
        generation.as_os_str(),
        COMMIT.as_ref(),
    ]);
    generation
}

/// `boss triage --trust-boundary <area>` through the published door,
/// from `cwd`, with `BOSS_TREE` as the caller sets it. The area is
/// judged against the list before anything is read or written
/// (steps.rs), and the packet is the nil id, so this writes nothing.
fn triage_through_the_door(
    generation: &Path,
    cwd: &Path,
    area: &str,
    tree: Option<&Path>,
) -> (i32, String) {
    let mut cmd = Command::new("/usr/bin/python3");
    cmd.arg("-I")
        .arg(generation.join("infra/dev/control-tools.py"))
        .args([
            "boss",
            "triage",
            "00000000-0000-0000-0000-000000000000",
            "build",
            "--evidence",
            "probe",
            "--trust-boundary",
            area,
            "--trust-reason",
            "probe",
        ])
        .current_dir(cwd)
        .env_clear()
        .env("PATH", "/usr/bin:/bin");
    if let Some(tree) = tree {
        cmd.env("BOSS_TREE", tree);
    }
    let out = cmd.output().expect("run the published door");
    (
        out.status.code().unwrap_or(-1),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

#[test]
fn a_scratch_cwd_reads_the_list_its_published_generation_ships() {
    let root = boss_testing::scratch_dir("published-door-trust-areas");
    let generation = a_published_generation(&root);
    let scratch = root.join("scratch");
    boss_testing::create_dir(&scratch);
    let judged = format!("not an area {LIST} lists — one of [published-area]");

    // THE PACKET'S CASE: a scratch run directory, nothing named.
    let (rc, out) = triage_through_the_door(&generation, &scratch, "no-such-area", None);
    assert_ne!(rc, 0, "an area no list holds is refused: {out}");
    assert!(
        out.contains(&judged),
        "from a scratch cwd the door must judge the mark against the list its own \
         generation ships, not refuse for want of one nor read the build's checkout: {out}"
    );

    // NEGATIVE CONTROL: the caller names a tree holding a forged list in
    // which the area it wants IS listed. The door must not hand it on —
    // the generation's list still judges, and refuses the forged area.
    let forged = root.join("forged");
    write(&forged.join(LIST), &a_list_of("forged-area"));
    let (rc, out) = triage_through_the_door(&generation, &scratch, "forged-area", Some(&forged));
    assert_ne!(
        rc, 0,
        "a caller's BOSS_TREE must not choose the list that judges its own mark: {out}"
    );
    assert!(
        out.contains(&format!(
            "--trust-boundary forged-area: not an area {LIST} lists — one of [published-area]"
        )),
        "the forged list must not be read; the generation's must: {out}"
    );
}
