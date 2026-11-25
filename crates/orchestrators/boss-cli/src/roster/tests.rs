use super::*;
use boss_core::job::JobId;
use boss_jobs::JobsRepository;
use std::sync::{Arc, atomic::Ordering};
#[path = "../../tests/fixtures/roster_world.rs"]
mod world;
use world::{ResponseFence, World};

const CALL: &str = "call_zAWnX5kBA1bfzOlhUgdi36cU";
const NATIVE: &str = include_str!("../../tests/fixtures/native-roster.jsonl");

async fn record_held(
    world: &World,
    input: &str,
    fence: &ResponseFence,
    expected_status: u16,
) -> Result<Value> {
    // The wall-clock bounds below diagnose a fixture that never answers;
    // the semantic oracle is its actual response after the held phase.
    assert!(world.root.path().is_dir());
    let snapshot = parse(input, CALL, boss_clock_client::wall_now()).unwrap();
    let http = crate::machine_http::MachineClient::unstamped(reqwest::Client::builder()).unwrap();
    let record = record_snapshot_with(snapshot, "agent-codex".into(), world.base.clone(), http);
    tokio::pin!(record);
    tokio::time::pause();
    let backstop = std::time::Instant::now();
    while !fence.entered.load(Ordering::SeqCst) {
        tokio::select! {
            result = &mut record => panic!("record ended before router response: {result:?}"),
            _ = tokio::task::yield_now() => {}
        }
        assert!(backstop.elapsed() < std::time::Duration::from_secs(300));
    }
    assert_eq!(fence.status.load(Ordering::SeqCst), expected_status);
    tokio::time::advance(std::time::Duration::from_secs(11)).await;
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
    fence.release.notify_one();
    tokio::time::resume();
    tokio::time::timeout(std::time::Duration::from_secs(300), record)
        .await
        .expect("recorder fixture did not finish after its response fence")
}

#[tokio::test]
async fn authority_and_unverified_write_or_readback_never_claim_success() {
    for (allow, mode) in [
        (false, "normal"),
        (true, "silent-write"),
        (true, "wrong-readback"),
    ] {
        let fence = Arc::new(ResponseFence::default());
        let world = World::new_with_fence(allow, mode, Some(fence.clone())).await;
        let result = record_held(&world, NATIVE, &fence, if allow { 201 } else { 403 }).await;
        let error = format!("{:#}", result.unwrap_err());
        assert!(
            !error.contains("timed out"),
            "transport is not a semantic verdict: {error}"
        );
        if !allow {
            assert!(
                format!("{error:?}").contains("403"),
                "authority response was not preserved: {error}"
            );
        }
    }
}

#[tokio::test]
async fn failed_native_collection_is_recorded_without_a_healthy_empty_claim() {
    let fence = Arc::new(ResponseFence::default());
    let world = World::new_with_fence(true, "normal", Some(fence.clone())).await;
    let mut rows: Vec<Value> = NATIVE
        .lines()
        .map(|row| serde_json::from_str(row).unwrap())
        .collect();
    rows[2]["payload"]["output"] = json!("Tool failed");
    let input = rows
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let receipt = record_held(&world, &input, &fence, 201).await.unwrap();
    assert_eq!(receipt["complete"], false);
    assert_eq!(receipt["result"], "failed");
    let id = boss_core::job::JobId::from_uuid(
        uuid::Uuid::parse_str(receipt["capture_id"].as_str().unwrap()).unwrap(),
    );
    assert!(world.jobs.get_job(&id).await.unwrap().is_some());
}

async fn record_as(world: &World, input: &str, actor: &str) -> Result<Value> {
    let snapshot = parse(input, CALL, boss_clock_client::wall_now()).unwrap();
    let http = crate::machine_http::MachineClient::unstamped(reqwest::Client::builder()).unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(300),
        record_snapshot_with(snapshot, actor.into(), world.base.clone(), http),
    )
    .await
    .expect("recorder router fixture did not answer")
}

