use serde_json::{Value, json};

const CALL: &str = "call_zAWnX5kBA1bfzOlhUgdi36cU";
const NATIVE: &str = include_str!("fixtures/native-roster.jsonl");

async fn inspect(text: &str) -> std::process::Output {
    let root = tempfile::tempdir().unwrap();
    let input = root.path().join("receipt.jsonl");
    std::fs::write(&input, text).unwrap();
    tokio::process::Command::new(env!("CARGO_BIN_EXE_boss"))
        .args(["roster", "inspect", "--call-id", CALL, "--transcript"])
        .arg(input)
        .env(
            boss_core::machine_token::TOKEN_DIR_ENV,
            root.path().join("machine-token"),
        )
        .env("BOSS_ACTOR", "agent-codex")
        .kill_on_drop(true)
        .output()
        .await
        .unwrap()
}

fn rows() -> Vec<Value> {
    NATIVE
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect()
}
fn encode(rows: &[Value]) -> String {
    rows.iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

#[tokio::test]
async fn copied_native_pair_retains_provenance_and_unavailable_facts() {
    let output = inspect(NATIVE).await;
    assert!(output.status.success(), "{:?}", output);
    let receipt: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(receipt["source"], "codex.collaboration.list_agents");
    assert_eq!(receipt["namespace"], "01a0f9e6-4d1c-7c81-859d-5033e0b4418a");
    assert_eq!(receipt["call_id"], CALL);
    assert_eq!(receipt["complete"], true);
    assert_eq!(receipt["rows"].as_array().unwrap().len(), 4);
    assert_eq!(receipt["native_receipt"]["call"], rows()[1]);
    assert_eq!(receipt["native_receipt"]["response"], rows()[2]);
    assert!(
        receipt["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["current_task"].is_null()
                && r["native_id"].is_null()
                && r["observed_model"].is_null())
    );
    let again: Value = serde_json::from_slice(&inspect(NATIVE).await.stdout).unwrap();
    assert_eq!(receipt["capture_id"], again["capture_id"]);
    assert_eq!(receipt["payload_sha256"], again["payload_sha256"]);
}

#[tokio::test]
async fn future_status_is_unknown_and_completed_object_is_observed_finished() {
    let mut r = rows();
    r[2]["payload"]["output"] = json!(json!({"agents":[
        {"agent_name":"/root","agent_status":"future-state"},
        {"agent_name":"/root/worker","agent_status":{"completed":"Native outcome prose is not task identity"}}
    ]}).to_string());
    let out = inspect(&encode(&r)).await;
    assert!(out.status.success(), "{out:?}");
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["rows"][0]["status"], "unknown");
    assert_eq!(v["rows"][1]["status"], "finished");
    assert!(v["rows"][1]["current_task"].is_null());
}

#[tokio::test]
async fn failed_collection_is_distinct_from_a_complete_empty_roster() {
    let mut r = rows();
    r[2]["payload"]["output"] = json!("native tool unavailable");
    let out = inspect(&encode(&r)).await;
    assert!(out.status.success(), "{out:?}");
    let failed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(failed["complete"], false);
    assert_eq!(failed["result"], "failed");
    r[2]["payload"]["output"] = json!("{\"agents\":[]}");
    let empty: Value = serde_json::from_slice(&inspect(&encode(&r)).await.stdout).unwrap();
    assert_eq!(empty["complete"], true);
    assert_eq!(empty["rows"], json!([]));
}

#[tokio::test]
async fn duplicate_paths_are_a_failed_capture_and_invalid_provenance_refuses() {
    let mut r = rows();
    r[2]["payload"]["output"] = json!(
        "{\"agents\":[{\"agent_name\":\"/root\",\"agent_status\":\"running\"},{\"agent_name\":\"/root\",\"agent_status\":\"running\"}]}"
    );
    let out = inspect(&encode(&r)).await;
    assert!(out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["complete"], false);
    for mode in [
        "namespace",
        "future",
        "inverted",
        "partial",
        "filtered",
        "duplicate-call",
    ] {
        let mut r = rows();
        match mode {
            "namespace" => r[0]["payload"]["id"] = json!("manual-tree-name"),
            "future" => r[2]["timestamp"] = json!("2999-10-02T19:22:41.570Z"),
            "inverted" => r[1]["timestamp"] = json!("2026-10-03T19:22:41.407Z"),
            "partial" => {
                r.pop();
            }
            "filtered" => r[1]["payload"]["arguments"] = json!("{\"path_prefix\":\"/root/one\"}"),
            _ => r.push(r[1].clone()),
        }
        assert!(!inspect(&encode(&r)).await.status.success(), "{mode}");
    }
}

/// `boss roster record` as a spawned binary, with NO network leg
/// (backlog 9bff920d; review 94a5f2d4 M1 on car 2e942f5b). The verb's
/// production client bounds each request at ten seconds, and a spawned
/// child on a real socket has no clock a test can hold, so a smoke that
/// reached the in-process router went red at 10.17 s when that router's
/// first answer was held eleven seconds — the saturated gate host this
/// item is about, on a car that touched nothing here. What the record
/// DOES is judged in `src/roster/tests.rs`, through the private recorder
/// with its signed dependencies injected and its phases held explicitly;
/// the canonical `rule:` actor's ownership and credit are asserted there.
/// What stays here is only what a spawned binary can show: the argv
/// reaches the signed write door, and each refusal ends the process
/// non-zero before any request exists to be timed.
fn record_without_network(root: &std::path::Path, actor: Option<&str>) -> std::process::Command {
    let input = root.join("native.jsonl");
    std::fs::write(&input, NATIVE).unwrap();
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_boss"));
    command
        .args(["roster", "record", "--call-id", CALL, "--transcript"])
        .arg(input)
        .env_remove("BOSS_JOBS_URL")
        .env_remove("BOSS_ACTOR")
        .env("BOSS_ACTOR_FILE", root.join("no-actor-file"))
        .env("HOME", root)
        .env(boss_core::machine_token::TOKEN_DIR_ENV, root.join("token"));
    if let Some(actor) = actor {
        command.env("BOSS_ACTOR", actor);
    }
    command
}

#[test]
fn cli_record_signs_its_write_before_any_network_leg() {
    let root = tempfile::tempdir().unwrap();
    // Nobody named: the write is refused at the signing door.
    let unnamed = record_without_network(root.path(), None).output().unwrap();
    let stderr = String::from_utf8_lossy(&unnamed.stderr);
    assert!(!unnamed.status.success(), "{unnamed:?}");
    assert!(unnamed.stdout.is_empty(), "{unnamed:?}");
    assert!(
        stderr.contains("refusing to sign POST /api/jobs"),
        "record did not reach the signed write door: {stderr}"
    );
    // Named: signing passes, and the verb refuses only for want of a
    // system of record, which it never defaults.
    let named = record_without_network(root.path(), Some("rule:roster-capture"))
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&named.stderr);
    assert!(!named.status.success(), "{named:?}");
    assert!(named.stdout.is_empty(), "{named:?}");
    assert!(
        !stderr.contains("refusing to sign") && stderr.contains("BOSS_JOBS_URL is not set"),
        "a named actor did not pass the signing door: {stderr}"
    );
}
