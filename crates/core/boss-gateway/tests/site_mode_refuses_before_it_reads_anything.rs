//! The binary itself, run as the site pod would run it (front door row
//! A2, backlog 53486ae9). `main` decides what the process is before it
//! names a session key, and the gateway CREATES that key when it is
//! absent, so a key file on disk after a refusal is the proof that the
//! decision came too late.
//!
//! The refusals only: whether a clean process may start depends on what
//! the machine running the test mounts, and site_mode.rs's own tests
//! serve the site in process.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn run(args: &[&str], key: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_boss-gateway"))
        .args(args)
        .env_clear()
        .env("BOSS_SESSION_KEY", key)
        .env("BOSS_LISTEN", "127.0.0.1:0")
        .env("BOSS_SITE_LISTEN", "127.0.0.1:0")
        .env("BOSS_SITE_HOST", "www.site.test")
        .env("BOSS_SITE_DIR", "/nonexistent")
        .env("BOSS_SITE_INTAKE_URL", "http://127.0.0.1:1")
        .output()
        .expect("the gateway runs")
}

fn key(case: &str) -> PathBuf {
    boss_testing::scratch_dir(&format!("gateway-site-process-{case}")).join("session.key")
}

#[test]
fn the_site_given_a_session_key_refuses_to_start_and_makes_none() {
    let key = key("held");
    let out = run(&["site"], &key);
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(said.contains("BOSS_SESSION_KEY"), "{said}");
    assert!(
        !said.contains(key.to_str().unwrap()),
        "a value is never printed: {said}"
    );
    assert!(!key.exists(), "the session key was made");
}

#[test]
fn a_misspelt_mode_refuses_and_never_starts_the_gateway() {
    for arg in ["sit", "--site", "Site"] {
        let key = key("misspelt");
        let out = run(&[arg], &key);
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{arg}");
        assert!(said.contains("takes no argument"), "{arg}: {said}");
        assert!(!key.exists(), "{arg}: the gateway's session key was made");
    }
}
