//! Read provenance and node identity checks for the managed inventory adapter.

use std::collections::BTreeMap;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::pod_inventory::qualify_pod_inventory;
use super::{
    Classification, ClockWindow, ListCut, PodFact, SchedulerProfile, Unavailable,
    qualify_node_inventory, token,
};
use crate::resource_occupancy::MAX_BYTES;

// The collector emits exactly three small JSON objects, separately from the bodies.
const MAX_RECEIPT_BYTES: usize = 4096;

/// The recorded wall-clock interval and digest for one collector response.
#[derive(Debug, PartialEq, Eq)]
pub struct CollectorRead {
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub response_sha256: [u8; 32],
}

/// Parsed collector data. Qualification still requires independently authenticated
/// capture and read identities, source, timing uncertainty, and Node UID evidence.
#[derive(Debug, PartialEq, Eq)]
pub struct CollectorReceipt {
    pub node: String,
    pub nodes_before: CollectorRead,
    pub pods: CollectorRead,
    pub nodes_after: CollectorRead,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CollectorRecord<'a> {
    stage: &'a str,
    node: &'a str,
    from: &'a str,
    to: &'a str,
    sha256: &'a str,
}

/// Decode `reads.jsonl` from the managed Forge inventory collector and verify
/// its digests against the raw NodeList, PodList, and NodeList in that order.
/// The receipt can establish consistency with the supplied bytes. The caller
/// authenticates their provenance separately before constructing an `InventoryRead`.
pub fn decode_collector_receipt(
    expected_node: &str,
    receipt: &[u8],
    responses: [&[u8]; 3],
) -> Result<CollectorReceipt, Unavailable> {
    token(expected_node)?;
    if receipt.len() > MAX_RECEIPT_BYTES || responses.iter().any(|bytes| bytes.len() > MAX_BYTES) {
        return Err(Unavailable::Bounds);
    }
    if responses.iter().any(|bytes| bytes.is_empty()) {
        return Err(Unavailable::Incomplete);
    }
    let mut lines = receipt
        .strip_suffix(b"\n")
        .ok_or(Unavailable::Malformed)?
        .split(|byte| *byte == b'\n');
    let mut read = |stage: &str, response: &[u8]| {
        let line = lines.next().ok_or(Unavailable::Malformed)?;
        let record: CollectorRecord<'_> =
            serde_json::from_slice(line).map_err(|_| Unavailable::Malformed)?;
        if record.stage != stage {
            return Err(Unavailable::Malformed);
        }
        if record.node != expected_node {
            return Err(Unavailable::Identity);
        }
        let started_at = collector_timestamp(record.from)?;
        let finished_at = collector_timestamp(record.to)?;
        if started_at > finished_at {
            return Err(Unavailable::Clock);
        }
        let response_sha256: [u8; 32] = Sha256::digest(response).into();
        if hex::encode(response_sha256) != record.sha256 {
            return Err(Unavailable::Identity);
        }
        Ok(CollectorRead {
            started_at,
            finished_at,
            response_sha256,
        })
    };
    let nodes_before = read("nodes-before", responses[0])?;
    let pods = read("pods", responses[1])?;
    let nodes_after = read("nodes-after", responses[2])?;
    if lines.next().is_some() {
        return Err(Unavailable::Malformed);
    }
    if nodes_before.finished_at >= pods.started_at || pods.finished_at >= nodes_after.started_at {
        return Err(Unavailable::Clock);
    }
    Ok(CollectorReceipt {
        node: expected_node.to_owned(),
        nodes_before,
        pods,
        nodes_after,
    })
}

