//! Bounded ingress for the host-scoped PodList used in scheduler accounting.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use serde_json::Value;
use uuid::Uuid;

use super::{Classification, ListCut, PodFact, SchedulerProfile, Unavailable, map, name, token};
use crate::resource_occupancy::{MAX_BYTES, check_rows};

/// Qualify a native core/v1 PodList returned for exactly one host across all
/// namespaces. The caller binds the selected node UID, the read's authority and
/// scope, and any versioned classifications to the same observation.
///
/// Matching rows retain only the fields of `PodFact`. An empty, partial, or
/// malformed reply cannot establish zero pod demand.
pub fn qualify_pod_inventory(
    raw: &[u8],
    expected_name: &str,
    expected_uid: Uuid,
    read_at: DateTime<Utc>,
    profile: &SchedulerProfile,
    classifications: &BTreeMap<Uuid, Classification>,
) -> Result<(ListCut, Vec<PodFact>), Unavailable> {
    token(expected_name)?;
    if expected_uid.is_nil() {
        return Err(Unavailable::Identity);
    }
    if raw.len() > MAX_BYTES {
        return Err(Unavailable::Bounds);
    }
    let list: Value = serde_json::from_slice(raw).map_err(|_| Unavailable::Malformed)?;
    if list.get("apiVersion").and_then(Value::as_str) != Some("v1")
        || list.get("kind").and_then(Value::as_str) != Some("PodList")
    {
        return Err(Unavailable::Malformed);
    }
    let metadata = map(list.get("metadata"))?.ok_or(Unavailable::Incomplete)?;
    let version = metadata
        .get("resourceVersion")
        .and_then(Value::as_str)
        .filter(|version| token(version).is_ok())
        .ok_or(Unavailable::Incomplete)?;
    if let Some(cursor) = metadata.get("continue")
        && !cursor.as_str().ok_or(Unavailable::Malformed)?.is_empty()
    {
        return Err(Unavailable::Incomplete);
    }
    if let Some(remaining) = metadata.get("remainingItemCount")
        && remaining.as_u64().ok_or(Unavailable::Malformed)? != 0
    {
        return Err(Unavailable::Incomplete);
    }
    let items = list
        .get("items")
        .and_then(Value::as_array)
        .ok_or(Unavailable::Malformed)?;
    check_rows(items.len()).map_err(|_| Unavailable::Bounds)?;
    if items.is_empty() {
        return Err(Unavailable::Incomplete);
    }
    let mut names = BTreeSet::new();
    let mut uids = BTreeSet::new();
    let mut facts = Vec::with_capacity(items.len());
    for pod in items {
        // Native list items can omit their own TypeMeta.
        if pod
            .get("kind")
            .is_some_and(|kind| kind.as_str() != Some("Pod"))
            || pod
                .get("apiVersion")
                .is_some_and(|version| version.as_str() != Some("v1"))
        {
            return Err(Unavailable::Malformed);
        }
        let metadata = pod.get("metadata").ok_or(Unavailable::Identity)?;
        let namespace = metadata
            .get("namespace")
            .and_then(Value::as_str)
            .ok_or(Unavailable::Identity)?;
        token(namespace)?;
        let name = name(metadata).map_err(|_| Unavailable::Identity)?;
        if !names.insert((namespace, name))
            || pod.pointer("/spec/nodeName").and_then(Value::as_str) != Some(expected_name)
        {
            return Err(Unavailable::Identity);
        }
        let mut fact = PodFact::from_api(profile, pod, expected_uid, None)?;
        if !uids.insert(fact.uid) {
            return Err(Unavailable::Identity);
        }
        fact.classification = classifications.get(&fact.uid).cloned();
        facts.push(fact);
    }
    facts.sort_by_key(|fact| fact.uid);
    Ok((
        ListCut {
            resource_version: Some(version.to_owned()),
            read_at,
            complete: true,
            denied: false,
            continuation: None,
        },
        facts,
    ))
}

#[cfg(test)]
mod tests {
    use super::super::{Classification, ListCut, PodFact, RuleRef, SchedulerProfile, Unavailable};
    use super::qualify_pod_inventory;
    use chrono::{DateTime, Utc};
    use serde_json::{Value, json};
    use std::collections::BTreeMap;
    use uuid::Uuid;

    fn pod(uid: u128, namespace: &str, node: &str) -> Value {
        json!({
            "metadata": {"uid": Uuid::from_u128(uid), "name": "worker", "namespace": namespace},
            "spec": {
                "nodeName": node,
                "containers": [{
                    "name": "main",
                    "resources": {"requests": {"cpu":"250m", "memory":"1Mi"}},
                    "env": [{"name":"EXAMPLE", "value":"fixture-value"}]
                }]
            },
            "status": {"phase":"Running"}
        })
    }

