//! The three doors join-a-node's last three verifications read through
//! (backlog 01927489): `node-labels` and `node-pods`, READ-ONLY, and
//! `registry-probe`, which applies the tree's one-shot Job
//! `infra/forge/registry-probe.yaml`, waits, prints its whole log and
//! removes it.
//!
//! WHY. join-a-node aca68557 (w-3, the data node) stopped at
//! `verify-registry` on 2026-11-12: verify-boot had closed through doors,
//! and the next three steps — `image_pulled`, `labels` + `declared_in`,
//! `workload` + `evidence` — had none. w-2's join (829f75a8) closed them
//! with kubectl David ran by hand: `kubectl get node w-2 --show-labels`
//! and a hand-applied Job `w2-registry-probe` (nodeSelector, imagePullPolicy
//! Always). node-status printed conditions but no labels, and nothing
//! listed the pods on a node. A CLI line handed to David is a coverage
//! gap, so each read is a verb, and the probe is a file plus a script.
//!
//! Every test here runs the real script against a stub cluster behind
//! ops_kubectl and a file:// estate registry. Nothing here reaches a
//! cluster.

use boss_testing::{repo_root, scratch_dir, write_exec, write_file};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

#[test]
fn host_inventory_capture_brackets_the_native_pod_list_and_keeps_raw_bytes_private() {
    use std::os::unix::fs::PermissionsExt;

    let work = scratch_dir("host-inventory-capture");
    let kubectl = work.join("kubectl");
    write_exec(
        &kubectl,
        r#"#!/bin/bash
printf '%s\n' "$*" >> "$WORK/calls"
case "$3" in
    /api/v1/nodes?limit=500)
        printf '{"kind":"NodeList","metadata":{"resourceVersion":"%s"},"items":[]}\n' "$(wc -l < "$WORK/calls")"
        ;;
    '/api/v1/pods?fieldSelector=spec.nodeName%3Dw-1&limit=500')
        case "${FAIL_PODS:-}" in
            denied) printf 'private error detail\n' >&2; exit 1 ;;
            overflow) dd if=/dev/zero bs=8388609 count=1 status=none; exit ;;
            diagnostic-overflow) dd if=/dev/zero bs=65537 count=1 status=none >&2 ;;
        esac
        printf '%s\n' '{"kind":"PodList","items":[{"spec":{"containers":[{"env":[{"value":"private payload"}]}]}}]}'
        ;;
    *) exit 2 ;;
esac
"#,
    );
    let capture = |node: &str, fail_pods: &str| {
        write_file(&work.join("calls"), "");
        Command::new("bash")
            .args([
                "-c",
                r#"source "$1"; node_capture_inventory "$2""#,
                "capture",
            ])
            .arg(repo_root().join("infra/forge/cluster-node-lib.sh"))
            .arg(node)
            .env("WORK", &work)
            .env("K", &kubectl)
            .env("ME", "fixture-capture")
            .env("FAIL_PODS", fail_pods)
            .output()
            .expect("run capture fixture")
    };

    let out = capture("w-1", "");
    assert!(out.status.success(), "{}", text(&out));
    let expected_calls = concat!(
        "get --raw /api/v1/nodes?limit=500 --request-timeout=20s\n",
        "get --raw /api/v1/pods?fieldSelector=spec.nodeName%3Dw-1&limit=500 --request-timeout=20s\n",
        "get --raw /api/v1/nodes?limit=500 --request-timeout=20s\n",
    );
    assert_eq!(
        std::fs::read_to_string(work.join("calls")).unwrap(),
        expected_calls
    );
    let directory = PathBuf::from(String::from_utf8(out.stdout).unwrap().trim());
    assert_eq!(directory.parent(), Some(work.as_path()));
    assert_eq!(
        std::fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let records: Vec<Value> = serde_json::Deserializer::from_reader(
        std::fs::File::open(directory.join("reads.jsonl")).unwrap(),
    )
    .into_iter::<Value>()
    .collect::<Result<_, _>>()
    .unwrap();
    assert_eq!(records.len(), 3);
    for (record, stage) in records.iter().zip(["nodes-before", "pods", "nodes-after"]) {
        assert_eq!(record["stage"], stage);
        assert_eq!(record["node"], "w-1");
        let from = record["from"].as_str().unwrap();
        let to = record["to"].as_str().unwrap();
        assert_eq!((from.len(), to.len()), (30, 30));
        assert!(from.ends_with('Z') && to.ends_with('Z') && from <= to);
        let file = directory.join(format!("{stage}.json"));
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let sha = Command::new("sha256sum").arg(&file).output().unwrap();
        assert!(sha.status.success());
        let digest = String::from_utf8(sha.stdout).unwrap();
        assert_eq!(record["sha256"], digest.split_whitespace().next().unwrap());
    }
    let raw = std::fs::read_to_string(directory.join("pods.json")).unwrap();
    assert!(raw.contains("private payload"));
    assert!(!String::from_utf8_lossy(&out.stderr).contains("private payload"));
    for (stage, revision) in [("nodes-before", "1"), ("nodes-after", "3")] {
        let bytes = std::fs::read(directory.join(format!("{stage}.json"))).unwrap();
        let list: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(list["metadata"]["resourceVersion"], revision);
    }
    let receipt = std::fs::read(directory.join("reads.jsonl")).unwrap();
    let bodies = ["nodes-before", "pods", "nodes-after"]
        .map(|stage| std::fs::read(directory.join(format!("{stage}.json"))).unwrap());
    let decoded = boss_jobs::host_platform::capture::decode_collector_receipt(
        "w-1",
        &receipt,
        bodies.each_ref().map(Vec::as_slice),
    )
    .expect("the Rust decoder accepts the receipt the shell collector emitted");
    assert_eq!(decoded.node, "w-1");

    for (mode, diagnostic) in [
        ("denied", "read failed"),
        ("overflow", "response crossed the inventory byte limit"),
        (
            "diagnostic-overflow",
            "diagnostics crossed the inventory byte limit",
        ),
    ] {
        let out = capture("w-1", mode);
        assert_eq!(out.status.code(), Some(1), "{}", text(&out));
        assert!(out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains(diagnostic));
        assert!(!String::from_utf8_lossy(&out.stderr).contains("private error detail"));
        let calls = std::fs::read_to_string(work.join("calls")).unwrap();
        assert_eq!(
            calls.lines().collect::<Vec<_>>(),
            expected_calls.lines().take(2).collect::<Vec<_>>()
        );
    }
    let out = capture("w-1&other=query", "");
    assert_eq!(out.status.code(), Some(78), "{}", text(&out));
    assert!(std::fs::read(work.join("calls")).unwrap().is_empty());

    let diagnostic_files = std::fs::read_dir(&work)
        .unwrap()
        .map(|entry| entry.unwrap().path().join("pods.stderr"))
        .filter(|path| path.is_file())
        .collect::<Vec<_>>();
    assert!(diagnostic_files.iter().any(|path| {
        std::fs::read(path).unwrap() == b"private error detail\n"
            && std::fs::metadata(path).unwrap().permissions().mode() & 0o777 == 0o600
    }));
    assert!(
        diagnostic_files
            .iter()
            .any(|path| { std::fs::metadata(path).unwrap().len() == 65537 })
    );
}

fn scheduling_inventory() -> Value {
    let pod = |name: &str, assigned: bool| {
        json!({
            "metadata": {"namespace": "boss-dev", "name": name, "uid": format!("pod-{name}"),
                "creationTimestamp": "2026-11-23T11:00:00Z",
                "labels": {"app.kubernetes.io/part-of": "boss", "boss.dev/purpose": "isolated-build", "boss.dev/session": name},
                "ownerReferences": [{"kind": "Job", "name": name, "uid": format!("job-{name}"), "controller": true}]},
            "spec": {"nodeName": if assigned { "w-1" } else { "" },
                "affinity": {"nodeAffinity": {"requiredDuringSchedulingIgnoredDuringExecution": {
                    "nodeSelectorTerms": [{"matchExpressions": [{"key": "kubernetes.io/hostname", "operator": "In", "values": ["w-1"]}]}]}}}},
            "status": {"phase": "Pending", "conditions": [{"type": "PodScheduled", "status": if assigned { "True" } else { "False" },
                "reason": if assigned { "Scheduled" } else { "Unschedulable" },
                "lastTransitionTime": "2026-11-23T11:30:00Z", "message": "0/6 nodes: 1 Insufficient cpu, 1 Insufficient memory, 5 did not match node affinity"}]}
        })
    };
    json!({
        "node": {"kind": "Node", "metadata": {"name": "w-1", "uid": "node-w-1"}},
        "pods": {"kind": "PodList", "metadata": {"resourceVersion": "123"}, "items": [pod("dev-build-wait", false), pod("dev-build-init", true)]},
        "jobs": {"kind": "JobList", "metadata": {"resourceVersion": "124"}, "items": (["dev-build-wait", "dev-build-init"].map(|name| json!({
            "metadata": {"namespace": "boss-dev", "name": name, "uid": format!("job-{name}"),
                "labels": {"app.kubernetes.io/part-of": "boss", "boss.dev/purpose": "isolated-build", "boss.dev/session": name}}
        })))},
        "pvcs": {"kind": "PersistentVolumeClaimList", "metadata": {"resourceVersion": "125"}, "items": []},
        "pvs": {"kind": "PersistentVolumeList", "metadata": {"resourceVersion": "126"}, "items": []}
    })
}

fn scheduling_read(inventory: &Value, minutes: &str, end: &str) -> Output {
    use std::process::Stdio;
    let mut child = Command::new("python3")
        .arg(repo_root().join("infra/forge/pod-scheduling.py"))
        .args(["w-1", minutes, "2026-11-23T12:00:00Z", end])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start scheduling reader");
    boss_testing::feed_stdin(&mut child, inventory.to_string().as_bytes());
    child.wait_with_output().expect("reader exits")
}

/// Scheduling is a current Pod condition, not a retained Event or the
/// Pending phase of a gate whose init container is already running.
#[test]
fn pod_scheduling_observation_separates_current_capacity_from_running_init() {
    let output = scheduling_read(&scheduling_inventory(), "10", "2026-11-23T12:00:01Z");
    assert!(output.status.success(), "{}", text(&output));
    let observation: Value = serde_json::from_slice(&output.stdout).expect("typed observation");
    assert_eq!(
        observation["findings"].as_array().expect("findings").len(),
        1
    );
    assert_eq!(observation["findings"][0]["pod_uid"], "pod-dev-build-wait");
    assert_eq!(
        observation["findings"][0]["owner_uid"],
        "job-dev-build-wait"
    );
    assert_eq!(observation["findings"][0]["unscheduled_seconds"], 1800);
    assert_eq!(observation["placed"].as_array().unwrap().len(), 1);
    assert_eq!(observation["clock_source"], "forge-host-wall-clock");
    assert_eq!(observation["node_uid"], "node-w-1");
}

#[test]
fn pod_scheduling_observation_scopes_unknown_without_clearing_a_finding() {
    let node_terms = "/pods/items/0/spec/affinity/nodeAffinity/requiredDuringSchedulingIgnoredDuringExecution/nodeSelectorTerms";
    let cases = [
        (
            "/jobs/metadata/resourceVersion",
            Value::Null,
            "inventory",
            "jobs",
            Value::Null,
            Value::Null,
        ),
        (
            "/pods/items/0/metadata/ownerReferences/0/uid",
            json!("missing-controller"),
            "producer",
            "controller",
            Value::Null,
            Value::Null,
        ),
        (
            node_terms,
            json!([{}]),
            "producer",
            "node-intent",
            json!("job-dev-build-wait"),
            Value::Null,
        ),
        (
            "/pods/items/0/status/conditions",
            json!([]),
            "node",
            "scheduling",
            json!("job-dev-build-wait"),
            json!("w-1"),
        ),
    ];
    for (path, invalid, scope, stage, owner, intent) in cases {
        let mut inventory = scheduling_inventory();
        *inventory.pointer_mut(path).unwrap() = invalid;
        let out = scheduling_read(&inventory, "10", "2026-11-23T12:00:01Z");
        assert_eq!(out.status.code(), Some(1), "{path}: {}", text(&out));
        let row: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(row["status"], "unknown", "{row}");
        assert_eq!(row["unknown"]["scope"], scope, "{row}");
        assert_eq!(row["unknown"]["stage"], stage, "{row}");
        assert_eq!(row["unknown"]["owner_uid"], owner, "{row}");
        assert_eq!(row["unknown"]["node_intent"], intent, "{row}");
        assert!(row.get("findings").is_none(), "{row}");
    }

    // F1: the assignment of an unpinned worker does not establish intent.
    let mut unpinned = scheduling_inventory();
    unpinned["pods"]["items"][1]["spec"] = json!({"nodeName": "w-2"});
    // N1: a real PodList can outlast the exact Job it references.
    let mut orphaned = scheduling_inventory();
    orphaned["jobs"]["items"].as_array_mut().unwrap().remove(1);
    // N1: a producer with proven intent elsewhere can also be malformed.
    let mut foreign = scheduling_inventory();
    let foreign_terms = node_terms.replacen("/0/spec", "/1/spec", 1);
    foreign.pointer_mut(&foreign_terms).unwrap()[0]["matchExpressions"][0]["values"] =
        json!(["w-2"]);
    foreign["pods"]["items"][1]["spec"]["nodeName"] = json!("w-2");
    foreign["pods"]["items"][1]["status"]["conditions"] = json!([]);
    for (inventory, stage, owner, intent) in [
        (
            unpinned,
            "node-intent",
            json!("job-dev-build-init"),
            Value::Null,
        ),
        (orphaned, "controller", Value::Null, Value::Null),
        (
            foreign,
            "scheduling",
            json!("job-dev-build-init"),
            json!("w-2"),
        ),
    ] {
        let out = scheduling_read(&inventory, "10", "2026-11-23T12:00:01Z");
        assert_eq!(out.status.code(), Some(1), "{}", text(&out));
        let row: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(row["status"], "unknown", "{row}");
        assert_eq!(row["unknown"]["scope"], "producer", "{row}");
        assert_eq!(row["unknown"]["stage"], stage, "{row}");
        assert_eq!(row["unknown"]["pod_uid"], "pod-dev-build-init", "{row}");
        assert_eq!(row["unknown"]["owner_uid"], owner, "{row}");
        assert_eq!(row["unknown"]["node_intent"], intent, "{row}");
        // The other Pod is still beyond the threshold in the input. An
        // unread producer must never yield an empty or partial verdict.
        assert!(row.get("findings").is_none(), "{row}");
    }
}

