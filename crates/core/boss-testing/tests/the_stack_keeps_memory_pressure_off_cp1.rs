//! Placement is evaluated as scheduler data; the reader proves no live sizing.
use boss_testing::{repo_root, scratch_dir};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::process::Command;
use yaml_serde::Value;

fn eligible(spec: &Value, labels: &BTreeMap<&str, &str>) -> bool {
    if spec["nodeSelector"].as_mapping().is_some_and(|selector| {
        !selector
            .iter()
            .all(|(key, value)| labels.get(key.as_str().unwrap()).copied() == value.as_str())
    }) {
        return false;
    }
    let terms = &spec["affinity"]["nodeAffinity"]["requiredDuringSchedulingIgnoredDuringExecution"]
        ["nodeSelectorTerms"];
    terms.as_sequence().is_none_or(|terms| {
        terms.iter().any(|term| {
            term["matchExpressions"]
                .as_sequence()
                .unwrap()
                .iter()
                .all(|expression| {
                    let key = expression["key"].as_str().unwrap();
                    let actual = labels.get(key);
                    let included = expression["values"].as_sequence().is_some_and(|values| {
                        values
                            .iter()
                            .any(|v| Some(v.as_str().unwrap()) == actual.copied())
                    });
                    match expression["operator"].as_str().unwrap() {
                        "In" => actual.is_some() && included,
                        "NotIn" => !included,
                        "Exists" => actual.is_some(),
                        "DoesNotExist" => actual.is_none(),
                        other => panic!("unsupported placement operator {other}"),
                    }
                })
        })
    })
}

fn stateful_set(path: &std::path::Path, name: &str) -> Value {
    let text = std::fs::read_to_string(path).unwrap();
    let docs: Vec<Value> = yaml_serde::Deserializer::from_str(&text)
        .map(|document| Value::deserialize(document).unwrap())
        .filter(|document| {
            document["kind"].as_str() == Some("StatefulSet")
                && document["metadata"]["name"].as_str() == Some(name)
        })
        .collect();
    assert_eq!(
        docs.len(),
        1,
        "one StatefulSet/{name} in {}",
        path.display()
    );
    docs[0].clone()
}

#[test]
fn only_the_system_of_record_postgres_requires_the_database_purpose() {
    let directory = scratch_dir("postgres-data-node-render");
    let output = Command::new("bash")
        .arg(repo_root().join("infra/cluster/render-instance.sh"))
        .arg("--all")
        .arg(&directory)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let postgres = stateful_set(&directory.join("boss/boss.yaml"), "postgres");
    let spec = &postgres["spec"]["template"]["spec"];
    assert!(
        spec["nodeSelector"].is_null(),
        "the old control-plane selector would exclude w-3"
    );
    assert!(eligible(
        spec,
        &BTreeMap::from([
            ("boss.dev/purpose", "database"),
            ("kubernetes.io/hostname", "w-3")
        ])
    ));
    for labels in [
        BTreeMap::new(),
        BTreeMap::from([
            ("node-role.kubernetes.io/control-plane", ""),
            ("kubernetes.io/hostname", "cp-2"),
        ]),
        BTreeMap::from([
            ("boss.dev/purpose", "build"),
            ("kubernetes.io/hostname", "w-1"),
        ]),
    ] {
        assert!(!eligible(spec, &labels), "no fallback to {labels:?}");
    }

    let playground = stateful_set(&directory.join("boss-playground/boss.yaml"), "postgres");
    let playground_spec = &playground["spec"]["template"]["spec"];
    assert_eq!(
        playground_spec["nodeSelector"]["node-role.kubernetes.io/control-plane"].as_str(),
        Some("")
    );
    assert!(
        playground_spec["affinity"].is_null(),
        "the playground retains its prior pod placement"
    );
    for namespace in ["boss", "boss-playground"] {
        let nats = stateful_set(&directory.join(namespace).join("boss.yaml"), "nats");
        assert_eq!(nats["spec"]["template"]["spec"]["nodeSelector"]["node-role.kubernetes.io/control-plane"].as_str(), Some(""));
    }
}