    fn list(items: Vec<Value>) -> Value {
        json!({
            "apiVersion":"v1", "kind":"PodList",
            "metadata":{"resourceVersion":"123"}, "items":items
        })
    }

    fn supplied(
        original: &[u8],
        classes: &BTreeMap<Uuid, Classification>,
    ) -> Result<(ListCut, Vec<PodFact>), Unavailable> {
        let read_at: DateTime<Utc> = "2026-11-28T11:00:00Z".parse().unwrap();
        qualify_pod_inventory(
            original,
            "w-1",
            Uuid::from_u128(19),
            read_at,
            &SchedulerProfile::for_server(
                "v1.36.2",
                "24e2b02af5543d7910c2bb074c7264df5a8f0467",
                "1.36",
            )
            .unwrap(),
            classes,
        )
    }

    fn check(value: &Value) -> Result<(ListCut, Vec<PodFact>), Unavailable> {
        supplied(&serde_json::to_vec(value).unwrap(), &BTreeMap::new())
    }

    #[test]
    fn attaches_only_existing_classes_to_exact_host_pod_facts() {
        let mut terminal = pod(3, "other", "w-1");
        terminal["kind"] = json!("Pod");
        terminal["apiVersion"] = json!("v1");
        terminal["status"]["phase"] = json!("Succeeded");
        let classes = BTreeMap::from([(
            Uuid::from_u128(2),
            Classification::Platform(RuleRef::new(Uuid::from_u128(5), 1).unwrap()),
        )]);
        let (cut, facts) = supplied(
            &serde_json::to_vec(&list(vec![pod(2, "dev", "w-1"), terminal])).unwrap(),
            &classes,
        )
        .unwrap();
        assert_eq!(facts.len(), 2);
        assert_eq!(facts[0].requests.millicores, 250);
        assert_eq!(facts[0].requests.bytes, 1_048_576);
        assert_eq!(facts[0].node_uid, Uuid::from_u128(19));
        assert_eq!(
            facts[0].classification.as_ref(),
            classes.get(&Uuid::from_u128(2))
        );
        assert!(facts[1].classification.is_none());
        assert_eq!(facts[1].phase, "Succeeded");
        assert!(
            !serde_json::to_string(&facts)
                .unwrap()
                .contains("fixture-value")
        );
        assert_eq!(cut.resource_version.as_deref(), Some("123"));
        assert_eq!(cut.read_at.to_rfc3339(), "2026-11-28T11:00:00+00:00");
        assert!(cut.complete && !cut.denied && cut.continuation.is_none());
    }

    #[test]
    fn rejects_partial_empty_and_unproven_list_shapes() {
        let mut observed = list(vec![pod(2, "dev", "w-1")]);
        for metadata in [
            json!({"resourceVersion":"123","continue":"next"}),
            json!({"resourceVersion":"123","remainingItemCount":1}),
            json!({"resourceVersion":""}),
            json!({}),
        ] {
            observed["metadata"] = metadata;
            assert_eq!(check(&observed).unwrap_err(), Unavailable::Incomplete);
        }
        observed["metadata"] = json!({"resourceVersion":"123", "remainingItemCount":"0"});
        assert_eq!(check(&observed).unwrap_err(), Unavailable::Malformed);
        assert_eq!(check(&list(vec![])).unwrap_err(), Unavailable::Incomplete);
        observed["kind"] = json!("List");
        assert_eq!(check(&observed).unwrap_err(), Unavailable::Malformed);
    }

    #[test]
    fn rejects_wrong_scope_duplicate_identity_and_unknown_demand() {
        let first = pod(2, "dev", "w-1");
        for second in [
            pod(3, "other", "w-2"),
            pod(2, "other", "w-1"),
            pod(3, "dev", "w-1"),
        ] {
            assert_eq!(
                check(&list(vec![first.clone(), second])).unwrap_err(),
                Unavailable::Identity,
            );
        }
        let mut unknown = first;
        unknown["spec"]["containers"][0]["resources"]["requests"]["cpu"] = json!("unknown");
        assert_eq!(
            check(&list(vec![unknown])).unwrap_err(),
            Unavailable::Quantity
        );
    }

    #[test]
    fn rejects_oversized_input_before_qualification() {
        use crate::resource_occupancy::{MAX_BYTES, MAX_ROWS};
        assert_eq!(
            supplied(&vec![b' '; MAX_BYTES + 1], &BTreeMap::new()).unwrap_err(),
            Unavailable::Bounds,
        );
        assert_eq!(
            check(&list(vec![Value::Null; MAX_ROWS + 1])).unwrap_err(),
            Unavailable::Bounds,
        );
    }
}