#[test]
fn pod_scheduling_observation_refuses_unread_ambiguous_or_contradictory_evidence() {
    let cases = [
        ("/pods/items", Value::Null),
        ("/pods/kind", json!("List")),
        ("/pods/metadata/resourceVersion", json!("")),
        ("/pods/metadata/continue", json!("more")),
        ("/pods/metadata/continue", json!(false)),
        ("/jobs/metadata/resourceVersion", Value::Null),
        ("/node/metadata/name", json!("foreign")),
        ("/pods/items/0/metadata/uid", Value::Null),
        (
            "/pods/items/0/metadata/ownerReferences/0/uid",
            json!("reused-name-new-uid"),
        ),
        (
            "/pods/items/0/metadata/labels/boss.dev~1session",
            json!("other"),
        ),
        (
            "/jobs/items/0/metadata/labels/boss.dev~1purpose",
            json!("other"),
        ),
        (
            "/pods/items/0/spec/affinity/nodeAffinity/requiredDuringSchedulingIgnoredDuringExecution/nodeSelectorTerms",
            json!([{}]),
        ),
        ("/pods/items/0/status/conditions", json!([])),
        ("/pods/items/0/status/conditions/0/status", json!("Unknown")),
        ("/pods/items/0/status/conditions/0/reason", Value::Null),
        ("/pods/items/0/status/conditions/0/message", Value::Null),
        (
            "/pods/items/0/status/conditions/0/lastTransitionTime",
            json!("2026-11-23T12:01:00Z"),
        ),
        (
            "/pods/items/0/status/conditions/0/lastTransitionTime",
            json!("2026-11-23T10:00:00Z"),
        ),
        ("/pods/items/0/spec/nodeName", json!("w-1")),
    ];
    for (path, bad) in cases {
        let mut inventory = scheduling_inventory();
        // The continue field is omitted on a complete Kubernetes list.
        if path == "/pods/metadata/continue" {
            inventory["pods"]["metadata"]["continue"] = bad;
        } else {
            *inventory.pointer_mut(path).expect(path) = bad;
        }
        let out = scheduling_read(&inventory, "10", "2026-11-23T12:00:01Z");
        assert_eq!(out.status.code(), Some(1), "{path}: {}", text(&out));
        let unknown: Value = serde_json::from_slice(&out.stdout).expect("typed unknown");
        assert_eq!(unknown["status"], "unknown", "{path}: {unknown}");
        assert!(
            unknown.get("findings").is_none(),
            "not a zero finding verdict: {unknown}"
        );
    }
    let mut inventory = scheduling_inventory();
    let duplicate = inventory["pods"]["items"][0].clone();
    inventory["pods"]["items"]
        .as_array_mut()
        .unwrap()
        .push(duplicate);
    assert_eq!(
        scheduling_read(&inventory, "10", "2026-11-23T12:00:01Z")
            .status
            .code(),
        Some(1)
    );
    let mut inventory = scheduling_inventory();
    let duplicate = inventory["pods"]["items"][0]["status"]["conditions"][0].clone();
    inventory["pods"]["items"][0]["status"]["conditions"]
        .as_array_mut()
        .unwrap()
        .push(duplicate);
    assert_eq!(
        scheduling_read(&inventory, "10", "2026-11-23T12:00:01Z")
            .status
            .code(),
        Some(1)
    );
    assert_eq!(
        scheduling_read(&scheduling_inventory(), "10", "2026-11-23T11:59:59Z")
            .status
            .code(),
        Some(1)
    );
}

#[test]
fn pod_scheduling_observation_reads_current_cause_threshold_and_disappearance() {
    let mut inventory = scheduling_inventory();
    inventory["pods"]["items"][0]["status"]["conditions"][0]["lastTransitionTime"] =
        json!("2026-11-23T11:58:00Z");
    let at_bound = scheduling_read(&inventory, "10", "2026-11-23T12:00:01Z");
    let row: Value = serde_json::from_slice(&at_bound.stdout).unwrap();
    assert!(at_bound.status.success(), "{}", text(&at_bound));
    assert!(
        row["findings"].as_array().unwrap().is_empty(),
        "strictly beyond N: {row}"
    );
    let shorter = scheduling_read(&inventory, "1", "2026-11-23T12:00:01Z");
    let row: Value = serde_json::from_slice(&shorter.stdout).unwrap();
    assert!(shorter.status.success(), "{}", text(&shorter));
    assert_eq!(
        row["findings"].as_array().unwrap().len(),
        1,
        "N is caller data"
    );
    for message in [
        "node(s) didn't match Pod's node affinity/selector",
        "pod has unbound immediate PersistentVolumeClaims",
        "node(s) had untolerated taint",
        "preemption: No preemption victims found",
    ] {
        inventory["pods"]["items"][0]["status"]["conditions"][0]["message"] = json!(message);
        let out = scheduling_read(&inventory, "5", "2026-11-23T12:00:01Z");
        let row: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(out.status.success(), "{message}: {}", text(&out));
        assert!(row["findings"].as_array().unwrap().is_empty(), "{row}");
        assert_eq!(
            row["waiting"].as_array().unwrap().len(),
            1,
            "non-capacity wait remains visible"
        );
    }
    inventory["pods"]["items"] = json!([]);
    let out = scheduling_read(&inventory, "10", "2026-11-23T12:00:01Z");
    let row: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        row["findings"].as_array().unwrap().is_empty(),
        "a vanished Pod leaves no current finding"
    );
}

/// A builder's bound ends before dev-build retires the pod, or no
/// builder is ever a finding (backlog 43b9e416: 10 minutes against a
/// 300 s give-up). The two numbers live in two files that cannot share
/// one, so this reads both out of the source (CLAUDE.md 9a).
#[test]
fn a_builders_bound_is_below_the_wait_dev_build_gives_it() {
    let number = |path: &str, before: &str| -> u64 {
        let source = std::fs::read_to_string(repo_root().join(path)).unwrap();
        let mut found = source
            .lines()
            .filter_map(|l| l.trim().strip_prefix(before))
            .map(|n| n.trim().parse::<u64>().expect("a number of seconds"));
        let one = found
            .next()
            .unwrap_or_else(|| panic!("{path} has no line `{before}<n>`"));
        assert_eq!(found.next(), None, "{path} says `{before}` twice");
        one
    };
    let gives_up = number("infra/dev/dev-build.py", "deadline = time.monotonic() + ");
    let bound = number("infra/forge/pod-scheduling.py", "WORKER_BOUND_SECONDS = ");
    assert!(
        bound < gives_up,
        "a builder is a finding only past {bound} s and dev-build retires it at {gives_up} s"
    );
}

