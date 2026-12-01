//! The site intake's port is fenced before anything listens on it
//! (front door row A2, design 8b43be21; backlog 53486ae9, car 2).
//!
//! The intake (`boss-gateway/src/site_intake.rs`) authenticates nobody:
//! who may connect is the network policy's decision. So the policy is
//! on the cluster, and OBSERVED refusing a pod that is not the site's,
//! before any manifest names the listener. Four things are held here:
//!
//!   1. the policy is on the intake port alone. It selects the pod that
//!      is the whole company, so a policy that put that pod into default
//!      deny would cut the tunnel, the LAN door, the kubelet's probe and
//!      every chore at once, and nothing rolls a policy back;
//!   2. on that port it refuses every peer but the site pod, judged over
//!      named peers and not by reading the selector's spelling;
//!   3. the port is one fact in three files (Service, policy, observer);
//!   4. the observer's reading, RUN: `fenced` only when the port beside
//!      it refused and the gateway answered in the same pass, because a
//!      pod that is down is silent too.
//!
//! What no test here can show is that the cluster enforces it. That is
//! the reading itself, on the record as `site_intake_fence`.
//!
//! tree-wide pin — every manifest is read for a Service on the intake
//! port and for the listener's name (`tree_wide_pins` in infra/gate.sh).

use boss_testing::{repo_root, scratch_dir, write_exec, write_file};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::process::Command;

const MANIFESTS: &str = "infra/cluster/manifests";
const INTAKE: &str = "infra/cluster/manifests/boss-site-intake.yaml";
const OBSERVER: &str = "infra/cluster/manifests/boss-estate-observe.yaml";
const NS: &str = "k8s:io.kubernetes.pod.namespace";

