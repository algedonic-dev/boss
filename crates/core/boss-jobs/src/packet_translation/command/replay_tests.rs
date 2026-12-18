use super::*;
use boss_core::event::Event;

fn legacy_audit() -> Vec<ReplayEvent> {
    // The existing in-memory transaction at 1aad2be62 recorded these
    // facts from a materialized command whose successor birth omits
    // opened_at. Replay order is the recorded transaction order.
    include_str!("receipt-v1-legacy-admission.jsonl")
        .lines()
        .enumerate()
        .map(|(index, line)| {
            let event: Event = serde_json::from_str(line).unwrap();
            ReplayEvent {
                raw_payload: Some(event.payload.to_string()),
                audit_id: index as i64 + 1,
                event_id: event.id,
                kind: event.kind,
                ts: event.timestamp,
                payload: event.payload,
            }
        })
        .collect()
}

#[test]
fn historical_receipt_v1_replays_its_original_successor_admission() {
    let audit = legacy_audit();
    let marker = audit.iter().find(|event| event.kind == EVENT).unwrap();
    let original: Receipt = decode(marker).unwrap();
    let birth = &original.command.request.successor_job_events[0];
    assert!(!birth.payload.as_object().unwrap().contains_key("opened_at"));
    let applied = audit
        .iter()
        .find(|event| event.event_id == birth.id)
        .unwrap();
    assert_eq!(
        applied.payload["opened_at"],
        serde_json::to_value(original.command.request.translation.successor.opened_at).unwrap()
    );

    let receipts = read(&audit).expect("released receipt replays under its original admission");
    assert_eq!(receipts.len(), 1);
    let mut retained = marker.payload.clone();
    for key in ["_actor", "_partition", "_simulated"] {
        retained.as_object_mut().unwrap().remove(key);
    }
    // The log keeps the words this receipt was recorded with, and they
    // read back as the priorities they migrate to. What the receipt
    // SERVES now is each of its rows' numbers (backlog 9ca42fe5, design
    // 67f17da0 D5); nothing else of it changed. The births inside the
    // command are retained events, so they keep their recorded words.
    let mut served = retained.clone();
    for row in [
        "/source",
        "/source_before",
        "/command/request/translation/successor",
    ] {
        let priority = served
            .pointer_mut(&format!("{row}/priority"))
            .unwrap_or_else(|| panic!("the receipt carries {row}"));
        let recorded = boss_core::priority::on_wire(priority).expect("a recorded word reads");
        assert!(priority.is_string(), "{row} was recorded as a word");
        *priority = serde_json::json!(recorded.number());
    }
    assert_eq!(
        serde_json::to_value(&receipts[&marker.event_id]).unwrap(),
        served
    );
}

#[test]
fn historical_receipt_v1_rejects_a_conflicting_original_successor_birth() {
    let mut audit = legacy_audit();
    let marker = audit.iter_mut().find(|event| event.kind == EVENT).unwrap();
    marker.payload["command"]["request"]["successor_job_events"][0]["payload"]["opened_at"] =
        serde_json::json!("2000-01-01T00:00:00Z");
    assert!(read(&audit).unwrap_err().contains("opened_at contradicts"));
}

#[test]
fn historical_receipt_replay_rejects_an_unsupported_contract_version() {
    let mut audit = legacy_audit();
    let marker = audit.iter_mut().find(|event| event.kind == EVENT).unwrap();
    marker.payload["contract_version"] = serde_json::json!(77);
    assert!(read(&audit).is_err());
}