/// The builder's own bound caps the caller's; a gate, which nothing
/// retires at 300 s, keeps the caller's minutes. Every wait says the
/// bound it was judged by.
#[test]
fn pod_scheduling_observation_finds_a_builder_inside_the_wait_dev_build_gives_it() {
    let waited = |mut inventory: Value, since: &str| -> Value {
        inventory["pods"]["items"][0]["status"]["conditions"][0]["lastTransitionTime"] =
            json!(since);
        let out = scheduling_read(&inventory, "10", "2026-11-23T12:00:01Z");
        assert!(out.status.success(), "{}", text(&out));
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let builder = waited(scheduling_inventory(), "2026-11-23T11:57:59Z");
    assert_eq!(
        builder["findings"].as_array().unwrap().len(),
        1,
        "{builder}"
    );
    assert_eq!(builder["findings"][0]["category"], "worker");
    assert_eq!(builder["findings"][0]["bound_seconds"], 120);
    let within = waited(scheduling_inventory(), "2026-11-23T11:58:00Z");
    assert!(
        within["findings"].as_array().unwrap().is_empty(),
        "{within}"
    );
    let gate = waited(scheduling_gate_inventory(), "2026-11-23T11:57:59Z");
    assert!(gate["findings"].as_array().unwrap().is_empty(), "{gate}");
    assert_eq!(gate["waiting"][0]["bound_seconds"], 600);
    let gate = waited(scheduling_gate_inventory(), "2026-11-23T11:49:59Z");
    assert_eq!(gate["findings"].as_array().unwrap().len(), 1, "{gate}");
}

/// A pod the scheduler has not answered for yet carries no PodScheduled
/// condition, and a builder's stays absent while its volume is cut.
/// Sampled then, it made the whole observation unknown (backlog
/// 1be120bf); four of the five unknown readings among the 1,467 saved
/// from 2026-11-27 to 2026-12-13 named a pod with no condition. Inside
/// the bound it is named as too new to judge; past it, still unknown.
#[test]
fn pod_scheduling_observation_names_a_newborn_pod_and_does_not_read_unknown() {
    // The builder the fixture leaves unassigned, created at `created`
    // and not yet answered for. The sample runs 12:00:00 to 12:00:01.
    let newborn = |mut inventory: Value, created: &str| -> Value {
        let pod = &mut inventory["pods"]["items"][0];
        pod["metadata"]["creationTimestamp"] = json!(created);
        pod["status"]["conditions"] = json!([]);
        inventory
    };
    let read = |inventory: &Value| scheduling_read(inventory, "1", "2026-11-23T12:00:01Z");

    for (inventory, category) in [
        (scheduling_inventory(), "worker"),
        (scheduling_gate_inventory(), "gate"),
    ] {
        // The second age is the live shape: created between the sample's
        // start and the Pod read. The last one is the bound itself.
        for (created, age) in [
            ("2026-11-23T11:59:59Z", 1),
            ("2026-11-23T12:00:01Z", 0),
            ("2026-11-23T11:59:30Z", 30),
        ] {
            let out = read(&newborn(inventory.clone(), created));
            assert!(out.status.success(), "{category} {created}: {}", text(&out));
            let row: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(row["status"], "observed", "{row}");
            let too_new = row["too_new"].as_array().expect("too_new is listed");
            assert_eq!(too_new.len(), 1, "{row}");
            assert_eq!(too_new[0]["pod_uid"], "pod-dev-build-wait", "{row}");
            assert_eq!(too_new[0]["category"], category, "{row}");
            assert_eq!(too_new[0]["pod_scheduled"], Value::Null, "{row}");
            assert_eq!(too_new[0]["age_seconds"], age, "{row}");
            assert_eq!(too_new[0]["bound_seconds"], 30, "{row}");
            // Named once: neither a wait, a finding nor a placement.
            assert!(row["waiting"].as_array().unwrap().is_empty(), "{row}");
            assert!(row["findings"].as_array().unwrap().is_empty(), "{row}");
            assert_eq!(row["placed"].as_array().unwrap().len(), 1, "{row}");
        }
        // Past the bound, or created after the reads ended: unknown.
        for created in ["2026-11-23T11:59:29Z", "2026-11-23T12:00:02Z"] {
            let out = read(&newborn(inventory.clone(), created));
            assert_eq!(out.status.code(), Some(1), "{created}: {}", text(&out));
            let row: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(row["status"], "unknown", "{row}");
            assert_eq!(row["unknown"]["stage"], "scheduling", "{row}");
        }
    }

    // New is no excuse for evidence that contradicts itself: a condition
    // written twice, an assigned pod with none, an unread list. Nor is a
    // creation time nobody can read: it proves no age (backlog b0a70d7d).
    let condition = scheduling_inventory()["pods"]["items"][0]["status"]["conditions"][0].clone();
    for (path, value) in [
        (
            "/pods/items/0/status/conditions",
            json!([condition, condition]),
        ),
        ("/pods/items/0/spec/nodeName", json!("w-1")),
        ("/pods/items/0/status/phase", json!("Running")),
        ("/pods/items/0/status/conditions", json!("unread")),
        ("/pods/items/0/metadata/creationTimestamp", Value::Null),
        (
            "/pods/items/0/metadata/creationTimestamp",
            json!("yesterday"),
        ),
    ] {
        let mut bad = newborn(scheduling_inventory(), "2026-11-23T11:59:59Z");
        *bad.pointer_mut(path).unwrap() = value;
        let out = read(&bad);
        assert_eq!(out.status.code(), Some(1), "{path}: {}", text(&out));
    }

    // A newborn hides nobody: another pod past its bound is a finding.
    let mut beside = newborn(scheduling_inventory(), "2026-11-23T11:59:59Z");
    let waiting = scheduling_inventory()["pods"]["items"][0].clone();
    beside["pods"]["items"][1]["status"] = waiting["status"].clone();
    beside["pods"]["items"][1]["spec"] = waiting["spec"].clone();
    let out = read(&beside);
    assert!(out.status.success(), "{}", text(&out));
    let row: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(row["findings"][0]["pod_uid"], "pod-dev-build-init", "{row}");
    assert_eq!(row["too_new"][0]["pod_uid"], "pod-dev-build-wait", "{row}");

    // One on another node is that node's: this reading stays whole and
    // does not list it.
    let mut elsewhere = newborn(scheduling_inventory(), "2026-11-23T11:59:59Z");
    elsewhere["pods"]["items"][0]["spec"]["affinity"]["nodeAffinity"]["requiredDuringSchedulingIgnoredDuringExecution"]
        ["nodeSelectorTerms"][0]["matchExpressions"][0]["values"] = json!(["w-4"]);
    let out = read(&elsewhere);
    assert!(out.status.success(), "{}", text(&out));
    let row: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(row["too_new"], json!([]), "{row}");
}

/// A pod can be placed, and a Job can end, while the sample is being read
/// (backlog a95c79ec): the gate pod of request c19ca8c6 was placed five
/// seconds in, read as a broken clock, and raised an urgent alarm. Up to
/// the end of the reads is the sample's own window; past it is not.
#[test]
fn pod_scheduling_observation_takes_a_pod_placed_during_its_own_reads() {
    let at = |path: &str, when: &str| {
        let mut inventory = scheduling_inventory();
        *inventory.pointer_mut(path).unwrap() = json!(when);
        scheduling_read(&inventory, "1", "2026-11-23T12:00:05Z")
    };
    for (pod, listed) in [(1, "placed"), (0, "waiting")] {
        let path = format!("/pods/items/{pod}/status/conditions/0/lastTransitionTime");
        for when in ["2026-11-23T12:00:03Z", "2026-11-23T12:00:05Z"] {
            let out = at(&path, when);
            assert!(out.status.success(), "{listed} {when}: {}", text(&out));
            let row: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(row[listed].as_array().unwrap().len(), 1, "{row}");
            if listed == "waiting" {
                assert_eq!(row["findings"], json!([]), "{row}");
                assert_eq!(row["waiting"][0]["unscheduled_seconds"], 0, "{row}");
            }
        }
        let out = at(&path, "2026-11-23T12:00:06Z");
        assert_eq!(out.status.code(), Some(1), "{listed}: {}", text(&out));
        // Before the pod was made, it is still a contradiction.
        let out = at(&path, "2020-01-01T00:00:00Z");
        assert_eq!(out.status.code(), Some(1), "{listed}: {}", text(&out));
    }
    // A Job that ends during the reads is history, and one that ended
    // after them is a clock not to trust.
    for (when, code) in [("2026-11-23T12:00:05Z", 0), ("2026-11-23T12:00:06Z", 1)] {
        let mut inventory = scheduling_inventory();
        inventory["jobs"]["items"][1]["status"] = json!({"conditions": [
            {"type": "Complete", "status": "True", "lastTransitionTime": when}]});
        let out = scheduling_read(&inventory, "1", "2026-11-23T12:00:05Z");
        assert_eq!(out.status.code(), Some(code), "{when}: {}", text(&out));
        if code == 0 {
            let row: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(row["retained"].as_array().unwrap().len(), 1, "{row}");
        }
    }
}

/// Too new to judge is honest only while the pod is younger than every
/// bound a wait is judged by: the builder's, and the caller's smallest,
/// one minute. Past either, an unread pod could be an unread finding.
#[test]
fn a_newborn_pod_is_younger_than_every_bound_a_wait_is_judged_by() {
    let source =
        std::fs::read_to_string(repo_root().join("infra/forge/pod-scheduling.py")).unwrap();
    let number = |name: &str| -> u64 {
        source
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{name} = ")))
            .unwrap_or_else(|| panic!("pod-scheduling.py declares no {name}"))
            .parse()
            .expect("a number of seconds")
    };
    let newborn = number("NEWBORN_BOUND_SECONDS");
    assert!(newborn < 60 && newborn < number("WORKER_BOUND_SECONDS"));
}

#[test]
fn pod_scheduling_observation_does_not_report_a_finished_controllers_retained_pod() {
    for terminal in ["Complete", "Failed"] {
        let mut inventory = scheduling_inventory();
        inventory["jobs"]["items"][0]["status"] =
            json!({"conditions": [{"type": terminal, "status": "True"}]});
        let out = scheduling_read(&inventory, "10", "2026-11-23T12:00:01Z");
        assert!(out.status.success(), "{terminal}: {}", text(&out));
        let row: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(
            row["findings"].as_array().unwrap().is_empty(),
            "{terminal}: terminal Job leaves no ongoing capacity finding: {row}"
        );
    }
    let mut inventory = scheduling_inventory();
    inventory["jobs"]["items"][0]["metadata"]["deletionTimestamp"] = json!("2026-11-23T11:59:00Z");
    let out = scheduling_read(&inventory, "10", "2026-11-23T12:00:01Z");
    assert!(out.status.success(), "{}", text(&out));
    let row: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(row["findings"].as_array().unwrap().is_empty());
    for terminal in ["Complete", "Failed"] {
        let mut retry = scheduling_inventory();
        retry["jobs"]["items"][0]["status"] =
            json!({"failed": 1, "conditions": [{"type": terminal, "status": "False"}]});
        let out = scheduling_read(&retry, "10", "2026-11-23T12:00:01Z");
        assert!(out.status.success(), "{}", text(&out));
        let row: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(
            row["findings"].as_array().unwrap().len(),
            1,
            "failed-pod count and {terminal}=False are not a Job terminal"
        );
    }
    for path in ["/pods/items/0/metadata", "/jobs/items/0/metadata"] {
        let mut bad = scheduling_inventory();
        bad["jobs"]["items"][0]["status"] =
            json!({"conditions":[{"type":"Complete","status":"True"}]});
        bad.pointer_mut(path).unwrap()["deletionTimestamp"] = json!("unread");
        let out = scheduling_read(&bad, "10", "2026-11-23T12:00:01Z");
        assert_eq!(out.status.code(), Some(1), "{path}: {}", text(&out));
    }
    for (path, value) in [
        (
            "/jobs/items/0/status/conditions",
            json!([{"type":"Complete","status":"True"},{"type":"Complete","status":"True"}]),
        ),
        (
            "/jobs/items/0/status/conditions",
            json!([{"type":"Complete","status":"True"},{"type":"Failed","status":"True"}]),
        ),
        (
            "/jobs/items/0/status/conditions",
            json!([{"type":"Complete","status":"Unknown"}]),
        ),
        (
            "/jobs/items/0/status/conditions",
            json!([{"type":"Complete","status":"True","lastTransitionTime":"2026-11-23T12:01:00Z"}]),
        ),
        ("/pods/items/0/spec/nodeName", json!("w-1")),
        (
            "/pods/items/0/metadata/ownerReferences/0/uid",
            json!("other-controller"),
        ),
        (
            "/pods/items/0/status/conditions/0/lastTransitionTime",
            json!("2026-11-23T12:01:00Z"),
        ),
    ] {
        let mut bad = scheduling_inventory();
        bad["jobs"]["items"][0]["status"] =
            json!({"conditions":[{"type":"Complete","status":"True"}]});
        *bad.pointer_mut(path).unwrap() = value;
        let out = scheduling_read(&bad, "10", "2026-11-23T12:00:01Z");
        assert_eq!(
            out.status.code(),
            Some(1),
            "terminal must not bypass {path}: {}",
            text(&out)
        );
    }
}

fn scheduling_gate_inventory() -> Value {
    let mut inventory = scheduling_inventory();
    inventory["pods"]["items"][0]["metadata"]["labels"] = json!({"app": "gate-runner"});
    inventory["jobs"]["items"][0]["metadata"]["labels"] =
        json!({"app": "gate-runner", "boss.dev/packet": "38f51d29-1c2d-4de9-8cdc-088a89411a84"});
    inventory["pods"]["items"][0]["spec"]["volumes"] =
        json!([{"name": "gate-disk", "persistentVolumeClaim": {"claimName": "gate"}}]);
    inventory["pvcs"]["items"] = json!([{"metadata": {"name": "gate", "namespace": "boss-dev", "uid": "pvc-gate"}, "spec": {"volumeName": "gate-pv"}, "status": {"phase": "Bound"}}]);
    inventory["pvs"]["items"] = json!([{"metadata": {"name": "gate-pv", "uid": "pv-gate"}, "status": {"phase": "Bound"}, "spec": {
        "claimRef": {"namespace": "boss-dev", "name": "gate", "uid": "pvc-gate"},
        "nodeAffinity": {"required": {"nodeSelectorTerms": [{"matchExpressions": [{"key": "kubernetes.io/hostname", "operator": "In", "values": ["w-1"]}]}]}}
    }}]);
    inventory
}

#[test]
fn pod_scheduling_observation_binds_gate_intent_to_the_actual_volume_claim_uid() {
    let inventory = scheduling_gate_inventory();
    let out = scheduling_read(&inventory, "10", "2026-11-23T12:00:01Z");
    assert!(out.status.success(), "{}", text(&out));
    let row: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(row["findings"][0]["pvc_uid"], "pvc-gate");
    assert_eq!(row["findings"][0]["pv_uid"], "pv-gate");
    // The live read had this shape: phase Pending while the
    // judged gate init was running, PodScheduled=True and nodeName=w-1.
    let mut running = inventory.clone();
    running["pods"]["items"][0]["spec"]["nodeName"] = json!("w-1");
    running["pods"]["items"][0]["status"]["conditions"][0]["status"] = json!("True");
    running["pods"]["items"][0]["status"]["conditions"][0]["reason"] = json!("Scheduled");
    running["pods"]["items"][0]["status"]["initContainerStatuses"] =
        json!([{"name": "gate", "state": {"running": {"startedAt": "2026-11-23T11:40:19Z"}}}]);
    let out = scheduling_read(&running, "10", "2026-11-23T12:00:01Z");
    assert!(out.status.success(), "{}", text(&out));
    let row: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(row["findings"].as_array().unwrap().is_empty());
    assert_eq!(row["placed"].as_array().unwrap().len(), 2);
    for (path, value) in [
        ("/pvs/items/0/spec/claimRef/uid", json!("old-pvc")),
        ("/pvcs/items/0/status/phase", json!("Pending")),
        (
            "/pvs/items/0/spec/nodeAffinity/required/nodeSelectorTerms",
            json!([{}]),
        ),
    ] {
        let mut bad = inventory.clone();
        *bad.pointer_mut(path).unwrap() = value;
        let out = scheduling_read(&bad, "10", "2026-11-23T12:00:01Z");
        assert_eq!(out.status.code(), Some(1), "{path}: {}", text(&out));
    }
}

#[test]
fn pod_scheduling_observation_door_reads_unassigned_pods_without_writing() {
    let c = Cluster::new("scheduling-read");
    // Actual ordinary kubectl get reassembles List with an empty RV;
    // --raw preserves the API server's typed collection and cursor.
    c.state("kubectl-reassembles-lists", "");
    let mut inventory = scheduling_inventory();
    for pod in inventory["pods"]["items"].as_array_mut().unwrap() {
        pod["spec"]["affinity"]["nodeAffinity"]["requiredDuringSchedulingIgnoredDuringExecution"]
            ["nodeSelectorTerms"][0]["matchExpressions"][0]["values"] = json!(["w-3"]);
        if pod["spec"]["nodeName"] == "w-1" {
            pod["spec"]["nodeName"] = json!("w-3");
        }
    }
    for (resource, key) in [
        ("pods", "pods"),
        ("jobs", "jobs"),
        ("persistentvolumeclaims", "pvcs"),
        ("persistentvolumes", "pvs"),
    ] {
        c.state(
            &format!("inventory-{resource}.json"),
            &inventory[key].to_string(),
        );
    }
    write_exec(
        &c.dir.join("bin/date"),
        "#!/bin/sh\nprintf '2026-11-23T12:00:00Z\\n'\n",
    );
    let out = c.run("infra/forge/check-pod-scheduling.sh", &["w-3", "10"], &[]);
    assert!(out.status.success(), "{}", text(&out));
    let row: Value = serde_json::from_slice(&out.stdout).expect("typed observation stdout");
    assert_eq!(row["findings"][0]["pod_uid"], "pod-dev-build-wait");
    assert_eq!(row["node_uid"], "node-w-3");
    for path in [
        "/api/v1/namespaces/boss-dev/pods",
        "/apis/batch/v1/namespaces/boss-dev/jobs",
        "/api/v1/namespaces/boss-dev/persistentvolumeclaims",
        "/api/v1/persistentvolumes",
    ] {
        assert!(
            c.calls()
                .iter()
                .any(|call| call.starts_with(&format!("get --raw {path} "))),
            "canonical server collection {path}: {:?}",
            c.calls()
        );
    }
    assert!(
        !c.calls().iter().any(|call| call.contains("field-selector")),
        "unassigned Pods must remain visible"
    );
    assert!(c.writes().is_empty(), "GET-only: {:?}", c.calls());
    c.state("inventory-jobs.json", "{malformed");
    let out = c.run("infra/forge/check-pod-scheduling.sh", &["w-3", "10"], &[]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    let row: Value = serde_json::from_slice(&out.stdout).expect("typed unknown");
    assert_eq!(row["status"], "unknown");
    assert_eq!(
        row["unknown"],
        json!({"scope": "inventory", "stage": "jobs"})
    );
    c.state(
        "inventory-jobs.json",
        r#"{"kind":"JobList","metadata":{"resourceVersion":"1","resourceVersion":"2"},"items":[]}"#,
    );
    let out = c.run("infra/forge/check-pod-scheduling.sh", &["w-3", "10"], &[]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "duplicate original keys: {}",
        text(&out)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("duplicate JSON object key"));
    std::fs::remove_file(c.dir.join("state/inventory-jobs.json")).unwrap();
    let out = c.run("infra/forge/check-pod-scheduling.sh", &["w-3", "10"], &[]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "unread is not none: {}",
        text(&out)
    );
    let spec: Value = serde_json::from_str(
        &std::fs::read_to_string(repo_root().join("infra/ops/verbs/check-pod-scheduling.json"))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        spec["argv"],
        json!(["infra/forge/check-pod-scheduling.sh", "{1}", "{2}"])
    );
    assert_eq!(spec["hosts"], json!(["forge"]));
    // The ops door, shell precheck and parser share this bounded input
    // contract. Pin the unavoidable three readers to its registry row.
    let minutes = spec["params"][1]["pattern"].as_str().unwrap();
    let shell =
        std::fs::read_to_string(repo_root().join("infra/forge/check-pod-scheduling.sh")).unwrap();
    assert!(shell.contains(&format!("[[ \"$MINUTES\" =~ {minutes} ]]")));
    let body = minutes
        .strip_prefix('^')
        .unwrap()
        .strip_suffix('$')
        .unwrap();
    let parser =
        std::fs::read_to_string(repo_root().join("infra/forge/pod-scheduling.py")).unwrap();
    assert!(parser.contains(&format!("re.fullmatch(r\"{body}\", threshold)")));
}

const LABELS: &str = "infra/forge/node-labels.sh";
const PODS: &str = "infra/forge/node-pods.sh";
const PROBE: &str = "infra/forge/registry-probe.sh";
const MANIFEST: &str = "infra/forge/registry-probe.yaml";

/// The stand-in behind ops_kubectl's `sudo docker run … kubectl
/// --kubeconfig=/kc`. State under $STUB_STATE: `ip-<node>` its
/// InternalIP, `cp-<node>` a control-plane label, `unsched-<node>`
/// cordoned, `labels-<node>` extra labels as a JSON object, `taints-<node>`
/// a JSON array, `alloc-<node>` its status.allocatable as a JSON object
/// (`{}` for a Node that reports none), `pods-<node>` the pods on it (a JSON array; `podsfail`
/// makes the list fail), `job.json` the probe Job (made by the create, or
/// planted), `sent.yaml` what the create was handed, `polls` how often the
/// made Job was read. STUB_SCENARIO is the probe's life: ok | failed |
/// deadline | othernode | otherimage. STUB_DELETE: ok | refuse | noop.
const STUB: &str = r#"#!/bin/sh
case "$*" in
'-n docker image inspect '*|'-n docker create '*|'-n docker rm '*) exit 0 ;;
'-n docker container inspect '*) exit 1 ;;
esac
S="$STUB_STATE"
while [ $# -gt 0 ]; do
    case "$1" in --kubeconfig=/kc) shift; break ;; esac
    shift