fn rows() -> Vec<Value> {
    NATIVE
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn encode(rows: &[Value]) -> String {
    rows.iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}
#[tokio::test]
async fn recording_accepts_the_signers_canonical_event_spelling() {
    let w = World::new_with_fence(true, "human-owner", None).await;
    let out = record_as(&w, NATIVE, "rule:roster-capture").await;
    assert!(out.is_ok(), "{out:?}");
    // Carried from the spawned-binary smoke this car removed (review
    // 94a5f2d4 M1): the rule signer's capture is owned by the human Q7
    // resolves and credited to the canonical automation actor, judged
    // here through the private recorder rather than a ten-second client.
    let receipt = out.unwrap();
    let id =
        JobId::from_uuid(uuid::Uuid::parse_str(receipt["capture_id"].as_str().unwrap()).unwrap());
    let job = w.jobs.get_job(&id).await.unwrap().unwrap();
    assert_eq!(job.owner_id.to_string(), "emp-david");
    assert_eq!(job.metadata["opened_by"], "automation:rule:roster-capture");
    let steps = w.jobs.list_steps(&id).await.unwrap();
    let capture = steps
        .iter()
        .find(|step| step.spec_slug.as_deref() == Some("capture"))
        .unwrap();
    assert_eq!(
        capture.completed_by.as_ref().map(ToString::to_string),
        Some("automation:rule:roster-capture".into())
    );
    assert_eq!(
        capture.metadata["snapshot"]["native_receipt"]["response"],
        rows()[2]
    );
    let replay = record_as(&w, NATIVE, "automation:rule:roster-capture").await;
    assert!(replay.is_ok(), "{replay:?}");
    let foreign = record_as(&w, NATIVE, "agent-other").await;
    assert!(foreign.is_err(), "foreign recorder accepted");
}

#[tokio::test]
async fn recording_preserves_human_owner_and_credits_the_agent_executor() {
    let w = World::new_with_fence(true, "human-owner", None).await;
    let out = record_as(&w, NATIVE, "agent-codex").await;
    assert!(out.is_ok(), "{out:?}");
    let receipt: Value = out.unwrap();
    let id =
        JobId::from_uuid(uuid::Uuid::parse_str(receipt["capture_id"].as_str().unwrap()).unwrap());
    let job = w.jobs.get_job(&id).await.unwrap().unwrap();
    assert_eq!(job.owner_id.to_string(), "emp-david");
    assert_eq!(job.metadata["opened_by"], "agent-codex");
    let steps = w.jobs.list_steps(&id).await.unwrap();
    let capture = steps
        .iter()
        .find(|s| s.spec_slug.as_deref() == Some("capture"))
        .unwrap();
    assert_eq!(
        capture.completed_by.as_ref().map(ToString::to_string),
        Some("agent-codex".into())
    );
    let again = record_as(&w, NATIVE, "agent-codex").await;
    assert!(again.is_ok(), "{again:?}");
    assert_eq!(
        serde_json::to_value(w.jobs.list_steps(&id).await.unwrap()).unwrap(),
        serde_json::to_value(steps).unwrap()
    );
}

#[tokio::test]
async fn signed_real_router_capture_is_read_back_immutable_and_equal_replay_idempotent() {
    let w = World::new_with_fence(true, "normal", None).await;
    let out = record_as(&w, NATIVE, "agent-codex").await;
    assert!(out.is_ok(), "{out:?}");
    let receipt: Value = out.unwrap();
    let id =
        JobId::from_uuid(uuid::Uuid::parse_str(receipt["capture_id"].as_str().unwrap()).unwrap());
    let job = w.jobs.get_job(&id).await.unwrap().unwrap();
    let first_steps = w.jobs.list_steps(&id).await.unwrap();
    assert_eq!(job.kind, "runtime-roster-capture");
    let step = first_steps
        .iter()
        .find(|s| s.spec_slug.as_deref() == Some("capture"))
        .unwrap();
    assert_eq!(
        step.completed_by.as_ref().map(ToString::to_string),
        Some("agent-codex".into())
    );
    assert_eq!(
        step.metadata["snapshot"]["native_receipt"]["response"],
        rows()[2]
    );
    let events = w.jobs.events_for_job(&id, 1000).await.unwrap();
    assert!(!events.is_empty());
    let replayed = events
        .iter()
        .filter_map(|e| e.payload.get("metadata").and_then(|md| md.get("snapshot")))
        .next_back()
        .unwrap();
    assert_eq!(replayed, &step.metadata["snapshot"]);
    let again = record_as(&w, NATIVE, "agent-codex").await;
    assert!(again.is_ok(), "{again:?}");
    assert_eq!(
        serde_json::to_value(w.jobs.list_steps(&id).await.unwrap()).unwrap(),
        serde_json::to_value(&first_steps).unwrap()
    );
    assert_eq!(
        w.jobs.events_for_job(&id, 1000).await.unwrap().len(),
        events.len()
    );
    let client = reqwest::Client::new();
    let denied = client
        .patch(format!(
            "{}/api/jobs/{id}/steps/{}/metadata",
            w.base, step.id
        ))
        .header(
            "x-boss-user",
            "{\"id\":\"agent-codex\",\"role\":\"platform-admin\"}",
        )
        .json(&json!({"snapshot":{"complete":false}}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), reqwest::StatusCode::CONFLICT);
    let mut conflicting = rows();
    conflicting[2]["payload"]["output"] = json!("{\"agents\":[]}");
    assert!(
        record_as(&w, &encode(&conflicting), "agent-codex")
            .await
            .is_err()
    );
    assert_eq!(
        serde_json::to_value(w.jobs.list_steps(&id).await.unwrap()).unwrap(),
        serde_json::to_value(&first_steps).unwrap()
    );
}