fn collector_timestamp(value: &str) -> Result<DateTime<Utc>, Unavailable> {
    let time = DateTime::parse_from_rfc3339(value)
        .map_err(|_| Unavailable::Clock)?
        .with_timezone(&Utc);
    if time.to_rfc3339_opts(SecondsFormat::Nanos, true) != value {
        return Err(Unavailable::Clock);
    }
    Ok(time)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct CaptureSource<'a> {
    pub cluster: &'a str,
    pub observer: &'a str,
    pub generation: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum InventoryScope<'a> {
    /// An unfiltered cluster NodeList.
    AllNodes,
    /// A PodList selected only by exact node name, with optional namespace scope.
    PodsOnNode {
        node: &'a str,
        namespace: Option<&'a str>,
    },
}

#[derive(Clone, Copy)]
pub struct InventoryRead<'a> {
    pub capture_id: Uuid,
    pub read_id: Uuid,
    pub source: CaptureSource<'a>,
    pub scope: InventoryScope<'a>,
    /// The read interval including the observer's clock uncertainty.
    pub clock: ClockWindow,
    /// Digest recorded by the trusted reader for this response.
    pub response_sha256: [u8; 32],
    /// Raw bytes remain borrowed from the restricted capture.
    pub bytes: &'a [u8],
}

pub struct CaptureTarget<'a> {
    pub id: Uuid,
    pub source: CaptureSource<'a>,
    pub node: &'a str,
    pub node_uid: Uuid,
    /// The allowed capture interval supplied by the caller's freshness policy.
    pub window: ClockWindow,
}

/// Evidence authenticated by the caller independently of the PodList payload.
pub struct PodInventoryEvidence<'a> {
    pub capture_id: Uuid,
    pub read_id: Uuid,
    pub profile: &'a SchedulerProfile,
    /// Each Pod UID must have evidence of its bound Node UID for this read.
    pub node_uids: &'a BTreeMap<Uuid, Uuid>,
    pub classifications: &'a BTreeMap<Uuid, Classification>,
}

/// Qualify the PodList inside a trusted, same-incarnation NodeList bracket.
/// A node name on a Pod and the bracket alone cannot establish its Node UID.
/// The caller authenticates the receipts, per-pod Node UIDs, profile, and any
/// classifications. This returns the PodList cut and facts for that read.
pub fn qualify_captured_pod_inventory(
    target: &CaptureTarget<'_>,
    before: &InventoryRead<'_>,
    pods: &InventoryRead<'_>,
    after: &InventoryRead<'_>,
    evidence: &PodInventoryEvidence<'_>,
) -> Result<(ListCut, Vec<PodFact>), Unavailable> {
    validate_capture_window(target, before, pods, after)?;
    if evidence.capture_id != pods.capture_id || evidence.read_id != pods.read_id {
        return Err(Unavailable::Identity);
    }
    let (cut, facts) = qualify_pod_inventory(
        pods.bytes,
        target.node,
        target.node_uid,
        pods.clock.latest,
        evidence.profile,
        evidence.classifications,
    )?;
    if evidence.node_uids.len() > facts.len() {
        return Err(Unavailable::Identity);
    }
    for fact in &facts {
        let node_uid = evidence
            .node_uids
            .get(&fact.uid)
            .ok_or(Unavailable::Incomplete)?;
        if *node_uid != target.node_uid {
            return Err(Unavailable::Identity);
        }
    }
    Ok((cut, facts))
}