done
printf '%s\n' "$*" >> "$STUB_ARGV"
scenario="${STUB_SCENARIO:-ok}"
polls=0
[ -f "$S/polls" ] && polls=$(cat "$S/polls")
finished() { [ "$polls" -gt 1 ]; }
collection() {
    if [ -f "$S/kubectl-reassembles-lists" ]; then
        jq '.apiVersion = "v1" | .kind = "List" | .metadata = {"resourceVersion":""}' "$S/inventory-$1.json"
    else
        cat "$S/inventory-$1.json"
    fi
}
DIGEST=sha256:cdeda0da2cd6896023cc5f96505bc94a699a989dff2bfc3e2008ab92eab1e93a
node_json() {
    n="$1"
    [ -f "$S/ip-$n" ] || { echo "Error from server (NotFound): nodes \"$n\" not found" >&2; exit 1; }
    labels='{"kubernetes.io/hostname":"'"$n"'","kubernetes.io/os":"linux"}'
    [ -f "$S/labels-$n" ] && labels=$(printf '%s' "$labels" | jq -c --argjson x "$(cat "$S/labels-$n")" '. + $x')
    [ -f "$S/cp-$n" ] && labels=$(printf '%s' "$labels" | jq -c '. + {"node-role.kubernetes.io/control-plane":""}')
    spec='{}'
    [ -f "$S/unsched-$n" ] && spec='{"unschedulable":true}'
    [ -f "$S/taints-$n" ] && spec=$(printf '%s' "$spec" | jq -c --argjson t "$(cat "$S/taints-$n")" '.taints = $t')
    alloc='{"cpu":"8","memory":"65240244Ki","pods":"110"}'
    [ -f "$S/alloc-$n" ] && alloc=$(cat "$S/alloc-$n")
    jq -n -c --arg n "$n" --argjson l "$labels" --argjson s "$spec" --arg ip "$(cat "$S/ip-$n")" --argjson a "$alloc" '{kind:"Node",metadata:{name:$n,uid:("node-"+$n),labels:$l},spec:$s,
        status:{addresses:[{type:"InternalIP",address:$ip}],allocatable:$a,
            conditions:[{type:"Ready",status:"True",reason:"KubeletReady"}],
            nodeInfo:{kubeletVersion:"v1.36.2",osImage:"Talos (v1.13.8)",kernelVersion:"6.18.42-talos",containerRuntimeVersion:"containerd://2.1.4"}}}'
}
case "$1" in
get)
    case "$2" in
    node) node_json "$3"; exit 0 ;;
    --raw)
        case "$3" in
        /api/v1/namespaces/boss-dev/pods) cat "$S/inventory-pods.json" ;;
        /apis/batch/v1/namespaces/boss-dev/jobs) cat "$S/inventory-jobs.json" ;;
        /api/v1/namespaces/boss-dev/persistentvolumeclaims) cat "$S/inventory-persistentvolumeclaims.json" ;;
        /api/v1/persistentvolumes) cat "$S/inventory-persistentvolumes.json" ;;
        '/api/v1/pods?fieldSelector=spec.nodeName%3D'*)
            [ -f "$S/podsfail" ] && { echo 'Error from server (Forbidden): pods is forbidden' >&2; exit 1; }
            n=${3##*%3D}
            if [ -f "$S/pod-list-$n" ]; then
                cat "$S/pod-list-$n"
            else
                printf '{"apiVersion":"v1","kind":"PodList","metadata":{"resourceVersion":"98765"},"items":%s}\n' "$(cat "$S/pods-$n" 2>/dev/null || echo '[]')"
            fi ;;
        /api/v1/nodes/*/proxy/stats/summary?only_cpu_and_memory=true)
            n=$(printf '%s\n' "$3" | sed 's#^/api/v1/nodes/\([^/]*\)/.*#\1#')
            [ -f "$S/summary-$n" ] || { echo 'Error from server (ServiceUnavailable): the kubelet did not answer' >&2; exit 1; }
            cat "$S/summary-$n" ;;
        *) echo "stub: unsupported raw collection $3" >&2; exit 2 ;;
        esac; exit $? ;;
    jobs|persistentvolumeclaims|persistentvolumes)
        collection "$2"; exit $? ;;
    job)
        [ "$3" = registry-probe ] || { echo "stub: get job $3" >&2; exit 2; }
        [ -f "$S/job.json" ] || exit 0
        if [ -f "$S/made" ]; then
            polls=$((polls + 1)); echo "$polls" > "$S/polls"
            cond='[]'
            if finished; then
                case "$scenario" in
                failed) cond='[{"type":"Failed","status":"True","reason":"BackoffLimitExceeded","message":"Job has reached the specified backoff limit"}]' ;;
                deadline) cond='[{"type":"Failed","status":"True","reason":"DeadlineExceeded","message":"Job was active longer than specified deadline"}]' ;;
                *) cond='[{"type":"Complete","status":"True"}]' ;;
                esac
            fi
            jq --argjson c "$cond" '.status.conditions = $c' "$S/job.json"
        else
            cat "$S/job.json"
        fi
        exit 0 ;;
    pods)
        case "$*" in
        "get pods -n boss-dev -o json "*) collection pods; exit $? ;;
        *"--field-selector spec.nodeName="*)
            [ -f "$S/podsfail" ] && { echo 'Error from server (Forbidden): pods is forbidden' >&2; exit 1; }
            n=$(printf '%s\n' "$*" | sed -n 's/.*spec\.nodeName=\([^ ]*\).*/\1/p')
            printf '{"kind":"List","items":%s}\n' "$(cat "$S/pods-$n" 2>/dev/null || echo '[]')"; exit 0 ;;
        *"-l batch.kubernetes.io/controller-uid=6f1e9b99-0000-4000-8000-0000000000aa "*)
            printf '{"kind":"List","items":[{"metadata":{"name":"registry-probe-old11","creationTimestamp":"2026-11-12T02:40:00Z"},"spec":{"nodeName":"w-2"},"status":{"phase":"Succeeded","containerStatuses":[{"name":"probe","imageID":"x","state":{"terminated":{"exitCode":0}}}]}}]}\n'
            exit 0 ;;
        *"-l batch.kubernetes.io/controller-uid=6f1e9b99-0000-4000-8000-0000000000ae "*)
            on=w-3; [ "$scenario" = othernode ] && on=w-2
            id="reg.test/david/alpine-k8s@$DIGEST"
            [ "$scenario" = otherimage ] && id="reg.test/david/alpine-k8s@sha256:0000000000000000000000000000000000000000000000000000000000000000"
            if [ "$scenario" = deadline ]; then items='[]'
            elif ! finished; then items='[{"metadata":{"name":"registry-probe-x7k2p"},"spec":{"nodeName":"'"$on"'"},"status":{"phase":"Pending"}}]'
            else
                ec=0; ph=Succeeded
                [ "$scenario" = failed ] && { ec=1; ph=Failed; }
                items='[{"metadata":{"name":"registry-probe-x7k2p","creationTimestamp":"2026-11-12T17:00:00Z"},"spec":{"nodeName":"'"$on"'"},"status":{"phase":"'"$ph"'","containerStatuses":[{"name":"probe","imageID":"'"$id"'","state":{"terminated":{"exitCode":'"$ec"'}}}]}}]'
            fi
            printf '{"kind":"List","items":%s}\n' "$items"; exit 0 ;;
        *) echo "stub: pods by another selector: $*" >&2; exit 2 ;;
        esac ;;
    events)
        printf '{"kind":"List","items":[{"reason":"Pulling","message":"Pulling image \\"reg.test/david/alpine-k8s:1.33.3@%s\\"","lastTimestamp":"2026-11-12T17:00:01Z"},{"reason":"Pulled","message":"Successfully pulled image \\"reg.test/david/alpine-k8s:1.33.3@%s\\" in 2.1s (2.1s including waiting). Image size: 61234567 bytes.","lastTimestamp":"2026-11-12T17:00:03Z"}]}\n' "$DIGEST" "$DIGEST"
        exit 0 ;;
    esac ;;
create)
    case "$*" in
    "create -f - -n boss-dev -o json "*) ;;
    *) echo "stub: a create that is not the manifest on stdin into boss-dev: $*" >&2; exit 2 ;;
    esac
    cat > "$S/sent.yaml"
    if [ -f "$S/job.json" ]; then
        echo 'Error from server (AlreadyExists): jobs.batch "registry-probe" already exists' >&2
        exit 1
    fi
    printf '{"kind":"Job","metadata":{"name":"registry-probe","namespace":"boss-dev","uid":"6f1e9b99-0000-4000-8000-0000000000ae"},"status":{}}\n' > "$S/job.json"
    touch "$S/made"
    cat "$S/job.json"; exit 0 ;;
logs)
    case "$2" in
    registry-probe-old11) printf 'registry-probe: ran on node w-2, pod registry-probe-old11, as uid 65534: Alpine Linux v3.22\n' ;;
    registry-probe-x7k2p)
        on=w-3; [ "$scenario" = othernode ] && on=w-2
        printf 'registry-probe: ran on node %s, pod registry-probe-x7k2p, as uid 65534: Alpine Linux v3.22\n' "$on" ;;
    *) echo "stub: logs of $2" >&2; exit 2 ;;
    esac
    exit 0 ;;
delete)
    case "$*" in
    "delete --raw /apis/batch/v1/namespaces/boss-dev/jobs/registry-probe -f - "*) ;;
    *) echo "stub: a delete that is not the probe Job by its path: $*" >&2; exit 2 ;;
    esac
    cat > "$S/delete-body.json"
    want=$(jq -r .metadata.uid "$S/job.json")
    have=$(jq -r .preconditions.uid "$S/delete-body.json")
    if [ "${STUB_DELETE:-ok}" = refuse ] || [ "$have" != "$want" ]; then
        echo "Error from server (Conflict): Precondition failed: UID in precondition: $have, UID in object meta: $want" >&2
        exit 1
    fi
    [ "${STUB_DELETE:-ok}" = noop ] || rm -f "$S/job.json" "$S/made" "$S/polls"
    echo '{"kind":"Status","status":"Success"}'
    exit 0 ;;
esac
echo "stub: unexpected kubectl call: $*" >&2
exit 2
"#;

fn needs_tools() {
    for tool in ["jq", "curl"] {
        let ok = Command::new(tool)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
        assert!(
            ok,
            "join_a_node_verbs_sh: no {tool} on this box — the gate image has it, and a \
             test that cannot run must fail, never pass by returning early"
        );
    }
}

struct Cluster {
    dir: PathBuf,
}

fn node(id: &str, address: &str, role: &str, notes: Option<&str>) -> Value {
    json!({
        "id": id, "label": id, "address": address, "role": role, "roles": [],
        "cpu": 8, "memory_gb": 63, "disk_gb": 447, "notes": notes, "retired": false
    })
}