fn read(rel: &str) -> String {
    std::fs::read_to_string(repo_root().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

fn documents(text: &str) -> Vec<Value> {
    yaml_serde::Deserializer::from_str(text)
        .map(|d| Value::deserialize(d).unwrap())
        .filter(|d| !d.is_null())
        .collect()
}

/// The manifest is these two objects and nothing else: no workload, so
/// the apply has no pod to roll.
fn intake() -> (Value, Value) {
    let docs = documents(&read(INTAKE));
    let kinds: Vec<&str> = docs.iter().filter_map(|d| d["kind"].as_str()).collect();
    assert_eq!(kinds, ["Service", "CiliumNetworkPolicy"], "{INTAKE}");
    for d in &docs {
        assert_eq!(d["metadata"]["namespace"], "boss", "{INTAKE}");
    }
    (docs[0].clone(), docs[1].clone())
}

fn intake_port() -> u64 {
    let (service, _) = intake();
    let ports = service["spec"]["ports"].as_array().unwrap();
    assert_eq!(ports.len(), 1, "the intake Service carries one port");
    assert_eq!(ports[0]["port"], ports[0]["targetPort"], "headless");
    ports[0]["port"].as_u64().unwrap()
}

/// Does one Cilium endpoint selector match a pod with these labels?
/// Keys carry the `k8s:` source. Any field or operator this does not
/// know is refused rather than skipped: a skipped clause would make a
/// selector look wider than it is.
fn selects(selector: &Value, labels: &BTreeMap<&str, &str>) -> bool {
    let get = |key: &str| labels.get(key.strip_prefix("k8s:").unwrap_or(key)).copied();
    selector
        .as_object()
        .unwrap()
        .iter()
        .all(|(field, v)| match field.as_str() {
            "matchLabels" => v
                .as_object()
                .unwrap()
                .iter()
                .all(|(k, w)| get(k) == w.as_str()),
            "matchExpressions" => v.as_array().unwrap().iter().all(|e| {
                let have = get(e["key"].as_str().unwrap());
                match e["operator"].as_str().unwrap() {
                    "Exists" => have.is_some(),
                    // An absent key satisfies NotIn, in Kubernetes and in Cilium.
                    "NotIn" => !e["values"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|w| w.as_str() == have),
                    other => panic!("operator {other} is not one this test can judge"),
                }
            }),
            other => panic!("selector field {other} is not one this test can judge"),
        })
}

#[test]
fn the_policy_is_on_the_intake_port_alone_and_cannot_narrow_another() {
    let (service, policy) = intake();
    let spec = &policy["spec"];
    let port = intake_port().to_string();

    // It selects the pod the Service fronts.
    assert_eq!(
        spec["endpointSelector"]["matchLabels"],
        service["spec"]["selector"]
    );
    assert_eq!(spec["endpointSelector"].as_object().unwrap().len(), 1);

    // Not default deny, said and not inferred; and no allow rule, which
    // is what an allow-list is made of.
    assert_eq!(
        spec["enableDefaultDeny"],
        serde_json::json!({"ingress": false, "egress": false}),
        "without it every ingress the gateway pod has is refused unless a rule allows it"
    );
    let mut fields: Vec<&str> = spec
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    fields.sort_unstable();
    assert_eq!(
        fields,
        ["enableDefaultDeny", "endpointSelector", "ingressDeny"]
    );

    // Every deny rule names the one port. A rule with no toPorts denies
    // its peers EVERY port.
    let rules = spec["ingressDeny"].as_array().unwrap();
    assert!(!rules.is_empty());
    for rule in rules {
        assert_eq!(
            rule["toPorts"],
            serde_json::json!([{"ports": [{"port": port, "protocol": "TCP"}]}]),
            "a deny rule that is not the intake port alone: {rule}"
        );
        assert_eq!(rule.as_object().unwrap().len(), 2, "{rule}");
    }
}

#[test]
fn every_peer_but_the_site_pod_is_refused_on_the_intake_port() {
    let (_, policy) = intake();
    let rules = policy["spec"]["ingressDeny"].as_array().unwrap();
    let denied = |labels: &[(&str, &str)]| {
        let labels: BTreeMap<&str, &str> = labels.iter().copied().collect();
        rules
            .iter()
            .filter_map(|r| r["fromEndpoints"].as_array())
            .flatten()
            .any(|s| selects(s, &labels))
    };
    let ns = NS.strip_prefix("k8s:").unwrap();

    assert!(
        !denied(&[(ns, "boss"), ("app", "boss-site")]),
        "a deny wins over any allow, so the site pod must match none"
    );
    for (who, labels) in [
        (
            "a chore, which carries no app label (the observer is one)",
            vec![(ns, "boss")],
        ),
        (
            "the gateway's own label",
            vec![(ns, "boss"), ("app", "boss")],
        ),
        (
            "the tunnel connector",
            vec![(ns, "boss"), ("app", "cloudflared")],
        ),
        ("postgres", vec![(ns, "boss"), ("app", "postgres")]),
        ("a dev pod", vec![(ns, "boss-dev"), ("app", "boss-dev")]),
        (
            "the playground's gateway",
            vec![(ns, "boss-playground"), ("app", "boss")],
        ),
        (
            "the site's label in another namespace",
            vec![(ns, "boss-dev"), ("app", "boss-site")],
        ),
        (
            "a system pod",
            vec![(ns, "kube-system"), ("k8s-app", "kube-dns")],
        ),
    ] {
        assert!(denied(&labels), "{who} reaches the intake port");
    }

    // What is not a pod of this cluster has an entity and no pod label.
    let entities: std::collections::BTreeSet<&str> = rules
        .iter()
        .filter_map(|r| r["fromEntities"].as_array())
        .flatten()
        .map(|e| e.as_str().unwrap())
        .collect();
    assert_eq!(
        entities.into_iter().collect::<Vec<_>>(),
        [
            "health",
            "host",
            "ingress",
            "init",
            "kube-apiserver",
            "remote-node",
            "unmanaged",
            "world"
        ],
        "`all` and `cluster` would match the site pod too"
    );
}

/// Every road into the boss pod the tree declares, beside the intake's:
/// each Service that selects it, and the kubelet's probe. None is the
/// fenced port, so the deny names a port nothing uses today.
#[test]
fn no_road_into_the_gateway_pod_is_the_fenced_port() {
    let port = intake_port();
    let mut roads = Vec::new();
    for entry in std::fs::read_dir(repo_root().join(MANIFESTS)).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        if !name.ends_with(".yaml") || INTAKE.ends_with(&format!("/{name}")) {
            continue;
        }
        for doc in documents(&std::fs::read_to_string(&path).unwrap()) {
            if doc["kind"] == "Service" && doc["spec"]["selector"]["app"] == "boss" {
                for p in doc["spec"]["ports"].as_array().unwrap() {
                    let target = p.get("targetPort").unwrap_or(&p["port"]);
                    let target = target
                        .as_u64()
                        .unwrap_or_else(|| panic!("{name}: a named targetPort is not judged here"));
                    roads.push((format!("{name} {}", p["name"]), target));
                }
            }
            if doc["kind"] == "Deployment" && doc["metadata"]["name"] == "boss" {
                let spec = &doc["spec"]["template"]["spec"];
                assert!(
                    spec["hostNetwork"].is_null(),
                    "a policy does not bind a host pod"
                );
                for c in spec["containers"].as_array().unwrap() {
                    for p in c["ports"].as_array().into_iter().flatten() {
                        assert!(p["hostPort"].is_null(), "a host port is a road of its own");
                        roads.push((
                            format!("{name} container"),
                            p["containerPort"].as_u64().unwrap(),
                        ));
                    }
                    for probe in ["readinessProbe", "livenessProbe", "startupProbe"] {
                        for way in ["httpGet", "tcpSocket", "grpc"] {
                            if let Some(p) = c[probe][way].get("port") {
                                roads.push((format!("{name} {probe}"), p.as_u64().unwrap()));
                            }
                        }
                    }
                }
            }
        }
    }
    // The control: the scan saw the roads that are known to exist.
    for known in [4443, 7900, 7950, 7060, 7855] {
        assert!(
            roads.iter().any(|(_, p)| *p == known),
            "the scan did not see {known}"
        );
    }
    for (road, p) in roads {
        assert_ne!(p, port, "{road} is the fenced port");
    }
    for spec in boss_ports::all() {
        assert_ne!(
            u64::from(spec.prod),
            port,
            "{} listens on the fenced port",
            spec.name
        );
    }
    assert_ne!(
        u64::from(boss_ports::GATEWAY_VERIFIER_PORT),
        port,
        "the verifier already binds it inside the pod"
    );
}

/// CAR 3 of the item names the listener, after the reading is on the
/// record, and takes this test out with the line it adds.
#[test]
fn nothing_names_the_listener_and_no_pod_carries_the_sites_label() {
    let mut files: Vec<_> = std::fs::read_dir(repo_root().join(MANIFESTS))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    files.push(repo_root().join("infra/oss-quickstart/docker-compose.yml"));
    files.push(repo_root().join("infra/oss-quickstart/services-launcher.sh"));
    files.push(repo_root().join("infra/oss-quickstart/generate-configs.sh"));
    for path in files.iter().filter(|p| p.is_file()) {
        let code: String = std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .collect::<Vec<_>>()
            .join("\n");
        for word in [
            "BOSS_SITE_INTAKE_LISTEN",
            "BOSS_SITE_INTAKE_URL",
            "app: boss-site",
        ] {
            assert!(!code.contains(word), "{} names {word}", path.display());
        }
    }
}

/// The block the observer runs, cut from the manifest between its
/// markers and dedented: the text under test is the text the pod runs.
fn fence_block() -> String {
    let text = read(OBSERVER);
    let (_, rest) = text
        .split_once("# SITE-INTAKE-FENCE-BEGIN\n")
        .expect("the observer's fence reading is marked");
    let (block, _) = rest.split_once("# SITE-INTAKE-FENCE-END").unwrap();
    block
        .lines()
        .map(|l| l.strip_prefix("                  ").unwrap_or(l))
        .collect::<Vec<_>>()
        .join("\n")
}

/// What a stub `curl` does for one port: its `%{time_connect}` and exit.
type Answer = (&'static str, i32);
const CONNECTED: Answer = ("0.000412", 0);
const REFUSED: Answer = ("0.000000", 7);
const DROPPED: Answer = ("0.000000", 28);
/// Accepted the connection and never answered: exit 28 as well, and the
/// opposite fact. Read as a drop it would be a fence that is not there.
const HUNG: Answer = ("0.000398", 28);
const NO_NAME: Answer = ("0.000000", 6);

/// Run the observer's block with the three ports answering as given;
/// `later` is the dark port's second answer.
fn reading(tag: &str, gateway: Answer, dark: Answer, intake: Answer, later: Answer) -> Value {
    let dir = scratch_dir(&format!("site-intake-fence-{tag}"));
    let arm = |port: u64, a: Answer| format!("*:{port}/) printf '{}'; exit {} ;;\n", a.0, a.1);
    let port = intake_port();
    write_exec(
        &dir.join("curl"),
        &format!(
            "#!/bin/sh\nfor u in \"$@\"; do :; done\nprintf '%s\\n' \"$*\" >> {d}/calls\n\
             n=$(grep -c ':{dark_port}/' {d}/calls)\ncase \"$u\" in\n{g}{i}*:{dark_port}/) \
             if [ \"$n\" -gt 1 ]; then printf '{lt}'; exit {lr}; fi; printf '{dt}'; exit {dr} ;;\n\
             *) exit 99 ;;\nesac\n",
            d = dir.display(),
            dark_port = port + 1,
            g = arm(4443, gateway),
            i = arm(port, intake),
            lt = later.0,
            lr = later.1,
            dt = dark.0,
            dr = dark.1,
        ),
    );
    write_file(
        &dir.join("run.sh"),
        &format!(
            "set -e\n{}\nprintf '%s' \"$site_intake_fence\"\n",
            fence_block()
        ),
    );
    let out = Command::new("sh")
        .arg(dir.join("run.sh"))
        .env(
            "PATH",
            format!("{}:{}", dir.display(), std::env::var("PATH").unwrap()),
        )
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{tag}: the reading must never end the pass: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let calls = std::fs::read_to_string(dir.join("calls")).unwrap();
    for call in calls.lines() {
        assert!(
            call.contains("--connect-timeout 5") && call.contains("-m 8"),
            "{tag}: an unbounded read holds the observer's tick: {call}"
        );
        assert!(
            !call.contains("-H"),
            "{tag}: the reading signs nothing: {call}"
        );
    }
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let last = stdout.lines().last().unwrap_or_default();
    serde_json::from_str(last).unwrap_or_else(|e| panic!("{tag}: {e}: {stdout}"))
}

#[test]
fn the_reading_says_fenced_only_beside_a_port_that_refused() {
    let verdict = |tag: &str, g, d, i, l| {
        let r = reading(tag, g, d, i, l);
        r["verdict"].as_str().unwrap().to_string()
    };
    // The one fenced shape: silence on the intake, an answer from the
    // gateway, and a refusal from the dark port before and after it.
    assert_eq!(
        verdict("fenced", CONNECTED, REFUSED, DROPPED, REFUSED),
        "fenced"
    );

    // No policy (or one not enforced): nothing listens, so the kernel
    // refuses. That refusal is the OPEN reading, not the fenced one.
    assert_eq!(
        verdict("refused", CONNECTED, REFUSED, REFUSED, REFUSED),
        "open"
    );
    assert_eq!(
        verdict("listening", CONNECTED, REFUSED, CONNECTED, REFUSED),
        "open"
    );
    assert_eq!(verdict("hung", CONNECTED, REFUSED, HUNG, REFUSED), "open");
    // A connection is open whatever the controls say.
    assert_eq!(
        verdict("open-dark", DROPPED, DROPPED, CONNECTED, DROPPED),
        "open"
    );

    // Silence that proves nothing: the pod down, rolled during the read,
    // a policy that silences other ports too, or no name.
    assert_eq!(
        verdict("down", DROPPED, DROPPED, DROPPED, DROPPED),
        "unread"
    );
    assert_eq!(
        verdict("rolled", CONNECTED, REFUSED, DROPPED, DROPPED),
        "unread"
    );
    assert_eq!(
        verdict("narrowed", CONNECTED, DROPPED, DROPPED, DROPPED),
        "unread"
    );
    assert_eq!(verdict("cut", DROPPED, REFUSED, DROPPED, REFUSED), "unread");
    assert_eq!(
        verdict("unnamed", NO_NAME, NO_NAME, NO_NAME, NO_NAME),
        "unread"
    );

    // What was read is carried, so a verdict can be re-judged.
    let r = reading("carried", CONNECTED, REFUSED, DROPPED, NO_NAME);
    assert_eq!(r["gateway"], "connected");
    assert_eq!(r["dark_port"], "refused");
    assert_eq!(r["intake"], "dropped");
    assert_eq!(r["dark_port_after"], "unread: curl 6");
}

#[test]
fn the_reading_is_taken_at_the_fenced_port_and_rides_the_observation() {
    let (service, _) = intake();
    // Headless: the name answers the pod's own address, so a port the
    // Service does not carry can be tried beside the one it does.
    assert_eq!(service["spec"]["clusterIP"], "None");
    assert_eq!(service["metadata"]["name"], "boss-site-intake");
    let block = fence_block();
    let port = intake_port();
    for need in [
        "http://boss-site-intake.boss.svc.cluster.local".to_string(),
        "fence_try 4443".to_string(),
        format!("fence_try {port})"),
        format!("fence_try {})", port + 1),
    ] {
        assert!(block.contains(&need), "the observer's reading lacks {need}");
    }
    // The dark port is dark: on nothing this file or the port table names.
    assert!(boss_ports::all().all(|s| u64::from(s.prod) != port + 1));
    assert_ne!(u64::from(boss_ports::GATEWAY_VERIFIER_PORT), port + 1);

    // And the observer's pod is a pod the policy refuses: it carries no
    // `app` label of its own.
    let observer = documents(&read(OBSERVER))
        .into_iter()
        .find(|d| d["kind"] == "CronJob")
        .unwrap();
    let pod = &observer["spec"]["jobTemplate"]["spec"]["template"];
    assert!(pod["metadata"]["labels"]["app"].is_null());
    assert!(
        pod["spec"]["hostNetwork"].is_null(),
        "the host is another peer"
    );

    let text = read(OBSERVER);
    assert!(text.contains("--argjson site_intake_fence \"$site_intake_fence\""));
    assert!(text.contains("site_intake_fence: $site_intake_fence,"));
}