/// Check that two trusted NodeList reads bracket a PodList read for this node
/// and agree on its allocatable CPU and memory.
///
/// The caller authenticates the receipts and supplies the expected capture,
/// source and timing independently of the responses. This function checks the
/// bracket only. The PodList needs separate content qualification and trusted
/// per-pod Node UID evidence before any scheduler observation can be built.
pub fn validate_capture_window(
    target: &CaptureTarget<'_>,
    before: &InventoryRead<'_>,
    pods: &InventoryRead<'_>,
    after: &InventoryRead<'_>,
) -> Result<(), Unavailable> {
    token(target.source.cluster)?;
    token(target.source.observer)?;
    token(target.node)?;
    if target.id.is_nil() || target.node_uid.is_nil() || target.source.generation == 0 {
        return Err(Unavailable::Identity);
    }
    if before.scope != InventoryScope::AllNodes
        || after.scope != InventoryScope::AllNodes
        || pods.scope
            != (InventoryScope::PodsOnNode {
                node: target.node,
                namespace: None,
            })
    {
        return Err(Unavailable::Incomplete);
    }
    if before.read_id == pods.read_id
        || pods.read_id == after.read_id
        || before.read_id == after.read_id
    {
        return Err(Unavailable::Identity);
    }
    if before.clock.latest >= pods.clock.earliest
        || pods.clock.latest >= after.clock.earliest
        || before.clock.earliest < target.window.earliest
        || after.clock.latest > target.window.latest
    {
        return Err(Unavailable::Clock);
    }
    for read in [before, pods, after] {
        if read.capture_id != target.id || read.source != target.source || read.read_id.is_nil() {
            return Err(Unavailable::Identity);
        }
        if read.bytes.is_empty() {
            return Err(Unavailable::Incomplete);
        }
        if read.bytes.len() > MAX_BYTES {
            return Err(Unavailable::Bounds);
        }
        let digest: [u8; 32] = Sha256::digest(read.bytes).into();
        if digest != read.response_sha256 {
            return Err(Unavailable::Identity);
        }
    }
    let (_, before_allocatable) = qualify_node_inventory(
        before.bytes,
        target.node,
        target.node_uid,
        before.clock.latest,
    )?;
    let (_, after_allocatable) = qualify_node_inventory(
        after.bytes,
        target.node,
        target.node_uid,
        after.clock.latest,
    )?;
    // A stable Node UID does not give a capacity value for a bracket whose
    // endpoints disagree. Resource versions are opaque, even when they match.
    if before_allocatable != after_allocatable {
        return Err(Unavailable::Incomplete);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Utc};
    use serde_json::json;

    const RESPONSES: [&[u8]; 3] = [b"node list before", b"pod list", b"node list after"];

    fn collector_receipt() -> String {
        ["nodes-before", "pods", "nodes-after"]
            .into_iter()
            .zip(RESPONSES)
            .enumerate()
            .map(|(index, (stage, bytes))| {
                let from = index * 2;
                let to = from + 1;
                let line = json!({
                    "stage": stage,
                    "node": "w-1",
                    "from": format!("2026-12-03T11:00:0{from}.000000001Z"),
                    "to": format!("2026-12-03T11:00:0{to}.000000002Z"),
                    "sha256": hex::encode(Sha256::digest(bytes)),
                });
                format!("{line}\n")
            })
            .collect()
    }

    fn decode(receipt: &str) -> Result<CollectorReceipt, Unavailable> {
        decode_collector_receipt("w-1", receipt.as_bytes(), RESPONSES)
    }

    #[test]
    fn decodes_the_collector_receipt_and_binds_each_body() {
        let receipt = collector_receipt();
        let reads = decode(&receipt).unwrap();
        assert_eq!(reads.pods.started_at.timestamp_subsec_nanos(), 1);
        assert_eq!(reads.pods.finished_at.timestamp_subsec_nanos(), 2);
        let digest: [u8; 32] = Sha256::digest(RESPONSES[1]).into();
        assert_eq!(reads.pods.response_sha256, digest);

        let swapped = [RESPONSES[2], RESPONSES[1], RESPONSES[0]];
        assert_eq!(
            decode_collector_receipt("w-1", receipt.as_bytes(), swapped),
            Err(Unavailable::Identity)
        );
        assert_eq!(
            decode_collector_receipt("w-2", receipt.as_bytes(), RESPONSES),
            Err(Unavailable::Identity)
        );
    }

    #[test]
    fn refuses_an_incomplete_or_ambiguous_collector_receipt() {
        let receipt = collector_receipt();
        let lines: Vec<_> = receipt.lines().collect();
        for changed in [
            format!("{}\n{}\n", lines[0], lines[1]),
            format!("{}{}\n", receipt, lines[2]),
            format!("{}\n{}\n{}\n", lines[1], lines[0], lines[2]),
            format!("{}\n{}\n{}\n", lines[0], lines[0], lines[2]),
            receipt.replacen('{', "{\"node\":\"w-1\",", 1),
            receipt.replacen('{', "{\"unexpected\":true,", 1),
            receipt.trim_end().to_owned(),
        ] {
            assert_eq!(decode(&changed), Err(Unavailable::Malformed));
        }
    }

    #[test]
    fn refuses_invalid_or_overlapping_collector_timestamps() {
        let receipt = collector_receipt();
        for changed in [
            receipt.replacen("12-03", "02-30", 1),
            receipt.replacen("000000001Z", "000000001+00:00", 1),
            receipt.replacen("00:00.000000001", "00:02.000000001", 1),
            receipt.replacen("00:02.000000001", "00:01.000000002", 1),
        ] {
            assert_eq!(decode(&changed), Err(Unavailable::Clock));
        }
    }

    #[test]
    fn bounds_the_collector_receipt_and_bodies_before_decoding() {
        let oversized_receipt = " ".repeat(4097);
        assert_eq!(decode(&oversized_receipt), Err(Unavailable::Bounds));
        let receipt = collector_receipt();
        let oversized_body = vec![0; MAX_BYTES + 1];
        for (body, error) in [
            (oversized_body.as_slice(), Unavailable::Bounds),
            (b"".as_slice(), Unavailable::Incomplete),
        ] {
            assert_eq!(
                decode_collector_receipt(
                    "w-1",
                    receipt.as_bytes(),
                    [RESPONSES[0], body, RESPONSES[2]]
                ),
                Err(error)
            );
        }
    }

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(seconds, 0).unwrap()
    }

    fn window(earliest: i64, latest: i64) -> ClockWindow {
        ClockWindow::new(at(earliest), at(latest)).unwrap()
    }

    fn node(uid: u128, revision: &str) -> Vec<u8> {
        node_with_allocatable(uid, revision, "3", "4Gi")
    }

    fn node_with_allocatable(uid: u128, revision: &str, cpu: &str, memory: &str) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "apiVersion": "v1",
            "kind": "NodeList",
            "metadata": {"resourceVersion": revision},
            "items": [{
                "metadata": {"name": "w-1", "uid": Uuid::from_u128(uid)},
                "status": {"allocatable": {"cpu": cpu, "memory": memory}}
            }]
        }))
        .unwrap()
    }

    fn fixture<'a>(
        before: &'a [u8],
        after: &'a [u8],
    ) -> (CaptureTarget<'a>, [InventoryRead<'a>; 3]) {
        let target = CaptureTarget {
            id: Uuid::from_u128(1),
            source: CaptureSource {
                cluster: "estate",
                observer: "forge-inventory",
                generation: 2,
            },
            node: "w-1",
            node_uid: Uuid::from_u128(11),
            window: window(100, 120),
        };
        let read = |id, scope, clock, bytes: &'a [u8]| InventoryRead {
            capture_id: target.id,
            read_id: Uuid::from_u128(id),
            source: target.source,
            scope,
            clock,
            response_sha256: Sha256::digest(bytes).into(),
            bytes,
        };
        let reads = [
            read(2, InventoryScope::AllNodes, window(100, 101), before),
            read(
                3,
                InventoryScope::PodsOnNode {
                    node: "w-1",
                    namespace: None,
                },
                window(105, 106),
                br#"{
                    "apiVersion":"v1","kind":"PodList","metadata":{"resourceVersion":"47"},
                    "items":[{
                        "metadata":{"name":"platform","namespace":"boss","uid":"00000000-0000-0000-0000-000000000015"},
                        "spec":{"nodeName":"w-1","containers":[{"name":"platform"}]},
                        "status":{"phase":"Running"}
                    }]
                }"#,
            ),
            read(4, InventoryScope::AllNodes, window(119, 120), after),
        ];
        (target, reads)
    }

    fn validate(
        target: &CaptureTarget<'_>,
        [before, pods, after]: [InventoryRead<'_>; 3],
    ) -> Result<(), Unavailable> {
        validate_capture_window(target, &before, &pods, &after)
    }

    fn qualify(
        target: &CaptureTarget<'_>,
        [before, pods, after]: [InventoryRead<'_>; 3],
        capture_id: Uuid,
        read_id: Uuid,
        node_uids: &BTreeMap<Uuid, Uuid>,
    ) -> Result<(ListCut, Vec<PodFact>), Unavailable> {
        let profile = SchedulerProfile::for_server(
            "v1.36.2",
            "24e2b02af5543d7910c2bb074c7264df5a8f0467",
            "1.36",
        )
        .unwrap();
        qualify_captured_pod_inventory(
            target,
            &before,
            &pods,
            &after,
            &PodInventoryEvidence {
                capture_id,
                read_id,
                profile: &profile,
                node_uids,
                classifications: &BTreeMap::new(),
            },
        )
    }

    #[test]
    fn captured_pod_inventory_requires_exact_node_uid_evidence() {
        let before = node(11, "rv-before");
        let after = node(11, "rv-after");
        let (target, reads) = fixture(&before, &after);
        let uid = Uuid::from_u128(21);
        let evidence = BTreeMap::from([(uid, target.node_uid)]);
        let read_id = reads[1].read_id;
        let (cut, pods) = qualify(&target, reads, target.id, read_id, &evidence).unwrap();
        assert_eq!(cut.resource_version.as_deref(), Some("47"));
        assert_eq!(cut.read_at, reads[1].clock.latest);
        assert_eq!(pods.len(), 1);
        assert_eq!(pods[0].uid, uid);
        assert_eq!(pods[0].node_uid, target.node_uid);
        assert!(pods[0].classification.is_none());

        for (wrong, error) in [
            (BTreeMap::new(), Unavailable::Incomplete),
            (
                BTreeMap::from([(uid, Uuid::from_u128(12))]),
                Unavailable::Identity,
            ),
            (
                BTreeMap::from([(Uuid::from_u128(22), target.node_uid)]),
                Unavailable::Incomplete,
            ),
            (
                BTreeMap::from([
                    (uid, target.node_uid),
                    (Uuid::from_u128(22), target.node_uid),
                ]),
                Unavailable::Identity,
            ),
        ] {
            assert_eq!(
                qualify(&target, reads, target.id, read_id, &wrong).unwrap_err(),
                error,
            );
        }
        for (capture, read) in [(target.id, reads[0].read_id), (Uuid::from_u128(9), read_id)] {
            assert_eq!(
                qualify(&target, reads, capture, read, &evidence).unwrap_err(),
                Unavailable::Identity,
            );
        }
    }

    #[test]
    fn captured_pod_inventory_rejects_partial_payload_and_replaced_node() {
        let before = node(11, "rv-before");
        let after = node(11, "rv-after");
        let (target, mut reads) = fixture(&before, &after);
        let evidence = BTreeMap::from([(Uuid::from_u128(21), target.node_uid)]);
        let mut partial: serde_json::Value = serde_json::from_slice(reads[1].bytes).unwrap();
        partial["metadata"]["continue"] = json!("next");
        let partial = serde_json::to_vec(&partial).unwrap();
        reads[1].bytes = &partial;
        reads[1].response_sha256 = Sha256::digest(&partial).into();
        assert_eq!(validate(&target, reads), Ok(()));
        assert_eq!(
            qualify(&target, reads, target.id, reads[1].read_id, &evidence).unwrap_err(),
            Unavailable::Incomplete,
        );

        let replacement = node(12, "rv-replacement");
        let (target, reads) = fixture(&before, &replacement);
        assert_eq!(
            qualify(&target, reads, target.id, reads[1].read_id, &evidence).unwrap_err(),
            Unavailable::Identity,
        );
    }

    #[test]
    fn brackets_a_pod_list_with_distinct_same_incarnation_node_reads() {
        let before = node(11, "rv-before");
        let after = node(11, "rv-after");
        let (target, reads) = fixture(&before, &after);
        assert_eq!(validate(&target, reads), Ok(()));

        let replacement = node(12, "rv-replacement");
        let (target, reads) = fixture(&before, &replacement);
        assert_eq!(validate(&target, reads), Err(Unavailable::Identity));
    }

    #[test]
    fn refuses_allocatable_changes_within_the_same_node_incarnation() {
        let before = node(11, "rv-before");
        let equivalent = node_with_allocatable(11, "rv-equivalent", "3000m", "4096Mi");
        let (target, reads) = fixture(&before, &equivalent);
        assert_eq!(validate(&target, reads), Ok(()));

        for (cpu, memory) in [("2", "4Gi"), ("3", "3Gi")] {
            let after = node_with_allocatable(11, "rv-after", cpu, memory);
            let (target, reads) = fixture(&before, &after);
            let evidence = BTreeMap::from([(Uuid::from_u128(21), target.node_uid)]);
            assert_eq!(
                qualify(&target, reads, target.id, reads[1].read_id, &evidence).unwrap_err(),
                Unavailable::Incomplete,
            );
        }
    }

    #[test]
    fn refuses_wrong_source_replayed_receipts_or_unrelated_capture() {
        let before = node(11, "rv-before");
        let after = node(11, "rv-after");
        let (target, reads) = fixture(&before, &after);
        for wrong_source in [
            CaptureSource {
                cluster: "other-cluster",
                ..target.source
            },
            CaptureSource {
                observer: "other-observer",
                ..target.source
            },
            CaptureSource {
                generation: 3,
                ..target.source
            },
        ] {
            let mut changed = reads;
            changed[1].source = wrong_source;
            assert_eq!(validate(&target, changed), Err(Unavailable::Identity));
        }
        let mut replay = reads;
        replay[2].read_id = reads[0].read_id;
        assert_eq!(validate(&target, replay), Err(Unavailable::Identity));
        let mut unrelated = reads;
        unrelated[1].capture_id = Uuid::from_u128(29);
        assert_eq!(validate(&target, unrelated), Err(Unavailable::Identity));
    }

    #[test]
    fn refuses_replacing_the_response_under_an_unchanged_read_receipt() {
        let before = node(11, "rv-before");
        let after = node(11, "rv-after");
        let (target, mut reads) = fixture(&before, &after);
        reads[1].bytes = br#"{"apiVersion":"v1","kind":"PodList","metadata":{"resourceVersion":"47"},"items":[]}"#;
        assert_eq!(validate(&target, reads), Err(Unavailable::Identity));
    }

    #[test]
    fn refuses_unknown_scope_missing_response_and_uncertain_time_order() {
        let before = node(11, "rv-before");
        let after = node(11, "rv-after");
        let (target, reads) = fixture(&before, &after);
        let mut changed = reads;
        changed[1].scope = InventoryScope::PodsOnNode {
            node: "w-1",
            namespace: Some("boss"),
        };
        assert_eq!(validate(&target, changed), Err(Unavailable::Incomplete));
        let mut missing = reads;
        missing[1].bytes = b"";
        assert_eq!(validate(&target, missing), Err(Unavailable::Incomplete));
        let mut unknown = reads;
        unknown[0].read_id = Uuid::nil();
        assert_eq!(validate(&target, unknown), Err(Unavailable::Identity));
        let large = vec![b'x'; crate::resource_occupancy::MAX_BYTES + 1];
        let mut oversized = reads;
        oversized[1].bytes = &large;
        assert_eq!(validate(&target, oversized), Err(Unavailable::Bounds));
        for clock in [window(101, 105), window(90, 95), window(119, 121)] {
            let mut uncertain = reads;
            uncertain[1].clock = clock;
            assert_eq!(validate(&target, uncertain), Err(Unavailable::Clock));
        }
    }
}
