use std::{fs, process::Command};

const KIND: &str = "protocol-experiment";
const OWNER: &str = "4c5ddf6c-b8ed-4776-98d9-2f99553317c5";

fn check_authored(workflow: &str) -> std::process::Output {
    let scratch = boss_testing::scratch_dir("workflow-check-authored");
    let token_dir = scratch.join("fixture-token");
    let platform = scratch.join("platform");
    let workflows = platform.join("workflows");
    let stations = platform.join("stations");
    fs::create_dir(&token_dir).unwrap();
    fs::create_dir_all(&workflows).unwrap();
    fs::create_dir_all(&stations).unwrap();
    fs::write(workflows.join(format!("{KIND}.toml")), workflow).unwrap();
    for row in fs::read_dir(platform_source().join("stations")).unwrap() {
        let row = row.unwrap();
        if row.path().extension().is_some_and(|ext| ext == "toml") {
            fs::copy(row.path(), stations.join(row.file_name())).unwrap();
        }
    }

    Command::new(env!("CARGO_BIN_EXE_boss"))
        .env_clear()
        .env("HOME", &scratch)
        .env(boss_core::machine_token::TOKEN_DIR_ENV, token_dir)
        .env("BOSS_JOBS_URL", "http://127.0.0.1:1")
        .env("BOSS_SOR_ENV", scratch.join("absent-sor.env"))
        .current_dir(&scratch)
        .args(["workflow", "check-authored", KIND])
        .arg(&platform)
        .output()
        .unwrap()
}

fn platform_source() -> std::path::PathBuf {
    boss_testing::repo_root().join("infra/platform")
}

fn source_row() -> String {
    fs::read_to_string(
        platform_source()
            .join("workflows")
            .join(format!("{KIND}.toml")),
    )
    .unwrap()
}

#[test]
fn checks_authored_workflow_with_the_candidate_station_rows_offline() {
    let output = check_authored(&source_row());
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .contains("protocol-experiment passed authored workflow validation"),
        "{output:?}",
    );
}

#[test]
fn refuses_a_workflow_whose_owner_is_absent_from_the_candidate_tree() {
    let row = source_row().replace(OWNER, "00000000-0000-4000-8000-000000000089");
    let output = check_authored(&row);
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(KIND) && stderr.contains("owner"),
        "{stderr}"
    );
}

#[test]
fn refuses_a_row_whose_kind_disagrees_with_its_filename() {
    let row = source_row().replace(
        r#"kind = "protocol-experiment""#,
        r#"kind = "another-protocol""#,
    );
    let output = check_authored(&row);
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(KIND) && stderr.contains("another-protocol"),
        "{stderr}"
    );
}

/// Each half of the check has a row only it refuses, so neither can be
/// switched off unseen: the publish door cannot know whether a hand-off's
/// protocol exists, and the bundle's placement reads no audience.
#[test]
fn each_half_refuses_a_row_the_other_would_pass() {
    let at = r#"metadata_defaults = { at = "cc856b32-3667-4e70-b6cd-667f6fe89007" }"#;
    let role = r#"authority_role = "platform-admin""#;
    for (from, to, half, names) in [
        (
            at,
            r#"metadata_defaults = { fulfilled_by = "no-such-protocol" }"#,
            "authored workflow placement failed",
            "no-such-protocol",
        ),
        (
            role,
            r#"audience = { station = "no-such-station" }"#,
            "authored workflow viability failed",
            "no-such-station",
        ),
    ] {
        // At the start of a line: the row's prose names the key too.
        let (source, from) = (source_row(), format!("\n{from}"));
        assert!(source.contains(&from), "{from}");
        let output = check_authored(&source.replacen(&from, &format!("\n{to}"), 1));
        assert!(!output.status.success(), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(half) && stderr.contains(names), "{stderr}");
    }
}