#[test]
fn rendered_instances_have_distinct_required_nodes_and_no_cp1_fallback() {
    let out = scratch_dir("stack-placement-render");
    let output = Command::new("bash")
        .arg(repo_root().join("infra/cluster/render-instance.sh"))
        .arg("--all")
        .arg(&out)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // The playground stands on w-3, off the build node (backlog 2b7c78f8:
    // its 2 vCPU / 4Gi request on w-1 was one of the reasons a fourth
    // builder beside three gates waited in the scheduler).
    for (namespace, target, control_plane) in
        [("boss", "cp-3", true), ("boss-playground", "w-3", false)]
    {
        let text = std::fs::read_to_string(out.join(namespace).join("boss.yaml")).unwrap();
        let deployment: Vec<Value> = yaml_serde::Deserializer::from_str(&text)
            .map(|d| Value::deserialize(d).unwrap())
            .filter(|d| {
                d["kind"].as_str() == Some("Deployment")
                    && d["metadata"]["name"].as_str() == Some("boss")
            })
            .collect();
        assert_eq!(deployment.len(), 1);
        let spec = &deployment[0]["spec"]["template"]["spec"];
        if !control_plane {
            assert!(spec["nodeSelector"]["node-role.kubernetes.io/control-plane"].is_null());
        }
        for node in ["cp-1", "cp-2", "cp-3", "w-1", "w-2", "w-3"] {
            let mut labels = BTreeMap::from([("kubernetes.io/hostname", node)]);
            if node.starts_with("cp-") {
                labels.insert("node-role.kubernetes.io/control-plane", "");
            }
            assert_eq!(
                eligible(spec, &labels),
                node == target,
                "{namespace}: {node}"
            );
        }
        assert!(
            !eligible(spec, &BTreeMap::new()),
            "missing required node cannot fall back"
        );
        let boss: Vec<_> = spec["containers"]
            .as_sequence()
            .unwrap()
            .iter()
            .filter(|c| c["name"].as_str() == Some("boss"))
            .collect();
        assert_eq!(boss.len(), 1);
        assert_eq!(
            boss[0]["resources"]["limits"]["memory"].as_str(),
            Some("12Gi")
        );
    }
}

#[test]
fn placement_follows_instance_data_and_missing_placement_refuses_before_rendering() {
    let tree = scratch_dir("stack-placement-data").join("tree");
    let cluster = tree.join("infra/cluster");
    std::fs::create_dir_all(cluster.join("manifests")).unwrap();
    for entry in std::fs::read_dir(repo_root().join("infra/cluster/manifests")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "yaml") {
            std::fs::copy(
                &path,
                cluster.join("manifests").join(path.file_name().unwrap()),
            )
            .unwrap();
        }
    }
    std::fs::copy(
        repo_root().join("infra/cluster/instance-manifests.txt"),
        cluster.join("instance-manifests.txt"),
    )
    .unwrap();
    let tenant = tree.join("examples/brewery/seeds");
    std::fs::create_dir_all(&tenant).unwrap();
    std::fs::copy(
        repo_root().join("examples/brewery/seeds/tenant.toml"),
        tenant.join("tenant.toml"),
    )
    .unwrap();
    let original =
        std::fs::read_to_string(repo_root().join("infra/cluster/instances.toml")).unwrap();
    let changed = original.replace("stack_node = \"w-3\"", "stack_node = \"w-2\"");
    assert_ne!(original, changed);
    std::fs::write(cluster.join("instances.toml"), &changed).unwrap();
    let out = tree.join("rendered");
    let render = || {
        Command::new("bash")
            .arg(repo_root().join("infra/cluster/render-instance.sh"))
            .env("BOSS_CLUSTER_TREE", &tree)
            .arg("--all")
            .arg(&out)
            .output()
            .unwrap()
    };
    let output = render();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = std::fs::read_to_string(out.join("boss-playground/boss.yaml")).unwrap();
    let deployment = yaml_serde::Deserializer::from_str(&text)
        .map(|d| Value::deserialize(d).unwrap())
        .find(|d| {
            d["kind"].as_str() == Some("Deployment")
                && d["metadata"]["name"].as_str() == Some("boss")
        })
        .unwrap();
    let spec = &deployment["spec"]["template"]["spec"];
    assert!(eligible(
        spec,
        &BTreeMap::from([("kubernetes.io/hostname", "w-2")])
    ));
    assert!(!eligible(
        spec,
        &BTreeMap::from([("kubernetes.io/hostname", "w-3")])
    ));
    std::fs::remove_dir_all(&out).unwrap();
    std::fs::write(
        cluster.join("instances.toml"),
        changed.replace("stack_node = \"w-2\"", ""),
    )
    .unwrap();
    let refused = render();
    assert_eq!(
        refused.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(
        !out.exists(),
        "missing registered placement must not leave a partial render"
    );
}

