use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn check(dir: &Path, scratch: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_boss"))
        .arg("ops-check-authored")
        .arg(dir)
        .env_clear()
        .env("HOME", scratch)
        .env(boss_core::machine_token::TOKEN_DIR_ENV, scratch)
        .env("BOSS_JOBS_URL", "http://127.0.0.1:1")
        .env("BOSS_SOR_ENV", scratch.join("absent-sor.env"))
        .output()
        .expect("run the offline check")
}

#[test]
fn checks_the_authored_roster_without_filing_or_running_anything() {
    let scratch = boss_testing::scratch_dir("ops-check-authored-candidate");
    let verbs = scratch.join("verbs");
    fs::create_dir(&verbs).unwrap();
    fs::write(verbs.join("README.md"), "not a verb").unwrap();
    fs::write(
        verbs.join("sample-read.json"),
        r#"{"hosts":["forge"],"argv":["unused"],"params":[{"name":"unit"}]}"#,
    )
    .unwrap();
    let answer = check(&verbs, &scratch);
    assert!(answer.status.success(), "{answer:?}");
    assert_eq!(
        String::from_utf8_lossy(&answer.stdout),
        "Checked 1 authored ops verb(s)\n"
    );
}

#[test]
fn refuses_a_roster_that_cannot_be_checked() {
    let scratch = boss_testing::scratch_dir("ops-check-authored-missing");
    let verbs = scratch.join("verbs");
    let answer = check(&verbs, &scratch);
    assert!(!answer.status.success(), "{answer:?}");
    assert!(String::from_utf8_lossy(&answer.stderr).contains("verb directory"));

    fs::create_dir(&verbs).unwrap();
    let answer = check(&verbs, &scratch);
    assert!(!answer.status.success(), "{answer:?}");
    assert!(String::from_utf8_lossy(&answer.stderr).contains("no verb (*.json)"));
}

#[test]
fn refuses_malformed_data_and_names_the_file() {
    let scratch = boss_testing::scratch_dir("ops-check-authored-malformed");
    let verbs = scratch.join("verbs");
    fs::create_dir(&verbs).unwrap();
    let verb = verbs.join("sample-read.json");
    for invalid in ["{", r#"{"verbs":{}}"#, "{}"] {
        fs::write(&verb, invalid).unwrap();
        let answer = check(&verbs, &scratch);
        assert!(!answer.status.success(), "{answer:?}");
        assert!(
            String::from_utf8_lossy(&answer.stderr).contains("sample-read.json"),
            "{answer:?}"
        );
    }
}

#[test]
fn applies_the_existing_filing_checks_to_candidate_bytes() {
    let scratch = boss_testing::scratch_dir("ops-check-authored-filing");
    let verbs = scratch.join("verbs");
    fs::create_dir(&verbs).unwrap();
    fs::write(
        verbs.join("sample-write.json"),
        r#"{"hosts":["forge"],"argv":["unused"],"params":[],"requires_approval":true}"#,
    )
    .unwrap();
    let answer = check(&verbs, &scratch);
    assert!(!answer.status.success(), "{answer:?}");
    assert!(
        String::from_utf8_lossy(&answer.stderr).contains("names no plan_verb"),
        "{answer:?}"
    );
}

#[test]
fn checks_the_checkout_roster_and_counts_every_authored_verb() {
    let scratch = boss_testing::scratch_dir("ops-check-authored-checkout");
    let verbs = boss_testing::repo_root().join("infra/ops/verbs");
    let expected = fs::read_dir(&verbs)
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|ext| ext == "json")
        })
        .count();
    assert!(expected > 0);
    let answer = check(&verbs, &scratch);
    assert!(answer.status.success(), "{answer:?}");
    assert_eq!(
        String::from_utf8_lossy(&answer.stdout),
        format!("Checked {expected} authored ops verb(s)\n")
    );
}