impl Cluster {
    /// The estate of 2026-11-12: a control plane, w-2, and w-3 — the
    /// data node, whose registry row declares boss.dev/purpose=database.
    fn new(name: &str) -> Self {
        needs_tools();
        let dir = scratch_dir(name);
        std::fs::create_dir_all(dir.join("bin")).expect("bin");
        std::fs::create_dir_all(dir.join("state")).expect("state");
        write_exec(&dir.join("bin/sudo"), STUB);
        write_exec(&dir.join("bin/sleep"), "#!/bin/sh\nexit 0\n");
        let c = Cluster { dir };
        write_file(
            &c.dir.join("nodes.json"),
            &json!({"data": [
                node("forge", "10.20.0.15", "forge", None),
                node("cp-1", "10.20.0.11", "talos-control-plane", None),
                node("w-2", "10.20.0.16", "talos-worker", Some("Utility worker (boss.dev/purpose=utility).")),
                node("w-3", "10.20.0.17", "talos-worker", Some("THE DATA NODE (boss.dev/purpose=database), design 3c475a19.")),
            ]})
            .to_string(),
        );
        for (n, ip) in [
            ("cp-1", "10.20.0.11"),
            ("w-2", "10.20.0.16"),
            ("w-3", "10.20.0.17"),
        ] {
            c.state(&format!("ip-{n}"), ip);
        }
        c.state("cp-cp-1", "");
        c.state("labels-w-3", r#"{"boss.dev/purpose":"database"}"#);
        c.state("labels-w-2", r#"{"boss.dev/purpose":"utility"}"#);
        c
    }

    fn state(&self, file: &str, body: &str) {
        write_file(&self.dir.join("state").join(file), body);
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.dir.join("state").join(file)).unwrap_or_default()
    }

    fn has(&self, file: &str) -> bool {
        self.dir.join("state").join(file).exists()
    }

    fn run(&self, script: &str, args: &[&str], env: &[(&str, &str)]) -> Output {
        let path = format!(
            "{}:{}",
            self.dir.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut c = Command::new("bash");
        c.arg(repo_root().join(script))
            .args(args)
            .env("PATH", path)
            .env_remove("HOME")
            .env_remove("BOSS_JOBS_URL")
            .env("BOSS_SOR_ENV", self.dir.join("absent-sor.env"))
            .env(
                "BOSS_ESTATE_NODES_URL",
                format!("file://{}", self.dir.join("nodes.json").display()),
            )
            .env("BOSS_FORGE_REGISTRY_HOST", "reg.test")
            .env("BOSS_OPS_DIR", self.dir.join("boss-ops"))
            .env("STUB_ARGV", self.dir.join("argv"))
            .env("STUB_STATE", self.dir.join("state"));
        for (k, v) in env {
            c.env(k, v);
        }
        c.output().expect("the script runs")
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("argv"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn writes(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter(|l| !l.starts_with("get ") && !l.starts_with("logs "))
            .collect()
    }
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn verb(name: &str) -> Value {
    let p = repo_root().join(format!("infra/ops/verbs/{name}.json"));
    let body = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    serde_json::from_str(&body).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// The lines of `out` the registry-probe verb's `effect` matches, judged
/// by the runner's own engine (jq's `test`).
fn effect_lines(out: &str) -> Vec<String> {
    let re = verb("registry-probe")["effect"]
        .as_str()
        .expect("registry-probe declares an `effect`")
        .to_string();
    out.lines()
        .filter(|line| {
            let o = Command::new("jq")
                .args([
                    "-n",
                    "--arg",
                    "re",
                    &re,
                    "--arg",
                    "l",
                    line,
                    "$l | test($re)",
                ])
                .output()
                .expect("jq runs");
            assert!(o.status.success(), "jq judges {re:?}: {o:?}");
            String::from_utf8_lossy(&o.stdout).trim() == "true"
        })
        .map(str::to_string)
        .collect()
}

// ------------------------------------------------------------ node-labels

#[test]
fn node_labels_prints_every_label_and_compares_the_declared_purpose() {
    let c = Cluster::new("labels-ok");
    c.state(
        "taints-w-3",
        r#"[{"key":"boss.dev/data","value":"postgres","effect":"NoSchedule"}]"#,
    );
    let o = c.run(LABELS, &["w-3"], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    for line in [
        "label boss.dev/purpose=database",
        "label kubernetes.io/hostname=w-3",
        "label kubernetes.io/os=linux",
        "taint boss.dev/data=postgres:NoSchedule",
        "declared: boss.dev/purpose=database (the estate registry's row for w-3, its notes)",
        "carried: boss.dev/purpose=database (the Node's label)",
        "node-labels: w-3 — 3 label(s), 1 taint(s); boss.dev/purpose declared database, carried database: AGREES",
    ] {
        assert!(out.contains(line), "missing {line:?}:\n{out}");
    }
    assert!(out.contains("kubelet v1.36.2"), "{out}");
    // Sorted, so two reads of one node print the same text.
    let labels: Vec<&str> = out.lines().filter(|l| l.starts_with("label ")).collect();
    let mut sorted = labels.clone();
    sorted.sort();
    assert_eq!(labels, sorted);
    assert!(c.writes().is_empty(), "READ-ONLY: {:?}", c.calls());
}

#[test]
fn node_labels_says_when_the_node_and_the_registry_disagree() {
    let c = Cluster::new("labels-disagree");
    c.state("labels-w-3", r#"{"boss.dev/purpose":"utility"}"#);
    let out = text(&c.run(LABELS, &["w-3"], &[]));
    assert!(
        out.contains("boss.dev/purpose declared database, carried utility: DISAGREES"),
        "{out}"
    );
    c.state("labels-w-3", "{}");
    let out = text(&c.run(LABELS, &["w-3"], &[]));
    assert!(
        out.contains("boss.dev/purpose declared database, carried none: DISAGREES"),
        "{out}"
    );
    // A control plane may be READ; its registry row declares no purpose.
    let out = text(&c.run(LABELS, &["cp-1"], &[]));
    assert!(
        out.contains("boss.dev/purpose declared none, carried none: UNDECLARED"),
        "{out}"
    );
}

#[test]
fn node_labels_refuses_what_the_registry_does_not_declare_a_talos_node() {
    let c = Cluster::new("labels-bound");
    for (args, want) in [
        (vec!["w-9"], "holds 0 node(s) with id 'w-9'"),
        (vec!["forge"], "not a Talos node"),
        (vec!["W-3"], "one lowercase DNS label"),
        (vec!["w-3", "w-2"], "usage"),
    ] {
        let o = c.run(LABELS, &args, &[]);
        assert_eq!(o.status.code(), Some(78), "{args:?}: {}", text(&o));
        assert!(text(&o).contains(want), "{args:?}: {}", text(&o));
    }
}

// -------------------------------------------------------------- node-pods

#[test]
fn node_pods_lists_namespace_name_phase_and_image_of_every_pod_on_the_node() {
    let c = Cluster::new("pods-ok");
    c.state(
        "pods-w-3",
        &json!([
            {"metadata": {"name": "cilium-q2x8z", "namespace": "kube-system",
                "ownerReferences": [{"kind": "DaemonSet", "name": "cilium", "controller": true}]},
             "spec": {"nodeName": "w-3",
                "initContainers": [{"name": "config", "image": "quay.io/cilium/cilium:v1.18.1"}],
                "containers": [{"name": "agent", "image": "quay.io/cilium/cilium:v1.18.1"}]},
             "status": {"phase": "Running"}},
            {"metadata": {"name": "registry-probe-x7k2p", "namespace": "boss-dev",
                "ownerReferences": [{"kind": "Job", "name": "registry-probe", "controller": true}]},
             "spec": {"nodeName": "w-3",
                "containers": [{"name": "probe", "image": "reg.test/david/alpine-k8s:1.33.3"}]},
             "status": {"phase": "Succeeded"}},
            {"metadata": {"name": "engine-image-ei-1", "namespace": "longhorn-system",
                "ownerReferences": [{"kind": "DaemonSet", "name": "engine-image-ei", "controller": true}]},
             "spec": {"nodeName": "w-3",
                "containers": [{"name": "a", "image": "longhornio/longhorn-engine:v1.9.1"},
                               {"name": "b", "image": "longhornio/longhorn-share-manager:v1.9.1"}]},
             "status": {"phase": "Running"}}
        ])
        .to_string(),
    );
    let o = c.run(PODS, &["w-3"], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let pods: Vec<&str> = out.lines().filter(|l| l.starts_with("pod ")).collect();
    assert_eq!(
        pods,
        vec![
            "pod boss-dev/registry-probe-x7k2p Succeeded image reg.test/david/alpine-k8s:1.33.3 owner Job registry-probe",
            "pod kube-system/cilium-q2x8z Running image quay.io/cilium/cilium:v1.18.1 init quay.io/cilium/cilium:v1.18.1 owner DaemonSet cilium",
            "pod longhorn-system/engine-image-ei-1 Running image longhornio/longhorn-engine:v1.9.1,longhornio/longhorn-share-manager:v1.9.1 owner DaemonSet engine-image-ei",
        ],
        "{out}"
    );
    assert!(
        out.contains("node-pods: w-3 — 3 pod(s): 2 Running, 1 Succeeded"),
        "{out}"
    );
    // The read is the API server's own filter on the node, never a scan.
    assert!(
        c.calls()
            .iter()
            .any(|l| l.starts_with("get --raw /api/v1/pods?fieldSelector=spec.nodeName%3Dw-3 ")),
        "{:?}",
        c.calls()
    );
    assert!(c.writes().is_empty(), "READ-ONLY: {:?}", c.calls());
}

#[test]
fn node_pods_never_answers_none_for_a_node_it_could_not_read() {
    let c = Cluster::new("pods-unread");
    // A node with nothing on it says so ...
    let o = c.run(PODS, &["w-2"], &[]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(
        text(&o).contains("node-pods: w-2 — 0 pod(s): none"),
        "{}",
        text(&o)
    );
    // ... a list that failed is not an empty node ...
    c.state("podsfail", "");
    let o = c.run(PODS, &["w-2"], &[]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(text(&o).contains("CANNOT ANSWER"), "{}", text(&o));
    // ... and a node the cluster does not hold is not an empty one either:
    // a wrong target answers `0 pods` through a field selector.
    let c = Cluster::new("pods-nonode");
    std::fs::remove_file(c.dir.join("state/ip-w-3")).expect("rm");
    let o = c.run(PODS, &["w-3"], &[]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(text(&o).contains("not found"), "{}", text(&o));
}

#[test]
fn node_pods_requires_the_native_list_cut_before_reporting_allocation() {
    let c = Cluster::new("pods-allocation-cut");
    let complete = json!({
        "apiVersion": "v1", "kind": "PodList",
        "metadata": {"resourceVersion": "98765", "continue": "", "remainingItemCount": 0},
        "items": []
    });
    c.state("pod-list-w-3", &complete.to_string());
    let output = c.run(PODS, &["w-3"], &[]);
    let text_output = text(&output);
    assert!(output.status.success(), "{text_output}");
    let record = |s: &str| -> Value {
        let row = s
            .lines()
            .find_map(|line| line.strip_prefix("pod-allocation-v1 "))
            .expect("one typed allocation record");
        serde_json::from_str(row).expect("typed allocation")
    };
    assert_eq!(record(&text_output)["pod_resource_version"], "98765");

    let assert_unknown = |body: &str| {
        c.state("pod-list-w-3", body);
        let output = c.run(PODS, &["w-3"], &[]);
        let stdout = text(&output);
        assert_eq!(output.status.code(), Some(1), "{body:?}: {stdout}");
        let row = record(&stdout);
        assert_eq!(row["status"], "unknown", "{body:?}: {row}");
        assert!(row.get("allocated").is_none(), "{body:?}: {row}");
        assert!(!stdout.contains("allocated cpu "), "{body:?}: {stdout}");
    };
    assert_unknown("");
    assert_unknown("   \n");
    assert_unknown(&format!("{complete}\n{complete}"));

    for (field, value) in [
        ("/kind", json!("List")),
        ("/apiVersion", json!("v2")),
        ("/metadata/resourceVersion", json!("")),
        ("/metadata/continue", json!("cursor")),
        ("/metadata/continue", Value::Null),
        ("/metadata/remainingItemCount", json!(4)),
    ] {
        let mut list = complete.clone();
        *list.pointer_mut(field).expect("fixture field") = value;
        assert_unknown(&list.to_string());
    }
    assert!(c.writes().is_empty(), "READ-ONLY: {:?}", c.calls());
}

/// THE ALLOCATED BLOCK (backlog 2b7c78f8). On 2026-11-21 builders were
/// refused `Insufficient cpu` on w-1 while the record said it had room,
/// and nothing the pod could reach printed what held the box: node-pods
/// listed pods with no requests, and `kubectl describe node`'s Allocated
/// resources block is a read of the Node the dev pod is forbidden. The
/// pods fixture is the live shapes of that afternoon: a gate pod (the
/// postgres NATIVE sidecar, restartPolicy Always, beside the gate init
/// container, then the receipt container), a dev-build worker (worker +
/// its database, and a non-sidecar init), Longhorn's instance manager, a
/// DaemonSet pod with no requests, and a Succeeded gate the scheduler no
/// longer counts.
#[test]
fn node_pods_prints_each_pods_effective_request_and_the_nodes_allocated_block() {
    let c = Cluster::new("pods-requests");
    c.state(
        "alloc-w-3",
        r#"{"cpu":"31800m","memory":"65240244Ki","pods":"110"}"#,
    );
    let req = |cpu: &str, mem: &str| json!({"requests": {"cpu": cpu, "memory": mem}});
    c.state(
        "pods-w-3",
        &json!([
            {"metadata": {"name": "gate-aa", "namespace": "boss-dev"},
             "spec": {"nodeName": "w-3",
                "initContainers": [
                    {"name": "postgres", "image": "pg", "restartPolicy": "Always", "resources": req("250m", "3Gi")},
                    {"name": "gate", "image": "ci", "resources": req("4", "8Gi")}],
                "containers": [{"name": "receipt", "image": "ci", "resources": req("100m", "256Mi")}]},
             "status": {"phase": "Pending"}},
            {"metadata": {"name": "dev-build-bb", "namespace": "boss-dev"},
             "spec": {"nodeName": "w-3",
                "initContainers": [{"name": "seed", "image": "ci", "resources": req("1", "512Mi")}],
                "containers": [
                    {"name": "worker", "image": "ci", "resources": req("2", "4Gi")},
                    {"name": "postgres", "image": "pg", "resources": req("500m", "1Gi")}]},
             "status": {"phase": "Running"}},
            {"metadata": {"name": "instance-manager-1", "namespace": "longhorn-system"},
             "spec": {"nodeName": "w-3",
                "containers": [{"name": "im", "image": "lh", "resources": {"requests": {"cpu": "3840m"}}}]},
             "status": {"phase": "Running"}},
            {"metadata": {"name": "cilium-envoy-1", "namespace": "kube-system"},
             "spec": {"nodeName": "w-3", "containers": [{"name": "envoy", "image": "envoy"}]},
             "status": {"phase": "Running"}},
            {"metadata": {"name": "gate-old", "namespace": "boss-dev"},
             "spec": {"nodeName": "w-3",
                "initContainers": [{"name": "gate", "image": "ci", "resources": req("4", "8Gi")}],
                "containers": [{"name": "receipt", "image": "ci"}]},
             "status": {"phase": "Succeeded"}}
        ])
        .to_string(),
    );
    let o = c.run(PODS, &["w-3"], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let requests: Vec<&str> = out.lines().filter(|l| l.starts_with("requests ")).collect();
    assert_eq!(
        requests,
        vec![
            "requests boss-dev/gate-aa Pending cpu 4.25 memory 11Gi",
            "requests longhorn-system/instance-manager-1 Running cpu 3.84 memory 0Gi",
            "requests boss-dev/dev-build-bb Running cpu 2.5 memory 5Gi",
            "requests kube-system/cilium-envoy-1 Running cpu 0 memory 0Gi",
        ],
        "largest CPU first; the Succeeded gate holds nothing: {out}"
    );
    let allocated: Vec<&str> = out
        .lines()
        .filter(|l| l.starts_with("allocated "))
        .collect();
    assert_eq!(
        allocated,
        vec![
            "allocated cpu 10.59 of 31.8 allocatable (33%) on 4 pod(s)",
            "allocated memory 16Gi of 62.22Gi allocatable (25%)",
        ],
        "{out}"
    );
    // The closing count stays the last line, as join-a-node reads it.
    assert!(
        out.contains("node-pods: w-3 — 5 pod(s): 1 Pending, 3 Running, 1 Succeeded"),
        "{out}"
    );
    assert!(c.writes().is_empty(), "READ-ONLY: {:?}", c.calls());
}

#[test]
fn node_pods_binds_allocation_evidence_to_the_exact_pod_and_controller() {
    let c = Cluster::new("pods-allocation-evidence");
    let pod = json!({
        "metadata": {
            "name": "gate-aa", "namespace": "boss-dev", "uid": "pod-uid-a",
            "ownerReferences": [
                {"kind": "Job", "name": "gate-aa", "uid": "job-uid-a", "controller": true}
            ]
        },
        "spec": {"nodeName": "w-3", "containers": [
            {"name": "gate", "image": "ci",
             "resources": {"requests": {"cpu": "4251m", "memory": "11Gi"}}}
        ]},
        "status": {"phase": "Pending"}
    });
    let read = |pods: Value| {
        c.state("pods-w-3", &pods.to_string());
        let out = c.run(PODS, &["w-3"], &[]);
        let output = text(&out);
        assert!(out.status.success(), "{output}");
        let records = output
            .lines()
            .filter_map(|line| line.strip_prefix("pod-allocation-v1 "))
            .collect::<Vec<_>>();
        assert_eq!(records.len(), 1, "{output}");
        let row: Value = serde_json::from_str(records[0]).expect("typed allocation record");
        (row, output)
    };

    let mut terminated = pod.clone();
    terminated["metadata"]["uid"] = json!("pod-uid-done");
    terminated["metadata"]["name"] = json!("gate-old");
    terminated["status"]["phase"] = json!("Succeeded");
    let (row, output) = read(json!([pod, terminated]));
    assert_eq!(row["status"], "read");
    assert_eq!(row["node"], "w-3");
    assert_eq!(row["node_uid"], "node-w-3");
    assert_eq!(
        row["allocated"],
        json!({"cpu_cores": 4.251, "memory_bytes": 11811160064_u64})
    );
    assert_eq!(
        row["allocatable"],
        json!({"cpu_cores": 8, "memory_bytes": 66806009856_u64})
    );
    let start = row["observed_from"].as_str().unwrap();
    let end = row["observed_to"].as_str().unwrap();
    assert!(
        start.ends_with('Z') && end.ends_with('Z') && start <= end,
        "{row}"
    );
    assert_eq!(
        row["pods"],
        json!([{
            "namespace":"boss-dev","name":"gate-aa","pod_uid":"pod-uid-a","phase":"Pending",
            "controller":{"kind":"Job","name":"gate-aa","uid":"job-uid-a"},
            "request":{"cpu_cores":4.251,"memory_bytes":11811160064_u64}
        }])
    );
    assert!(output.contains("requests boss-dev/gate-aa Pending cpu 4.25 memory 11Gi"));

    let mut duplicate = pod.clone();
    duplicate["metadata"]["name"] = json!("gate-replaced");
    let (row, output) = read(json!([pod, duplicate]));
    assert_eq!(row["status"], "unknown");
    assert!(row.get("pods").is_none(), "{row}");
    assert!(output.contains("requests boss-dev/gate-aa Pending cpu 4.25 memory 11Gi"));

    let mut unread_controller = pod.clone();
    unread_controller["metadata"]["ownerReferences"][0]["uid"] = Value::Null;
    let (row, _) = read(json!([unread_controller]));
    assert_eq!(row["status"], "unknown");
    assert!(row.get("allocated").is_none(), "{row}");

    let mut wrong_node = pod.clone();
    wrong_node["spec"]["nodeName"] = json!("w-2");
    let (row, _) = read(json!([wrong_node]));
    assert_eq!(row["status"], "unknown");
    assert!(row.get("pods").is_none(), "{row}");

    // A clock command can fail after writing a plausible timestamp.
    write_exec(
        &c.dir.join("bin/date"),
        "#!/bin/sh\nprintf '%s\\n' 2026-11-30T12:34:56Z\nexit 1\n",
    );
    let (row, output) = read(json!([pod]));
    assert_eq!(row["status"], "unknown");
    assert_eq!(row["reason"], "forge sample clock is unreadable");
    assert_eq!(row["observed_from"], Value::Null);
    assert_eq!(row["observed_to"], Value::Null);
    assert!(row.get("pods").is_none(), "{row}");
    assert!(output.contains("requests boss-dev/gate-aa Pending cpu 4.25 memory 11Gi"));
    assert!(c.writes().is_empty(), "READ-ONLY: {:?}", c.calls());
}

/// The dev-build worker pods of `node_pods_prints_each_pods_effective_request…`,
/// as the kubelet's /stats/summary reports them one hour into a build.
fn use_fixture(c: &Cluster) {
    let req = |cpu: &str, mem: &str| json!({"requests": {"cpu": cpu, "memory": mem}});
    c.state(
        "pods-w-3",
        &json!([
            {"metadata": {"name": "gate-aa", "namespace": "boss-dev"},
             "spec": {"nodeName": "w-3",
                "initContainers": [
                    {"name": "postgres", "image": "pg", "restartPolicy": "Always", "resources": req("250m", "3Gi")},
                    {"name": "gate", "image": "ci", "resources": req("4", "8Gi")}],
                "containers": [{"name": "receipt", "image": "ci", "resources": req("100m", "256Mi")}]},
             "status": {"phase": "Pending"}},
            {"metadata": {"name": "dev-build-bb", "namespace": "boss-dev"},
             "spec": {"nodeName": "w-3",
                "containers": [
                    {"name": "worker", "image": "ci", "resources": req("2", "4Gi")},
                    {"name": "postgres", "image": "pg", "resources": req("500m", "1Gi")}]},
             "status": {"phase": "Running"}},
            {"metadata": {"name": "instance-manager-1", "namespace": "longhorn-system"},
             "spec": {"nodeName": "w-3",
                "containers": [{"name": "im", "image": "lh", "resources": {"requests": {"cpu": "3840m"}}}]},
             "status": {"phase": "Running"}},
            {"metadata": {"name": "cilium-envoy-1", "namespace": "kube-system"},
             "spec": {"nodeName": "w-3", "containers": [{"name": "envoy", "image": "envoy"}]},
             "status": {"phase": "Running"}},
            {"metadata": {"name": "gate-old", "namespace": "boss-dev"},
             "spec": {"nodeName": "w-3",
                "containers": [{"name": "receipt", "image": "ci", "resources": req("4", "8Gi")}]},
             "status": {"phase": "Succeeded"}}
        ])
        .to_string(),
    );
}

fn pod_use(name: &str, ns: &str, start: &str, now_nano: u64, total_nano: u64, ws: u64) -> Value {
    json!({"podRef": {"name": name, "namespace": ns, "uid": format!("uid-{name}")},
           "startTime": start,
           "cpu": {"time": "2026-11-27T20:00:00Z", "usageNanoCores": now_nano,
                   "usageCoreNanoSeconds": total_nano},
           "memory": {"time": "2026-11-27T20:00:00Z", "workingSetBytes": ws,
                      "rssBytes": ws / 2}})
}

/// THE USE BESIDE THE REQUEST (backlog 3469d336). A dev-build worker
/// asks 2.5 vCPU and 5Gi, and w-1 admits four of them by that request,
/// but nothing ever read what a worker USES: node-pods printed requests
/// only, and the kubelet's /stats/summary — the one source the forge's
/// door can read — was read for disks and the stack, never for workers.
/// So beside each request the verb prints the kubelet's own reading:
/// CPU now, CPU averaged since the pod started (the cumulative core
/// seconds over its age), and the working set now. A working set is not
/// a peak, and the header says so rather than let a reader take it for
/// one.
#[test]
fn node_pods_prints_each_pods_use_beside_its_request() {
    let c = Cluster::new("pods-use");
    c.state(
        "alloc-w-3",
        r#"{"cpu":"31800m","memory":"65240244Ki","pods":"110"}"#,
    );
    use_fixture(&c);
    c.state(
        "summary-w-3",
        &json!({"node": {"nodeName": "w-3", "cpu": {"time": "2026-11-27T20:00:00Z"}},
        "pods": [
            // one hour at 0.85 cores on average, 1.2 now, 2.25Gi
            pod_use("dev-build-bb", "boss-dev", "2026-11-27T19:00:00Z",
                    1_200_000_000, 3_060_000_000_000, 2_415_919_104),
            // a week and 20 hours at 0.04
            pod_use("instance-manager-1", "longhorn-system", "2026-11-20T00:00:00Z",
                    50_000_000, 27_072_000_000_000, 536_870_912),
            pod_use("cilium-envoy-1", "kube-system", "2026-11-27T19:30:00Z",
                    10_000_000, 18_000_000_000, 42_949_673),
            // finished: the scheduler counts it no more, nor does this block
            pod_use("gate-old", "boss-dev", "2026-11-27T18:00:00Z",
                    0, 9_000_000_000_000, 1_073_741_824)
        ]})
        .to_string(),
    );
    let o = c.run(PODS, &["w-3"], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains(
            "== use on w-3 (the kubelet's /stats/summary at 2026-11-27T20:00:00Z: CPU now and \
             averaged since the pod started; memory is the working set now, not a peak) =="
        ),
        "{out}"
    );
    let uses: Vec<&str> = out.lines().filter(|l| l.starts_with("uses ")).collect();
    assert_eq!(
        uses,
        vec![
            "uses boss-dev/gate-aa Pending unread — the kubelet holds no reading for this pod; its request is cpu 4.25 memory 11Gi",
            "uses longhorn-system/instance-manager-1 Running cpu now 0.05 avg 0.04 request 3.84 memory now 0.5Gi request 0Gi",
            "uses boss-dev/dev-build-bb Running cpu now 1.2 avg 0.85 request 2.5 memory now 2.25Gi request 5Gi",
            "uses kube-system/cilium-envoy-1 Running cpu now 0.01 avg 0.01 request 0 memory now 0.04Gi request 0Gi",
        ],
        "the requests' order; an unread pod is unread, never zero: {out}"
    );
    assert!(
        out.contains(
            "used cpu now 1.26 of 6.34 requested, memory now 2.79Gi of 5Gi requested, on 3 of 4 pod(s) read"
        ),
        "the sums compare like with like — the read pods' use with the read pods' request: {out}"
    );
    assert!(
        c.calls().iter().any(|l| l.starts_with(
            "get --raw /api/v1/nodes/w-3/proxy/stats/summary?only_cpu_and_memory=true "
        )),
        "{:?}",
        c.calls()
    );
    // The closing count stays stdout's last line, as join-a-node reads it.
    assert!(
        String::from_utf8_lossy(&o.stdout)
            .trim_end()
            .ends_with("node-pods: w-3 — 5 pod(s): 1 Pending, 3 Running, 1 Succeeded"),
        "{out}"
    );
    assert!(c.writes().is_empty(), "READ-ONLY: {:?}", c.calls());
}

#[test]
fn node_pods_qualifies_sample_identity_and_preserves_each_source_timestamp() {
    let c = Cluster::new("pod-sample-identity");
    c.state("alloc-w-3", r#"{"cpu":"32","memory":"64Gi","pods":"110"}"#);
    let cases = [
        (
            "good",
            json!("uid-good"),
            json!("uid-good"),
            json!("2026-11-27T20:00:02.123456789Z"),
        ),
        (
            "recreated",
            json!("new-uid"),
            json!("old-uid"),
            json!("2026-11-27T20:00:02Z"),
        ),
        (
            "no-summary-uid",
            json!("uid-a"),
            Value::Null,
            json!("2026-11-27T20:00:02Z"),
        ),
        (
            "no-pod-uid",
            Value::Null,
            json!("uid-b"),
            json!("2026-11-27T20:00:02Z"),
        ),
        ("bad-clock", json!("uid-c"), json!("uid-c"), json!("unread")),
        ("no-clock", json!("uid-d"), json!("uid-d"), Value::Null),
        (
            "ambiguous",
            json!("uid-e"),
            json!("uid-e"),
            json!("2026-11-27T20:00:02Z"),
        ),
    ];
    let mut pods = Vec::new();
    let mut samples = Vec::new();
    for (name, api_uid, summary_uid, memory_time) in cases {
        pods.push(json!({
            "metadata": {"name": name, "namespace": "boss-dev", "uid": api_uid,
                         "labels": {"boss.dev/purpose": "isolated-build"}},
            "spec": {"nodeName": "w-3", "containers": [{"name":"worker","image":"ci"}]},
            "status": {"phase": "Running"}
        }));
        let mut sample = pod_use("unused", "boss-dev", "2026-11-27T19:00:00Z", 1, 30, 40);
        sample["podRef"]["name"] = json!(name);
        sample["podRef"]["uid"] = summary_uid;
        sample["memory"]["time"] = memory_time;
        if name == "ambiguous" {
            samples.push(sample.clone());
        }
        samples.push(sample);
    }
    c.state("pods-w-3", &json!(pods).to_string());
    c.state(
        "summary-w-3",
        &json!({"node": {"nodeName": "w-3"}, "pods": samples}).to_string(),
    );
    let o = c.run(PODS, &["w-3"], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let records: Vec<Value> = out
        .lines()
        .filter_map(|line| line.strip_prefix("pod-sample-v1 "))
        .map(|record| serde_json::from_str(record).unwrap())
        .collect();
    assert_eq!(
        records,
        vec![json!({
            "node": "w-3", "namespace": "boss-dev", "name": "good", "uid": "uid-good",
            "cpu": {"time": "2026-11-27T20:00:00Z", "usageNanoCores": 1},
            "memory": {"time": "2026-11-27T20:00:02.123456789Z", "workingSetBytes": 40}
        })],
        "{out}"
    );
    assert_eq!(
        out.lines().filter(|l| l.starts_with("uses ")).count(),
        7,
        "{out}"
    );
    assert!(c.writes().is_empty(), "{:?}", c.calls());
}

/// No evidence is not a pass, and no evidence is not a zero: a kubelet
/// that did not answer, or a summary for another node, prints the use
/// block as unread — no `uses` line and no sum — while the requests the
/// API server answered stand, so join-a-node's read of the pods is not
/// failed by a kubelet it does not need.
#[test]
fn node_pods_never_reads_an_unread_kubelet_as_no_use() {
    let c = Cluster::new("pods-use-unread");
    use_fixture(&c);
    let o = c.run(PODS, &["w-3"], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(out.contains("== use on w-3 (unread) =="), "{out}");
    assert!(
        out.contains("the kubelet did not answer"),
        "names why: {out}"
    );
    assert!(!out.lines().any(|l| l.starts_with("uses ")), "{out}");
    assert!(!out.contains("used cpu"), "{out}");
    assert!(
        out.contains("requests boss-dev/dev-build-bb Running cpu 2.5 memory 5Gi"),
        "{out}"
    );

    let c = Cluster::new("pods-use-othernode");
    use_fixture(&c);
    c.state(
        "summary-w-3",
        &json!({"node": {"nodeName": "w-2"}, "pods": []}).to_string(),
    );
    let o = c.run(PODS, &["w-3"], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(out.contains("== use on w-3 (unread) =="), "{out}");
    assert!(out.contains("did not read back as w-3's summary"), "{out}");
    assert!(!out.lines().any(|l| l.starts_with("uses ")), "{out}");

    // An answer with no document in it: jq-1.6's `jq -e` passes one
    // (infra/lib/jq.sh), so the guard asks whether there is a document.
    let c = Cluster::new("pods-use-empty");
    use_fixture(&c);
    c.state("summary-w-3", "  \n");
    let o = c.run(PODS, &["w-3"], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(out.contains("== use on w-3 (unread) =="), "{out}");
    assert!(!out.lines().any(|l| l.starts_with("uses ")), "{out}");
}

#[test]
fn retained_node_pod_reads_summarize_worker_samples_without_counting_unread() {
    let c = Cluster::new("worker-sample-window");
    let pod = "dev-build-1234567890abcdef-12345";
    let job = "dev-build-1234567890abcdef";
    let mut pods: Value = json!([{
        "metadata": {"name": pod, "namespace": "boss-dev",
                     "ownerReferences": [{"kind": "Job", "name": job}]},
        "spec": {"nodeName": "w-3", "containers": [{"name": "builder", "image": "ci"}]},
        "status": {"phase": "Running"}
    }, {
        "metadata": {"name": "other", "namespace": "boss-dev"},
        "spec": {"nodeName": "w-3", "containers": [{"name": "other", "image": "unrelated"}]},
        "status": {"phase": "Running"}
    }]);
    c.state("pods-w-3", &pods.to_string());
    c.state("alloc-w-3", r#"{"cpu":"32","memory":"64Gi","pods":"110"}"#);
    let scratch = scratch_dir("worker-samples-retained-reads");
    let mut paths = Vec::new();
    for (idx, (at, metrics)) in [
        ("2026-11-27T20:00:00Z", Some((500_000_000, 1_073_741_824))),
        ("2026-11-27T20:15:00Z", None),
        ("2026-11-27T20:30:00Z", Some((1_500_000_000, 3_221_225_472))),
        ("2026-11-27T21:00:00Z", Some((0, 0))),
        ("2026-11-27T22:00:00Z", None),
    ]
    .into_iter()
    .enumerate()
    {
        let mut samples = vec![pod_use("other", "boss-dev", at, 9_000_000_000, 0, 0)];
        if let Some((cpu, memory)) = metrics {
            let mut use_row = pod_use(pod, "boss-dev", "2026-11-27T19:00:00Z", cpu, 0, memory);
            use_row["cpu"]["time"] = json!(at);
            samples.push(use_row);
        }
        if idx == 3 {
            pods[0]["metadata"]["ownerReferences"][0]["kind"] = json!("ReplicaSet");
            c.state("pods-w-3", &pods.to_string());
        }
        let node = if idx == 4 { "w-2" } else { "w-3" };
        c.state(
            "summary-w-3",
            &json!({"node": {"nodeName": node, "cpu": {"time": at}}, "pods": samples}).to_string(),
        );
        let result = c.run(PODS, &["w-3"], &[]);
        assert!(result.status.success(), "{}", text(&result));
        let path = scratch.join(format!("read-{idx}.json"));
        let packet = json!({"id":format!("deadbeef-0000-4000-8000-{idx:012}"),
            "kind":"ops-request", "status":"closed", "simulated":false,
            "metadata":{"host":"forge", "verb":"node-pods", "args":["w-3"]},
            "steps":[{"spec_slug":"execute","status":"completed",
                "metadata":{"exit_code":"0","disposition":"answered",
                    "executed":{"host":"forge", "verb":"node-pods",
                        "argv":["/forge/infra/forge/node-pods.sh", "w-3"]},
                    "output":String::from_utf8(result.stdout).unwrap()}}]});
        write_file(&path, &packet.to_string());
        paths.push(path);
    }
    let output = Command::new("python3")
        .arg(repo_root().join("infra/forge/summarize-worker-samples.py"))
        .arg("w-3")
        .args(paths.iter().rev())
        .arg(&paths[0])
        .output()
        .expect("run offline worker sample reader");
    assert!(output.status.success(), "{}", text(&output));
    let observed: Value = serde_json::from_slice(&output.stdout).expect("summary JSON");
    let workers = observed["workers"].as_array().expect("worker rows");
    assert_eq!(workers.len(), 1);
    assert_eq!(workers[0]["pod"], format!("boss-dev/{pod}"));
    assert_eq!(workers[0]["job"], job);
    assert_eq!(workers[0]["samples_read"], 2);
    assert_eq!(workers[0]["samples_unread"], 1);
    assert_eq!(workers[0]["cpu_sample_mean_cores"], 1.0);
    assert_eq!(workers[0]["cpu_sample_p95_cores"], 1.5);
    assert_eq!(workers[0]["working_set_sample_max_gib"], 3.0);
    assert_eq!(workers[0]["working_set_sample_p95_gib"], 3.0);
    assert_eq!(observed["largest_snapshot_interval_seconds"], 1800.0);
    assert_eq!(observed["snapshot_span_seconds"], 3600.0);
    let unread = observed["unread_inputs"].as_array().expect("unread inputs");
    assert_eq!(unread.len(), 2);
    assert_eq!(
        unread[0]["reason"],
        "kubelet summary unread or absent in this record"
    );
    assert_eq!(unread[1]["reason"], "duplicate ops-request");
    assert_eq!(observed["sizing_verdict"], "unqualified");
    let pod_samples = observed["pod_sample_records"].as_array().unwrap();
    assert_eq!(pod_samples.len(), 5);
    assert!(pod_samples.iter().all(|row| row["status"] == "missing"));
}

#[test]
fn retained_node_pod_reads_keep_typed_identity_and_source_clocks() {
    let scratch = scratch_dir("worker-samples-typed-records");
    let first = json!({
        "node": "w-3", "namespace": "boss-dev",
        "name": "dev-build-1234567890abcdef-12345",
        "uid": "11111111-1111-4111-8111-111111111111",
        "cpu": {"time": "2026-11-27T19:59:59.123456789Z", "usageNanoCores": 0},
        "memory": {"time": "2026-11-27T19:59:58.987654321Z", "workingSetBytes": 1073741824}
    });
    let mut next = first.clone();
    next["uid"] = json!("22222222-2222-4222-8222-222222222222");
    let mut wrong_node = first.clone();
    wrong_node["node"] = json!("w-2");
    let mut invalid_count = first.clone();
    invalid_count["cpu"]["usageNanoCores"] = json!(true);
    let mut invalid_time = first.clone();
    invalid_time["memory"]["time"] = json!("2026-11-31T20:00:00Z");

    let row = |sample: &Value| format!("pod-sample-v1 {sample}");
    let cases = [
        (row(&first), "read"),
        (row(&next), "read"),
        (format!("{}\n{}", row(&first), row(&first)), "unread"),
        (row(&wrong_node), "unread"),
        (row(&invalid_count), "unread"),
        (row(&invalid_time), "unread"),
        (
            row(&first).replacen(r#""node":"w-3""#, r#""node":"w-2","node":"w-3""#, 1),
            "unread",
        ),
        (
            "pod samples unread — isolated worker census exceeds 32 rows".to_owned(),
            "unread",
        ),
    ];
    let mut paths = Vec::new();
    for (idx, (rows, _)) in cases.iter().enumerate() {
        let at = if idx == 1 {
            "an unread time".to_owned()
        } else {
            format!("2026-11-27T20:0{idx}:00Z")
        };
        let output = format!(
            "== use on w-3 (the kubelet's /stats/summary at {at}: CPU now) ==\n\
             {rows}\n\
             node-pods: w-3 — 1 pod(s): Running\n"
        );
        let packet = json!({
            "id": format!("deadbeef-0000-4000-9000-{idx:012}"), "kind": "ops-request",
            "status": "closed", "simulated": false,
            "metadata": {"host": "forge", "verb": "node-pods", "args": ["w-3"]},
            "steps": [{"spec_slug": "execute", "status": "completed", "metadata": {
                "exit_code": "0", "disposition": "answered", "output": output,
                "executed": {"host": "forge", "verb": "node-pods", "argv": ["node-pods.sh", "w-3"]}
            }}]
        });
        let path = scratch.join(format!("typed-{idx}.json"));
        write_file(&path, &packet.to_string());
        paths.push(path);
    }
    let output = Command::new("python3")
        .arg(repo_root().join("infra/forge/summarize-worker-samples.py"))
        .arg("w-3")
        .args(paths.iter().rev())
        .output()
        .expect("run offline worker sample reader");
    assert!(output.status.success(), "{}", text(&output));
    let observed: Value = serde_json::from_slice(&output.stdout).expect("summary JSON");
    let records = observed["pod_sample_records"]
        .as_array()
        .expect("typed records");
    assert_eq!(records.len(), cases.len());
    for (idx, (record, (_, status))) in records.iter().zip(cases).enumerate() {
        assert_eq!(
            record["request"],
            format!("deadbeef-0000-4000-9000-{idx:012}")
        );
        assert_eq!(record["status"], status);
        if status == "unread" {
            assert_eq!(record["samples"], json!([]));
            assert!(record["reason"].as_str().is_some_and(|why| !why.is_empty()));
        }
    }
    assert_eq!(records[0]["samples"], json!([first]));
    assert_eq!(records[1]["samples"], json!([next]));
    assert_eq!(
        observed["unread_inputs"][0]["request"],
        records[1]["request"]
    );
    assert_eq!(observed["sizing_verdict"], "unqualified");
}

#[test]
fn retained_worker_samples_correlate_only_with_unique_exact_run_receipts() {
    let scratch = scratch_dir("worker-samples-run-identity");
    let run = "deadbeef-0000-4000-8000-000000000001";
    let request = "deadbeef-0000-4000-8000-000000000002";
    let pod_uid = "11111111-1111-4111-8111-111111111111";
    let other_uid = "22222222-2222-4222-8222-222222222222";
    let session = "dev-build-1234567890abcdef";
    let pod = format!("{session}-12345");
    let source_head = "1111111111111111111111111111111111111111";
    let mut worker = json!({
        "id": run, "kind": "agent-run", "simulated": false,
        "metadata": {"profile": "reviewer", "worker_session": {
            "schema": 1, "run": run, "session": session, "node": "w-1",
            "source_head": source_head, "native": {
                "job": session, "job_uid": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
                "pod": pod, "pod_uid": pod_uid, "source_head": source_head
            }
        }}
    });
    let typed = |name: &str, uid: &str| {
        json!({
            "node": "w-1", "namespace": "boss-dev", "name": name, "uid": uid,
            "cpu": {"time": "2026-11-29T16:29:18Z", "usageNanoCores": 0},
            "memory": {"time": "2026-11-29T16:29:17Z", "workingSetBytes": 1024}
        })
    };
    let sample_path = scratch.join("samples.json");
    let save_sample_at = |path: &Path, request: &str, sample: &Value| {
        let packet = json!({
            "id": request, "kind": "ops-request", "status": "closed", "simulated": false,
            "metadata": {"host": "forge", "verb": "node-pods", "args": ["w-1"]},
            "steps": [{"spec_slug": "execute", "status": "completed", "metadata": {
                "exit_code": "0", "disposition": "answered",
                "executed": {"host": "forge", "verb": "node-pods",
                             "argv": ["node-pods.sh", "w-1"]},
                "output": format!("pod-sample-v1 {sample}\nnode-pods: w-1 — 1 pod(s): Running\n")
            }}]
        });
        write_file(path, &packet.to_string());
    };
    let save_samples = |sample: &Value| save_sample_at(&sample_path, request, sample);
    let worker_path = scratch.join("run.json");
    let read = |paths: &[&Path], extra: &[&Path]| {
        let mut command = Command::new("python3");
        command.arg(repo_root().join("infra/forge/summarize-worker-samples.py"));
        for path in paths {
            command.arg("--worker-run").arg(path);
        }
        let output = command
            .arg("w-1")
            .arg(&sample_path)
            .args(extra)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output));
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    write_file(&worker_path, &worker.to_string());
    save_samples(&typed(&pod, pod_uid));
    let joined = read(&[&worker_path], &[]);
    assert_eq!(
        joined["worker_identity"]["points"][0],
        json!({
            "request": request, "pod_uid": pod_uid, "status": "matched",
            "run": run, "session": session, "job_uid": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"
        })
    );
    assert_eq!(joined["sizing_verdict"], "unqualified");
    assert_eq!(
        joined["pod_sample_records"][0]["samples"][0],
        typed(&pod, pod_uid)
    );

    let second_path = scratch.join("second.json");
    let third_path = scratch.join("third.json");
    let mut second = typed(&pod, pod_uid);
    second["cpu"] = json!({"time": "2026-11-29T16:29:19.000000001Z", "usageNanoCores": 4});
    second["memory"]["time"] = json!("2026-11-29T16:29:17.0Z");
    save_sample_at(
        &second_path,
        "deadbeef-0000-4000-8000-000000000003",
        &second,
    );
    let mut third = second.clone();
    third["cpu"]["usageNanoCores"] = json!(5);
    third["memory"] = json!({"time": "2026-11-29T16:29:19.500000001Z", "workingSetBytes": 2048});
    save_sample_at(&third_path, "deadbeef-0000-4000-8000-000000000004", &third);
    let series = read(&[&worker_path], &[&third_path, &second_path]);
    assert_eq!(
        series["worker_identity"]["coverage"],
        json!([{
            "run": run, "pod_uid": pod_uid, "profile": "reviewer",
            "cpu": {"source_times": 1, "conflicting_times": 1, "observed_span_seconds": 0.0, "largest_interval_seconds": null},
            "memory": {"source_times": 2, "conflicting_times": 0, "observed_span_seconds": 2.500000001, "largest_interval_seconds": 2.500000001}
        }])
    );
    assert_eq!(series["sizing_verdict"], "unqualified");

    let duplicate = read(&[&worker_path, &worker_path], &[]);
    assert_eq!(
        duplicate["worker_identity"]["points"][0]["status"],
        "ambiguous"
    );
    assert!(
        duplicate["worker_identity"]["points"][0]
            .get("run")
            .is_none()
    );
    assert_eq!(duplicate["worker_identity"]["coverage"], json!([]));

    save_samples(&typed(&pod, other_uid));
    let reused_name = read(&[&worker_path], &[]);
    assert_eq!(
        reused_name["worker_identity"]["points"][0]["status"],
        "unmatched"
    );
    save_samples(&typed(&format!("{session}-12346"), pod_uid));
    let mismatch = read(&[&worker_path], &[]);
    assert_eq!(
        mismatch["worker_identity"]["points"][0]["status"],
        "mismatch"
    );

    save_samples(&typed(&pod, pod_uid));
    worker["metadata"]["worker_session"]["run"] = json!(request);
    write_file(&worker_path, &worker.to_string());
    let invalid = read(&[&worker_path], &[]);
    assert_eq!(invalid["worker_identity"]["points"][0]["status"], "unread");
    assert_eq!(
        invalid["worker_identity"]["unread_inputs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(invalid["sizing_verdict"], "unqualified");
}

/// No evidence is not a pass: a Node that reports no allocatable, or a
/// request the reader cannot parse, is CANNOT ANSWER — never a sum that
/// silently counted it as nothing.
#[test]
fn node_pods_cannot_answer_an_allocation_it_could_not_read() {
    let c = Cluster::new("pods-noalloc");
    c.state("alloc-w-3", "{}");
    let o = c.run(PODS, &["w-3"], &[]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(
        text(&o).contains("CANNOT ANSWER — the Node w-3 reports no allocatable"),
        "{}",
        text(&o)
    );
    let c = Cluster::new("pods-badqty");
    c.state(
        "pods-w-3",
        &json!([{"metadata": {"name": "odd", "namespace": "x"},
            "spec": {"nodeName": "w-3", "containers": [{"name": "c", "image": "i",
                "resources": {"requests": {"cpu": "two"}}}]},
            "status": {"phase": "Running"}}])
        .to_string(),
    );
    let o = c.run(PODS, &["w-3"], &[]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(text(&o).contains("CANNOT ANSWER"), "{}", text(&o));
    assert!(text(&o).contains("two"), "names the quantity: {}", text(&o));
}

// --------------------------------------------------------- registry-probe

fn documents(rel: &str) -> Vec<Value> {
    let text = std::fs::read_to_string(repo_root().join(rel))
        .unwrap_or_else(|e| panic!("read {rel}: {e}"));
    yaml_serde::Deserializer::from_str(&text)
        .map(|d| Value::deserialize(d).unwrap_or_else(|e| panic!("{rel} parses as YAML: {e}")))
        .collect()
}

#[test]
fn the_probe_is_one_named_bounded_job_pinned_to_one_worker_that_must_pull() {
    let docs = documents(MANIFEST);
    assert_eq!(docs.len(), 1, "{MANIFEST} declares exactly one object");
    let job = &docs[0];
    assert_eq!(job["kind"], "Job");
    // A FIXED name: the API server refuses a second probe while one stands.
    assert_eq!(job["metadata"]["name"], "registry-probe");
    assert_eq!(job["metadata"]["namespace"], "boss-dev");
    assert_eq!(job["spec"]["backoffLimit"], 0);
    assert!(
        job["spec"]["activeDeadlineSeconds"]
            .as_u64()
            .is_some_and(|s| s > 0 && s <= 300),
        "{}",
        job["spec"]["activeDeadlineSeconds"]
    );
    assert_eq!(job["spec"]["ttlSecondsAfterFinished"], 3600);
    let pod = &job["spec"]["template"]["spec"];
    assert_eq!(pod["restartPolicy"], "Never");
    assert_eq!(pod["automountServiceAccountToken"], false);
    assert!(pod["volumes"].is_null(), "no volume: {pod}");
    assert!(pod["initContainers"].is_null());
    let exprs = pod["affinity"]["nodeAffinity"]["requiredDuringSchedulingIgnoredDuringExecution"]
        ["nodeSelectorTerms"][0]["matchExpressions"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(exprs.contains(&json!({"key": "kubernetes.io/hostname", "operator": "In", "values": ["$REGISTRY_PROBE_NODE"]})), "{exprs:?}");
    assert!(
        exprs.contains(
            &json!({"key": "node-role.kubernetes.io/control-plane", "operator": "DoesNotExist"})
        ),
        "{exprs:?}"
    );
    let cs = pod["containers"].as_array().cloned().unwrap_or_default();
    assert_eq!(cs.len(), 1);
    let probe = &cs[0];
    // The pull is the point: never served from the node's cache alone, and
    // the image is named by digest, so the imageID the kubelet reports can
    // be held to it.
    assert_eq!(probe["imagePullPolicy"], "Always");
    let image = probe["image"].as_str().expect("image");
    assert!(
        image.starts_with("$BOSS_FORGE_REGISTRY_HOST/") && image.contains("@sha256:"),
        "the forge registry, filled in at apply, by digest: {image}"
    );
    assert_eq!(probe["securityContext"]["allowPrivilegeEscalation"], false);
    assert_eq!(probe["securityContext"]["readOnlyRootFilesystem"], true);
    assert_eq!(
        probe["securityContext"]["capabilities"]["drop"],
        json!(["ALL"])
    );
    assert_eq!(pod["securityContext"]["runAsNonRoot"], true);
}

#[test]
fn registry_probe_applies_the_tree_s_job_prints_its_log_removes_it_and_states_the_effect() {
    let c = Cluster::new("probe-ok");
    let o = c.run(PROBE, &["w-3"], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let want = std::fs::read_to_string(repo_root().join(MANIFEST))
        .expect("manifest")
        .replace("$REGISTRY_PROBE_NODE", "w-3")
        .replace("$BOSS_FORGE_REGISTRY_HOST", "reg.test");
    assert_eq!(
        c.read("sent.yaml"),
        want,
        "the tree's manifest, the node and the registry filled in"
    );
    for line in [
        "    registry-probe: ran on node w-3, pod registry-probe-x7k2p, as uid 65534: Alpine Linux v3.22",
        "event Pulled: Successfully pulled image",
    ] {
        assert!(out.contains(line), "missing {line:?}:\n{out}");
    }
    let hits = effect_lines(&out);
    assert_eq!(hits.len(), 1, "exactly one effect line:\n{out}");
    assert!(
        hits[0]
            .starts_with("registry-probe: PULLED reg.test/david/alpine-k8s:1.33.3@sha256:cdeda0da"),
        "{hits:?}"
    );
    // It removes what it made, by the uid it made, and reads it back gone.
    let body: Value = serde_json::from_str(&c.read("delete-body.json")).expect("delete body");
    assert_eq!(
        body["preconditions"]["uid"],
        "6f1e9b99-0000-4000-8000-0000000000ae"
    );
    assert!(!c.has("job.json"), "the Job is gone");
    let writes = c.writes();
    assert_eq!(writes.len(), 2, "one create and one delete: {writes:?}");
}

#[test]
fn a_probe_that_did_not_pull_is_failed_and_still_removed() {
    for (scenario, why) in [
        ("failed", "BackoffLimitExceeded"),
        ("deadline", "DeadlineExceeded"),
        ("othernode", "ran on 'w-2', not w-3"),
        ("otherimage", "not the digest"),
    ] {
        let c = Cluster::new(&format!("probe-{scenario}"));
        let o = c.run(PROBE, &["w-3"], &[("STUB_SCENARIO", scenario)]);
        let out = text(&o);
        assert_eq!(o.status.code(), Some(1), "{scenario}: {out}");
        assert!(out.contains(why), "{scenario}: {why:?}:\n{out}");
        assert!(
            effect_lines(&out).is_empty(),
            "{scenario}: no effect:\n{out}"
        );
        assert!(
            !c.has("job.json"),
            "{scenario}: its own Job is removed anyway"
        );
    }
}

#[test]
fn a_probe_whose_job_will_not_go_is_not_an_effect() {
    let c = Cluster::new("probe-stuck");
    let o = c.run(PROBE, &["w-3"], &[("STUB_DELETE", "noop")]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(out.contains("not read back gone"), "{out}");
    assert!(effect_lines(&out).is_empty(), "{out}");
}

#[test]
fn registry_probe_never_touches_a_probe_still_running_and_removes_a_finished_one_first() {
    let c = Cluster::new("probe-running");
    c.state(
        "job.json",
        &json!({"kind": "Job", "metadata": {"name": "registry-probe", "namespace": "boss-dev",
            "uid": "6f1e9b99-0000-4000-8000-0000000000aa", "creationTimestamp": "2026-11-12T02:40:00Z"},
            "status": {"active": 1}})
        .to_string(),
    );
    let o = c.run(PROBE, &["w-3"], &[]);
    assert_eq!(o.status.code(), Some(78), "{}", text(&o));
    assert!(text(&o).contains("has NOT finished"), "{}", text(&o));
    assert!(c.writes().is_empty(), "{:?}", c.calls());

    let c = Cluster::new("probe-leftover");
    c.state(
        "job.json",
        &json!({"kind": "Job", "metadata": {"name": "registry-probe", "namespace": "boss-dev",
            "uid": "6f1e9b99-0000-4000-8000-0000000000aa", "creationTimestamp": "2026-11-12T02:40:00Z"},
            "status": {"conditions": [{"type": "Complete", "status": "True"}]}})
        .to_string(),
    );
    let o = c.run(PROBE, &["w-3"], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    // Capture before delete: the leftover's log is on this run.
    assert!(
        out.contains("registry-probe: ran on node w-2, pod registry-probe-old11"),
        "{out}"
    );
    let writes = c.writes();
    assert_eq!(
        writes.len(),
        3,
        "delete the leftover, create, delete: {writes:?}"
    );
    assert!(writes[0].starts_with("delete "), "{writes:?}");
    assert!(writes[1].starts_with("create "), "{writes:?}");
}

#[test]
fn registry_probe_bounds_the_node_like_every_mutating_node_verb() {
    let c = Cluster::new("probe-bound");
    c.state("unsched-w-2", "");
    for (node, want) in [
        ("cp-1", "not a talos-worker"),
        ("forge", "not a talos-worker"),
        ("w-9", "holds 0 node(s)"),
        ("w-2", "cordoned"),
    ] {
        let o = c.run(PROBE, &[node], &[]);
        assert_eq!(o.status.code(), Some(78), "{node}: {}", text(&o));
        assert!(text(&o).contains(want), "{node}: {want:?}: {}", text(&o));
    }
    // No registry host, no image to name: refused before any door.
    let o = c.run(PROBE, &["w-3"], &[("BOSS_FORGE_REGISTRY_HOST", "")]);
    assert_eq!(o.status.code(), Some(78), "{}", text(&o));
    assert!(c.writes().is_empty(), "{:?}", c.calls());
}

// ------------------------------------------------------------- the verbs

#[test]
fn the_verb_files_say_what_they_write_and_take_one_node() {
    for name in ["node-labels", "node-pods", "registry-probe"] {
        let v = verb(name);
        assert_eq!(v["hosts"], json!(["forge"]), "{name}");
        assert_eq!(
            v["argv"],
            json!([format!("infra/forge/{name}.sh"), "{1}"]),
            "{name}"
        );
        let params = v["params"].as_array().cloned().unwrap_or_default();
        assert_eq!(params.len(), 1, "{name}: one param, the node");
        assert_eq!(params[0]["name"], "node", "{name}");
        let about = v["about"].as_str().unwrap_or_default();
        if name == "registry-probe" {
            assert!(about.starts_with("MUTATING"), "{name}: {about}");
            assert!(v["effect"].is_string(), "{name} declares its effect");
            // Its Job's deadline, the wait's margin, the door's first pull
            // and the reads all fit inside the runner's timeout.
            let deadline = documents(MANIFEST)[0]["spec"]["activeDeadlineSeconds"]
                .as_u64()
                .expect("deadline");
            assert!(
                v["timeout"]
                    .as_u64()
                    .is_some_and(|t| t >= deadline + 60 + 120 + 120),
                "{name}: timeout {} for a {deadline}s deadline",
                v["timeout"]
            );
        } else {
            assert!(about.starts_with("READ-ONLY"), "{name}: {about}");
            assert!(!about.contains("MUTATING"), "{name}");
        }
    }
}
