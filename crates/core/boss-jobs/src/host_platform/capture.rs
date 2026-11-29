//! Read provenance and node identity checks for the managed inventory adapter.

use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{ClockWindow, Unavailable, qualify_node_inventory, token};
use crate::resource_occupancy::MAX_BYTES;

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

/// Check that two trusted NodeList reads bracket a PodList read for this node.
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
    for read in [before, after] {
        qualify_node_inventory(read.bytes, target.node, target.node_uid, read.clock.latest)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Utc};
    use serde_json::json;

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(seconds, 0).unwrap()
    }

    fn window(earliest: i64, latest: i64) -> ClockWindow {
        ClockWindow::new(at(earliest), at(latest)).unwrap()
    }

    fn node(uid: u128, revision: &str) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "apiVersion": "v1",
            "kind": "NodeList",
            "metadata": {"resourceVersion": revision},
            "items": [{
                "metadata": {"name": "w-1", "uid": Uuid::from_u128(uid)},
                "status": {"allocatable": {"cpu": "3", "memory": "4Gi"}}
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