#[test]
fn unregistered_positional_render_preserves_the_admitted_control_plane_contract() {
    // Admitted origin/main26574: control-plane selector plus cp-2 NotIn;
    // no required cp-3. This legacy render form does not create a row.
    let output = Command::new("bash")
        .arg(repo_root().join("infra/cluster/render-instance.sh"))
        .args(["boss-other", "tenant", "true", "other.example", "false"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    let deployment = yaml_serde::Deserializer::from_str(&text)
        .map(|d| Value::deserialize(d).unwrap())
        .find(|d| {
            d["kind"].as_str() == Some("Deployment")
                && d["metadata"]["name"].as_str() == Some("boss")
        })
        .unwrap();
    let spec = &deployment["spec"]["template"]["spec"];
    for (node, expected) in [
        ("cp-1", true),
        ("cp-2", false),
        ("cp-3", true),
        ("w-1", false),
    ] {
        let mut labels = BTreeMap::from([("kubernetes.io/hostname", node)]);
        if node.starts_with("cp-") {
            labels.insert("node-role.kubernetes.io/control-plane", "");
        }
        assert_eq!(
            eligible(spec, &labels),
            expected,
            "legacy positional {node}"
        );
    }
}

#[test]
fn the_actual_boss_deployment_requires_cp3_and_keeps_its_unmeasured_limit() {
    let text =
        std::fs::read_to_string(repo_root().join("infra/cluster/manifests/boss.yaml")).unwrap();
    let deployments: Vec<Value> = yaml_serde::Deserializer::from_str(&text)
        .map(|document| Value::deserialize(document).unwrap())
        .filter(|document| {
            document["kind"].as_str() == Some("Deployment")
                && document["metadata"]["name"].as_str() == Some("boss")
        })
        .collect();
    assert_eq!(deployments.len(), 1);
    let spec = &deployments[0]["spec"]["template"]["spec"];
    for (hostname, control_plane, expected) in [
        (Some("cp-1"), true, false),
        (Some("cp-2"), true, false),
        (Some("cp-3"), true, true),
        (Some("cp-3"), false, false),
        (None, true, false),
    ] {
        let mut labels = BTreeMap::new();
        if let Some(hostname) = hostname {
            labels.insert("kubernetes.io/hostname", hostname);
        }
        if control_plane {
            labels.insert("node-role.kubernetes.io/control-plane", "");
        }
        assert_eq!(
            eligible(spec, &labels),
            expected,
            "placement for {labels:?}"
        );
    }
    let containers = spec["containers"].as_sequence().unwrap();
    let boss: Vec<_> = containers
        .iter()
        .filter(|c| c["name"].as_str() == Some("boss"))
        .collect();
    assert_eq!(boss.len(), 1);
    assert_eq!(
        boss[0]["resources"]["limits"]["memory"].as_str(),
        Some("12Gi")
    );
    assert_eq!(
        boss[0]["resources"]["requests"]["memory"].as_str(),
        Some("4Gi")
    );
}

/// CLAUDE.md §9a: where each instance's stack stands lives twice — the
/// placement row in infra/cluster/instances.toml, and the fixed targets of
/// the stack memory reader (infra/forge/stack-memory.py), which reads the
/// kubelet summary of the node it expects the stack on. Moving the
/// playground off w-1 (backlog 2b7c78f8) without the reader would have
/// left `read-stack-memory` answering `unavailable` for it on every run,
/// silently. The reader's list is a fixed literal on purpose (no packet
/// parameter, no arbitrary node), so this pins it to the rows.
#[test]
fn the_stack_memory_reader_targets_the_nodes_the_instances_declare() {
    let rows = std::fs::read_to_string(repo_root().join("infra/cluster/instances.toml")).unwrap();
    let value = |line: &str, key: &str| -> Option<String> {
        let rest = line.trim().strip_prefix(key)?.trim_start();
        let quoted = rest.strip_prefix('=')?.trim();
        Some(quoted.trim_matches('"').to_string())
    };
    let mut declared: Vec<(String, String)> = Vec::new();
    let mut namespace: Option<String> = None;
    for line in rows.lines() {
        if line.starts_with('[') {
            namespace = None;
        } else if let Some(ns) = value(line, "namespace") {
            namespace = Some(ns);
        } else if let Some(node) = value(line, "stack_node") {
            declared.push((
                namespace.clone().expect("namespace before stack_node"),
                node,
            ));
        }
    }
    assert_eq!(
        declared.len(),
        2,
        "two instances declare a stack node: {declared:?}"
    );
    let expected = format!(
        "STACK_INSTANCES = ({})",
        declared
            .iter()
            .map(|(ns, node)| format!("('{ns}', '{node}')"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let reader = std::fs::read_to_string(repo_root().join("infra/forge/stack-memory.py")).unwrap();
    let line = reader
        .lines()
        .find(|l| l.starts_with("STACK_INSTANCES = "))
        .expect("stack-memory.py declares its fixed targets as STACK_INSTANCES");
    assert_eq!(
        line, expected,
        "the reader's targets drifted from instances.toml"
    );
    let allow = reader
        .lines()
        .find(|l| l.starts_with("STACK_NODES = "))
        .expect("stack-memory.py declares its node allow-list as STACK_NODES");
    for (_, node) in &declared {
        assert!(
            allow.contains(&format!("'{node}'")),
            "STACK_NODES must admit {node}: {allow}"
        );
    }
}

#[test]
fn memory_observation_preserves_native_identity_and_unknowns() {
    let output = Command::new("python3")
        .arg("-B")
        .arg(repo_root().join("infra/forge/tests/stack-memory-test.py"))
        .output()
        .expect("python3 must answer");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
