//! The read-only ops verb `node-disk-usage` (`infra/forge/node-disk-usage.sh`,
//! backlog ebcddea5): what occupies ONE cluster node's disk, named.
//!
//! WHY IT EXISTS. On 2026-10-09 the estate alarm `disk_tight:w-2` fired for
//! the second time in three days: w-2's /var fell from 73 GiB free to 31 GiB
//! in 59 hours, against a 39 GiB floor. The measure step (agent-run
//! 34723794) could read THAT it was filling — the talos-nodefs series, the
//! Longhorn disk sums — and not WHAT was filling it, because no door names
//! what occupies a node's disk: `node-status` lists only volumes whose ONLY
//! replica is on the node, `plan-a-node-shutdown` refuses an uncordoned
//! node, the replica plan verbs need a volume name already known, and
//! `disk-report` serves the forge and boss-gcp, not cluster nodes. Both
//! alarms on w-2 were answered by moving a replica without knowing the
//! grower. This verb is that read: the kubelet's own filesystem figures,
//! every pod's ephemeral storage, the node's largest images, and every
//! Longhorn replica on the node with its volume, claim and actual size.
//!
//! HOW THIS IS MEASURED. The script runs for real, with `sudo` stubbed on
//! PATH as a small cluster behind the forge's `ops_kubectl` door, and the
//! estate registry served from a file through `BOSS_ESTATE_NODES_URL` —
//! the harness `node_maintenance_verbs_sh.rs` uses for `node-status`. Every
//! door call lands in `argv`, so the read can be shown to have written
//! nothing and a refusal to have opened no door. Nothing here reaches a
//! cluster.

use boss_testing::test_values::test_net_1;
use boss_testing::{repo_root, scratch_dir, write_exec, write_file};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Output};

const SCRIPT: &str = "infra/forge/node-disk-usage.sh";
const GIB: u64 = 1_073_741_824;

/// The stand-in behind the door. State, one file each under $STUB_STATE:
/// `node-<n>.json` the Node (absent answers NotFound), `summary-<n>.json`
/// the kubelet's /stats/summary, `lhnode-<n>.json` the Longhorn node
/// (absent answers NotFound), `replicas.longhorn.io.json` and
/// `volumes.longhorn.io.json` Longhorn's lists, `orphans.json` the server's
/// own OrphanList body behind `get --raw` (absent answers a complete empty
/// list), `configz-<n>.json` the kubelet's /configz (absent answers
/// NotFound). Switches:
/// STUB_SUMMARY_FAIL=1 (the summary read cannot look), STUB_SUMMARY_EMPTY=1
/// (it answers exit 0 and no bytes), STUB_LONGHORN_FAIL=1 (every Longhorn
/// read cannot look), STUB_CONFIGZ_FAIL=1 (the configz read cannot look).
const STUB: &str = r#"#!/bin/sh
case "$*" in
'-n docker image inspect '*|'-n docker create '*|'-n docker rm '*) exit 0 ;;
'-n docker container inspect '*) exit 1 ;;
esac
printf '%s\n' "$*" >> "$STUB_ARGV"
S="$STUB_STATE"
while [ $# -gt 0 ]; do
    case "$1" in --kubeconfig=/kc) shift; break ;; esac
    shift
done
lh_fail() { [ -n "${STUB_LONGHORN_FAIL:-}" ] && { echo "error: the server could not find the requested resource (get $1)" >&2; exit 1; }; }
case "$1 $2" in
"get node")
    [ -f "$S/node-$3.json" ] || { echo "Error from server (NotFound): nodes \"$3\" not found" >&2; exit 1; }
    cat "$S/node-$3.json"; exit 0 ;;
"get --raw")
    if [ "$3" = /apis/longhorn.io/v1beta2/namespaces/longhorn-system/orphans ]; then
        lh_fail orphans.longhorn.io
        f="$S/orphans.json"
        [ -f "$f" ] || echo '{"apiVersion":"longhorn.io/v1beta2","kind":"OrphanList","metadata":{"resourceVersion":"1"},"items":[]}' > "$f"
        cat "$f"; exit 0
    fi
    n=$(printf '%s' "$3" | sed -n 's#^/api/v1/nodes/\([^/]*\)/proxy/configz$#\1#p')
    if [ -n "$n" ]; then
        [ -n "${STUB_CONFIGZ_FAIL:-}" ] && { echo 'Error from server (ServiceUnavailable): the server is currently unable to handle the request (get nodes w-2:10250)' >&2; exit 1; }
        [ -f "$S/configz-$n.json" ] || { echo "Error from server (NotFound): the server could not find the requested resource" >&2; exit 1; }
        cat "$S/configz-$n.json"; exit 0
    fi
    n=$(printf '%s' "$3" | sed -n 's#^/api/v1/nodes/\([^/]*\)/proxy/stats/summary$#\1#p')
    [ -n "$n" ] || { echo "stub: unexpected raw path: $3" >&2; exit 2; }
    [ -n "${STUB_SUMMARY_FAIL:-}" ] && { echo 'Error from server (ServiceUnavailable): the server is currently unable to handle the request' >&2; exit 1; }
    [ -n "${STUB_SUMMARY_EMPTY:-}" ] && exit 0
    cat "$S/summary-$n.json"; exit 0 ;;
"get replicas.longhorn.io" | "get volumes.longhorn.io")
    lh_fail "$2"
    f="$S/$2.json"
    [ -f "$f" ] || echo '[]' > "$f"
    printf '{"kind":"List","items":%s}\n' "$(cat "$f")"
    exit 0 ;;
"get nodes.longhorn.io")
    lh_fail "$2"
    [ -f "$S/lhnode-$3.json" ] || { echo "Error from server (NotFound): nodes.longhorn.io \"$3\" not found" >&2; exit 1; }
    cat "$S/lhnode-$3.json"; exit 0 ;;
esac
echo "stub: unexpected kubectl call: $*" >&2
exit 2
"#;

struct Estate {
    dir: PathBuf,
}

fn needs_tools() {
    for tool in ["jq", "curl"] {
        let ok = Command::new(tool)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
        assert!(
            ok,
            "node_disk_usage_sh: no {tool} on this box — the gate image has it, and a test \
             that cannot run must fail, never pass by returning early"
        );
    }
}

fn reg_node(id: &str, address: &str, role: &str, retired: bool) -> Value {
    json!({
        "id": id, "label": id, "address": address, "role": role, "roles": [],
        "cpu": 4, "memory_gb": 15, "disk_gb": 110, "notes": null, "retired": retired
    })
}

impl Estate {
    /// w-2 as the alarm of 2026-10-09 found it: 110 GiB of /var, 31 free,
    /// a gate pod with a large emptyDir, two Longhorn replicas on the node
    /// (one of a claimed volume, one failed and unclaimed) and one replica
    /// elsewhere that must not be counted.
    fn new(name: &str) -> Self {
        needs_tools();
        let dir = scratch_dir(name);
        std::fs::create_dir_all(dir.join("bin")).expect("bin");
        std::fs::create_dir_all(dir.join("state")).expect("state");
        write_exec(&dir.join("bin/sudo"), STUB);
        let e = Estate { dir };
        write_file(
            &e.dir.join("nodes.json"),
            &json!({"data": [
                reg_node("forge", &test_net_1(40).to_string(), "forge", false),
                reg_node("cp-1", &test_net_1(11).to_string(), "talos-control-plane", false),
                reg_node("w-1", &test_net_1(14).to_string(), "talos-worker", false),
                reg_node("w-2", &test_net_1(16).to_string(), "talos-worker", false),
                reg_node("w-3", &test_net_1(17).to_string(), "talos-worker", true),
            ]})
            .to_string(),
        );
        for (n, ip) in [
            ("cp-1", test_net_1(11)),
            ("w-1", test_net_1(14)),
            ("w-2", test_net_1(16)),
        ] {
            e.state(
                &format!("node-{n}.json"),
                &json!({
                    "kind": "Node",
                    "metadata": {"name": n},
                    "status": {
                        "addresses": [{"type": "InternalIP", "address": ip.to_string()}],
                        "images": [
                            {"names": ["reg.test/boss@sha256:aaaa", "reg.test/boss:v1"], "sizeBytes": 3 * GIB},
                            {"names": ["reg.test/gate-runner:v9"], "sizeBytes": 5 * GIB},
                            {"names": ["reg.test/pause@sha256:bbbb"], "sizeBytes": 1_000_000}
                        ]
                    }
                })
                .to_string(),
            );
            e.state(&format!("configz-{n}.json"), &kubelet_configz().to_string());
            e.state(
                &format!("summary-{n}.json"),
                &json!({
                    "node": {
                        "nodeName": n,
                        "fs": {"capacityBytes": 110 * GIB, "usedBytes": 79 * GIB, "availableBytes": 31 * GIB},
                        "runtime": {"imageFs": {"capacityBytes": 110 * GIB, "usedBytes": 20 * GIB, "availableBytes": 31 * GIB}}
                    },
                    "pods": [
                        {
                            "podRef": {"namespace": "kube-system", "name": "kube-proxy-x"},
                            "containers": [{"name": "kube-proxy", "rootfs": {"usedBytes": GIB / 10}, "logs": {"usedBytes": 0}}],
                            "volume": [],
                            "ephemeral-storage": {"usedBytes": GIB / 10}
                        },
                        {
                            "podRef": {"namespace": "boss-gates", "name": "gate-abc"},
                            "containers": [{"name": "gate", "rootfs": {"usedBytes": GIB / 2}, "logs": {"usedBytes": 2 * GIB}}],
                            "volume": [
                                {"name": "scratch", "usedBytes": 10 * GIB},
                                {"name": "work", "usedBytes": 7 * GIB, "pvcRef": {"namespace": "boss-gates", "name": "work"}}
                            ],
                            "ephemeral-storage": {"usedBytes": 12 * GIB + GIB / 2}
                        },
                        {
                            "podRef": {"namespace": "boss", "name": "sim-1"},
                            "containers": [{"name": "sim", "rootfs": {"usedBytes": GIB}, "logs": {"usedBytes": GIB}}],
                            "volume": [],
                            "ephemeral-storage": {"usedBytes": 2 * GIB}
                        }
                    ]
                })
                .to_string(),
            );
        }
        e.state(
            "replicas.longhorn.io.json",
            &json!([
                replica("pvc-a-r-1", "pvc-a", "w-2", true, false),
                replica("pvc-b-r-2", "pvc-b", "w-2", false, true),
                replica("pvc-a-r-3", "pvc-a", "w-1", true, false),
            ])
            .to_string(),
        );
        e.state(
            "volumes.longhorn.io.json",
            &json!([
                lh_volume(
                    "pvc-a",
                    30 * GIB,
                    21 * GIB,
                    Some(("boss", "pgdata-postgres-0"))
                ),
                lh_volume("pvc-b", 10 * GIB, 2 * GIB, None),
            ])
            .to_string(),
        );
        e.state(
            "lhnode-w-2.json",
            &json!({
                "metadata": {"name": "w-2", "namespace": "longhorn-system"},
                "spec": {"disks": {"default-disk-0804": {"path": "/var/lib/longhorn/", "storageReserved": 33 * GIB}}},
                "status": {"diskStatus": {"default-disk-0804": {
                    "diskUUID": "disk-uuid-1",
                    "storageMaximum": 110 * GIB, "storageScheduled": 40 * GIB, "storageAvailable": 31 * GIB
                }}}
            })
            .to_string(),
        );
        e
    }

    fn state(&self, file: &str, body: &str) {
        write_file(&self.dir.join("state").join(file), body);
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let path = format!(
            "{}:{}",
            self.dir.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut c = Command::new("bash");
        c.arg(repo_root().join(SCRIPT))
            .args(args)
            .env("PATH", path)
            .env_remove("HOME")
            .env_remove("BOSS_JOBS_URL")
            .env("BOSS_SOR_ENV", self.dir.join("absent-sor.env"))
            .env("BOSS_MACHINE_TOKEN_DIR", self.dir.join("no-machine-token"))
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

    /// Every door call, with the door's own prefix cut off.
    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("argv"))
            .unwrap_or_default()
            .lines()
            .map(|l| {
                l.split_once("--kubeconfig=/kc ")
                    .map(|(_, rest)| rest.to_string())
                    .unwrap_or_else(|| l.to_string())
            })
            .collect()
    }
}

fn replica(name: &str, volume: &str, node: &str, healthy: bool, failed: bool) -> Value {
    json!({
        "metadata": {"namespace": "longhorn-system", "name": name},
        "spec": {
            "volumeName": volume, "nodeID": node, "diskID": "disk-uuid-1",
            "dataDirectoryName": format!("{name}-data"),
            "healthyAt": if healthy { "2026-10-07T10:00:00Z" } else { "" },
            "failedAt": if failed { "2026-10-08T11:00:00Z" } else { "" }
        }
    })
}

fn lh_volume(name: &str, size: u64, actual: u64, pvc: Option<(&str, &str)>) -> Value {
    let mut v = json!({
        "metadata": {"namespace": "longhorn-system", "name": name},
        "spec": {"size": size.to_string()},
        "status": {"state": "attached", "actualSize": actual}
    });
    if let Some((ns, claim)) = pvc {
        v["status"]["kubernetesStatus"] = json!({"namespace": ns, "pvcName": claim});
    }
    v
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// The lines of one `== <title> ... ==` section, up to the next blank line.
fn section(stdout: &str, title: &str) -> Vec<String> {
    stdout
        .split("\n\n")
        .find(|block| block.starts_with(&format!("== {title}")))
        .unwrap_or_else(|| panic!("a {title:?} section:\n{stdout}"))
        .lines()
        .skip(1)
        .map(str::to_string)
        .collect()
}

#[test]
fn the_synthetic_estate_uses_reserved_addresses() {
    let estate = Estate::new("node-disk-reserved-addresses");
    let rows: Value =
        serde_json::from_str(&std::fs::read_to_string(estate.dir.join("nodes.json")).unwrap())
            .unwrap();
    for row in rows["data"].as_array().unwrap() {
        let address: std::net::Ipv4Addr = row["address"].as_str().unwrap().parse().unwrap();
        assert_eq!(
            &address.octets()[..3],
            &[192, 0, 2],
            "synthetic node {} must not carry this instance's LAN address",
            row["id"]
        );
    }
}

#[test]
fn node_disk_usage_preserves_unreported_bytes() {
    let e = Estate::new("node-disk-usage-unreported");
    let mut summary: Value = serde_json::from_str(
        &std::fs::read_to_string(e.dir.join("state/summary-w-2.json")).unwrap(),
    )
    .unwrap();
    let pods = summary["pods"].as_array_mut().unwrap();
    pods[0]["ephemeral-storage"]["usedBytes"] = json!(0);
    pods[1]["ephemeral-storage"] = json!({});
    pods[1]["containers"][0]["rootfs"]["usedBytes"] = json!("invalid");
    pods[1]["containers"][0]["logs"]["usedBytes"] = json!(-1);
    pods[1]["volume"][0]["usedBytes"] = Value::Null;
    e.state("summary-w-2.json", &summary.to_string());
    let mut node: Value =
        serde_json::from_str(&std::fs::read_to_string(e.dir.join("state/node-w-2.json")).unwrap())
            .unwrap();
    node["status"]["images"][0]["sizeBytes"] = Value::Null;
    e.state("node-w-2.json", &node.to_string());

    let result = e.run(&["w-2"], &[]);
    let out = text(&result);
    assert!(result.status.success(), "{out}");
    for expected in [
        "pod kube-system/kube-proxy-x: ephemeral 0.0 GiB",
        "pod boss-gates/gate-abc: ephemeral unreported GiB (container rootfs unreported GiB, logs unreported GiB, local volumes unreported GiB)",
        "3 pod(s), ephemeral usage incomplete (2 of 3 reported)",
        "image reg.test/boss:v1: unreported GiB",
        "nodefs remainder: unavailable",
    ] {
        assert!(out.contains(expected), "missing {expected:?}:\n{out}");
    }
}

#[test]
fn node_disk_usage_names_what_occupies_a_nodes_disk() {
    let e = Estate::new("node-disk-usage");
    let o = e.run(&["w-2"], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let stdout = String::from_utf8_lossy(&o.stdout).to_string();
    for want in [
        "node: w-2",
        "estate role: talos-worker",
        "nodefs: capacity 110.0 GiB, used 79.0 GiB, available 31.0 GiB",
        "imagefs: capacity 110.0 GiB, used 20.0 GiB, available 31.0 GiB",
        "longhorn disk default-disk-0804 (/var/lib/longhorn/): maximum 110.0 GiB, reserved 33.0 GiB, scheduled 40.0 GiB, available 31.0 GiB",
        "node-disk-usage: w-2 — nodefs used 79.0 of 110.0 GiB (31.0 available); imagefs used 20.0 GiB; 3 pod(s) use 14.6 GiB ephemeral; 2 longhorn replica(s), volume actual-size estimates for 2 distinct volume(s): 23.0 GiB",
    ] {
        assert!(stdout.contains(want), "says {want:?}:\n{stdout}");
    }
    // Pods, largest first; a claim's volume is not ephemeral storage.
    assert_eq!(
        section(&stdout, "pods on w-2 by ephemeral storage"),
        vec![
            "pod boss-gates/gate-abc: ephemeral 12.5 GiB (container rootfs 0.5 GiB, logs 2.0 GiB, local volumes 10.0 GiB)",
            "pod boss/sim-1: ephemeral 2.0 GiB (container rootfs 1.0 GiB, logs 1.0 GiB, local volumes 0.0 GiB)",
            "pod kube-system/kube-proxy-x: ephemeral 0.1 GiB (container rootfs 0.1 GiB, logs 0.0 GiB, local volumes 0.0 GiB)",
        ]
    );
    // Images, largest first, named by a tag where the Node lists one.
    assert_eq!(
        section(&stdout, "images on w-2 by size"),
        vec![
            "image reg.test/gate-runner:v9: 5.0 GiB",
            "image reg.test/boss:v1: 3.0 GiB",
            "image reg.test/pause@sha256:bbbb: 0.0 GiB",
        ]
    );
    // Only the replicas whose node is w-2, largest actual first.
    assert_eq!(
        section(&stdout, "longhorn replicas on w-2"),
        vec![
            "replica pvc-a-r-1: volume pvc-a (pvc boss/pgdata-postgres-0), size 30.0 GiB, volume actual 21.0 GiB, disk disk-uuid-1, healthy",
            "replica pvc-b-r-2: volume pvc-b (no claim), size 10.0 GiB, volume actual 2.0 GiB, disk disk-uuid-1, failed",
        ]
    );
    // READ-ONLY: every door call is a get, and the summary is the node's own.
    let calls = e.calls();
    assert!(
        calls.iter().all(|c| c.starts_with("get ")),
        "node-disk-usage only reads: {calls:?}"
    );
    assert!(
        calls
            .iter()
            .any(|c| c.starts_with("get --raw /api/v1/nodes/w-2/proxy/stats/summary")),
        "{calls:?}"
    );
    // Byte-identical across two reads of one state: no clock in stdout.
    let again = e.run(&["w-2"], &[]);
    assert_eq!(o.stdout, again.stdout);
}

/// Backlog 7aeae95b, run fbba5623 (2026-12-12). The read of w-1 at 00:08Z
/// (ops 5bec1825) printed imagefs used 160.3 GiB beside sixteen listed
/// images of about 5 GiB, and its reader called some 120 GiB of the
/// runtime's storage unnamed by subtracting the one from the other. The
/// two are different storage: containerd answers imagefs used as the sum
/// of its snapshots, the Node's image sizes are compressed content. What
/// the summary CAN split is the snapshot sum itself: each running
/// container's writable layer is one of those snapshots, so the summary
/// names 33.2 GiB of w-1's 160.3 by pod, and the 127.1 GiB left is held by
/// snapshots no running container writes. The fixture is that read's
/// shape: the dev pod's 33.2 GiB rootfs, a pod with no running container
/// (the kubelet serialises its empty list as null), and two small pods.
fn w1_imagefs_estate(name: &str) -> (Estate, Value) {
    let e = Estate::new(name);
    let summary = json!({
        "node": {
            "nodeName": "w-1",
            "fs": {"capacityBytes": 9289 * GIB / 10, "usedBytes": 7846 * GIB / 10, "availableBytes": 1443 * GIB / 10},
            "runtime": {"imageFs": {"capacityBytes": 9289 * GIB / 10, "usedBytes": 1603 * GIB / 10, "availableBytes": 1443 * GIB / 10}}
        },
        "pods": [
            {
                "podRef": {"namespace": "boss-dev", "name": "boss-dev-77b5956569-f42fd"},
                "containers": [
                    {"name": "dev", "rootfs": {"usedBytes": 332 * GIB / 10}, "logs": {"usedBytes": 0}}
                ],
                "volume": [{"name": "home", "usedBytes": 453 * GIB / 10}],
                "ephemeral-storage": {"usedBytes": 785 * GIB / 10}
            },
            {
                "podRef": {"namespace": "boss-dev", "name": "gate-done-x"},
                "containers": null,
                "volume": [],
                "ephemeral-storage": {"usedBytes": 0}
            },
            {
                "podRef": {"namespace": "kube-system", "name": "cilium-4fdwp"},
                "containers": [
                    {"name": "cilium-agent", "rootfs": {"usedBytes": 0}, "logs": {"usedBytes": 0}},
                    {"name": "mount-cgroup", "rootfs": {"usedBytes": 0}, "logs": {"usedBytes": 0}}
                ],
                "volume": [],
                "ephemeral-storage": {"usedBytes": 0}
            }
        ]
    });
    e.state("summary-w-1.json", &summary.to_string());
    (e, summary)
}

#[test]
fn node_disk_usage_splits_imagefs_by_running_containers_writable_layers() {
    let (e, _) = w1_imagefs_estate("node-disk-usage-imagefs-split");
    let o = e.run(&["w-1"], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let stdout = String::from_utf8_lossy(&o.stdout).to_string();
    assert_eq!(
        section(&stdout, "imagefs on w-1, split"),
        vec![
            "imagefs used 160.3 GiB: containerd answers this as the sum of its snapshots",
            "writable layers of running containers: 33.2 GiB, in 3 running container(s), each counted on the line of its pod above",
            "the rest: 127.1 GiB, in snapshots no running container writes — unpacked image layers, the writable layers of exited containers, and snapshots nothing references; this read cannot tell them apart",
            "the image sizes the Node lists are compressed content, not imagefs bytes, so none is subtracted here",
        ],
        "{stdout}"
    );
    // The remainder on nodefs stays unavailable: this splits imagefs only.
    assert!(stdout.contains("nodefs remainder: unavailable"), "{stdout}");
}

#[test]
fn node_disk_usage_does_not_split_imagefs_on_figures_it_cannot_prove() {
    // A running container whose writable layer is unreported leaves the
    // split unknown, never a remainder computed as if it were zero.
    let (e, mut summary) = w1_imagefs_estate("node-disk-usage-imagefs-unknown");
    summary["pods"][2]["containers"][1]["rootfs"]["usedBytes"] = json!("invalid");
    e.state("summary-w-1.json", &summary.to_string());
    let o = e.run(&["w-1"], &[]);
    let stdout = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(
        section(&stdout, "imagefs on w-1, split"),
        vec![
            "imagefs used 160.3 GiB: containerd answers this as the sum of its snapshots",
            "writable layers of running containers: unknown (1 of 3 running container(s) report no writable-layer size)",
            "the rest: unknown, because a writable layer above is unknown",
            "the image sizes the Node lists are compressed content, not imagefs bytes, so none is subtracted here",
        ],
        "{stdout}"
    );

    // A containers value that is not a list (nor the kubelet's null for
    // none) is a pod whose containers cannot be counted.
    let (e, mut summary) = w1_imagefs_estate("node-disk-usage-imagefs-uncountable");
    summary["pods"][1]["containers"] = json!("garbled");
    e.state("summary-w-1.json", &summary.to_string());
    let stdout = String::from_utf8_lossy(&e.run(&["w-1"], &[]).stdout).to_string();
    assert!(
        stdout.contains(
            "writable layers of running containers: unknown (1 pod(s) report containers that are not a list)"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains("the rest: unknown, because a writable layer above is unknown"),
        "{stdout}"
    );

    // Writable layers larger than the snapshot sum they belong to: the two
    // figures do not agree, so no difference is printed.
    let (e, mut summary) = w1_imagefs_estate("node-disk-usage-imagefs-exceeds");
    summary["node"]["runtime"]["imageFs"]["usedBytes"] = json!(30 * GIB);
    e.state("summary-w-1.json", &summary.to_string());
    let stdout = String::from_utf8_lossy(&e.run(&["w-1"], &[]).stdout).to_string();
    assert!(
        stdout.contains(
            "the rest: cannot split — the writable layers of running containers (33.2 GiB) exceed imagefs used (30.0 GiB), so the two figures do not describe one set of snapshots"
        ),
        "{stdout}"
    );

    // No imagefs used figure: nothing to split.
    let (e, mut summary) = w1_imagefs_estate("node-disk-usage-imagefs-none");
    summary["node"]["runtime"]["imageFs"]["usedBytes"] = Value::Null;
    e.state("summary-w-1.json", &summary.to_string());
    let stdout = String::from_utf8_lossy(&e.run(&["w-1"], &[]).stdout).to_string();
    assert_eq!(
        section(&stdout, "imagefs on w-1, split"),
        vec!["unavailable: the summary reports no imagefs used bytes"],
        "{stdout}"
    );
}

/// The kubelet's /configz as the kubelet serialises it (a KubeletConfiguration
/// under `kubeletconfig`, empty maps omitted), carrying the upstream defaults
/// for every field this read names: hard nodefs 10%, imagefs 15%, inodes 5%,
/// memory 100Mi, no soft thresholds, image GC at 85% down to 80%.
fn kubelet_configz() -> Value {
    json!({"kubeletconfig": {
        "enableServer": true,
        "evictionHard": {
            "imagefs.available": "15%", "imagefs.inodesFree": "5%",
            "memory.available": "100Mi", "nodefs.available": "10%", "nodefs.inodesFree": "5%"
        },
        "evictionPressureTransitionPeriod": "5m0s",
        "imageGCHighThresholdPercent": 85,
        "imageGCLowThresholdPercent": 80
    }})
}

/// Backlog 7aeae95b, alarm 54f5840a (2026-12-12). The alarm on w-1 said
/// DiskPressure was about 5 GiB away "on kubelet defaults", because no door
/// read the thresholds the kubelet actually runs with: node-disk-usage read
/// the kubelet's /stats/summary and never its /configz, one proxy path
/// over. The read is the same kind — a fixed GET of the node's proxy path
/// with the admin kubeconfig the forge already holds — and the summary it
/// already made supplies the figures each bytes threshold is compared to.
#[test]
fn node_disk_usage_reads_the_kubelets_eviction_thresholds() {
    let e = Estate::new("node-disk-usage-eviction");
    let o = e.run(&["w-2"], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let stdout = String::from_utf8_lossy(&o.stdout).to_string();
    assert_eq!(
        section(&stdout, "kubelet eviction thresholds on w-2"),
        vec![
            "hard nodefs.available: 10% = 11.0 GiB of nodefs capacity 110.0 GiB; nodefs available 31.0 GiB, 20.0 GiB above it",
            "hard nodefs.inodesFree: 5%",
            "hard imagefs.available: 15% = 16.5 GiB of imagefs capacity 110.0 GiB; imagefs available 31.0 GiB, 14.5 GiB above it",
            "hard imagefs.inodesFree: 5%",
            "hard containerfs.available: not set in the configz map",
            "hard containerfs.inodesFree: not set in the configz map",
            "hard, not disk signals: memory.available",
            "soft: none in the configz map (the kubelet omits an empty map)",
            "image garbage collection: starts at 85% of imagefs used, frees down to 80%",
            "any threshold crossed, hard or soft, sets DiskPressure at once whatever its grace period; a hard one evicts at once, a soft one only after its grace period",
        ],
        "{stdout}"
    );
    assert!(
        e.calls()
            .iter()
            .any(|c| c.starts_with("get --raw /api/v1/nodes/w-2/proxy/configz")),
        "{:?}",
        e.calls()
    );
    assert!(
        e.calls().iter().all(|c| c.starts_with("get ")),
        "{:?}",
        e.calls()
    );
}

#[test]
fn node_disk_usage_says_when_a_threshold_is_crossed_and_prints_no_value_it_cannot_read() {
    let e = Estate::new("node-disk-usage-eviction-crossed");
    let mut summary: Value = serde_json::from_str(
        &std::fs::read_to_string(e.dir.join("state/summary-w-2.json")).unwrap(),
    )
    .unwrap();
    summary["node"]["fs"]["availableBytes"] = json!(9 * GIB);
    e.state("summary-w-2.json", &summary.to_string());
    // A trailing newline is the other way a value can pass for well-formed:
    // jq's `$` matches before a final newline, so `5%\n` read as a
    // percentage and printed across two lines, and `10Gi\n` failed the
    // headroom's own capture and left an empty row — each with the run
    // clean (review 655346df, F1). The guards anchor with `\z`.
    e.state(
        "configz-w-2.json",
        &json!({"kubeletconfig": {
            "evictionHard": {"nodefs.available": "10Gi", "imagefs.available": "5\u{202e}%", "memory.available": "100Mi",
                "nodefs.inodesFree": "5%\n", "containerfs.available": "10Gi\n", "memory.available\n": "1Gi"},
            "evictionSoft": {"nodefs.available": "15%", "imagefs.available": "20Gi",
                "nodefs.inodesFree": "5%", "containerfs.inodesFree": "5%\n"},
            "evictionSoftGracePeriod": {"nodefs.available": "1m30s", "imagefs.available": "\u{1b}[2J",
                "nodefs.inodesFree": "1m\n", "containerfs.inodesFree": "1m"}
        }})
        .to_string(),
    );
    let o = e.run(&["w-2"], &[]);
    let out = text(&o);
    // A threshold whose value this read cannot recognise is a question it
    // did not answer: the run is not clean, and the value is not printed.
    assert_eq!(o.status.code(), Some(1), "{out}");
    let stdout = String::from_utf8_lossy(&o.stdout).to_string();
    assert_eq!(
        section(&stdout, "kubelet eviction thresholds on w-2"),
        vec![
            "hard nodefs.available: 10Gi = 10.0 GiB; nodefs available 9.0 GiB, 1.0 GiB BELOW it",
            "hard nodefs.inodesFree: unrecognised value, not printed",
            "hard imagefs.available: unrecognised value, not printed",
            "hard imagefs.inodesFree: not set in the configz map",
            "hard containerfs.available: unrecognised value, not printed",
            "hard containerfs.inodesFree: not set in the configz map",
            "hard, not disk signals: memory.available and 1 unnamed",
            "soft nodefs.available: 15% = 16.5 GiB of nodefs capacity 110.0 GiB; nodefs available 9.0 GiB, 7.5 GiB BELOW it; grace period 1m30s",
            "soft nodefs.inodesFree: 5%; grace period unrecognised, not printed",
            "soft imagefs.available: 20Gi = 20.0 GiB; imagefs available 31.0 GiB, 11.0 GiB above it; grace period unrecognised, not printed",
            "soft imagefs.inodesFree: not set in the configz map",
            "soft containerfs.available: not set in the configz map",
            "soft containerfs.inodesFree: unrecognised value, not printed",
            "image garbage collection: thresholds unreported",
            "any threshold crossed, hard or soft, sets DiskPressure at once whatever its grace period; a hard one evicts at once, a soft one only after its grace period",
            "CANNOT ANSWER — the kubelet's /configz carries an eviction value this read does not recognise, so it is not printed",
        ],
        "{stdout}"
    );
    assert!(
        !out.contains('\u{202e}') && !out.contains('\u{1b}'),
        "{out}"
    );
    // Every other section still prints.
    assert!(stdout.contains("replica pvc-a-r-1"), "{stdout}");
}

/// Review 655346df, F3: an image garbage collection threshold the kubelet
/// reported but this read cannot read (a string, a fraction, out of range)
/// printed "thresholds unreported" with the run clean. Reported and
/// unreadable is a question not answered; only an absent field is
/// unreported.
#[test]
fn node_disk_usage_tells_an_unreadable_image_gc_threshold_from_an_unreported_one() {
    for (case, high, low, clean, line) in [
        (
            "string",
            json!("85"),
            json!(80),
            false,
            "image garbage collection: unrecognised threshold, not printed",
        ),
        (
            "fraction",
            json!(85.5),
            json!(80),
            false,
            "image garbage collection: unrecognised threshold, not printed",
        ),
        (
            "over-100",
            json!(85),
            json!(101),
            false,
            "image garbage collection: unrecognised threshold, not printed",
        ),
        (
            "absent",
            Value::Null,
            json!(80),
            true,
            "image garbage collection: thresholds unreported",
        ),
    ] {
        let e = Estate::new(&format!("node-disk-usage-image-gc-{case}"));
        let mut configz = kubelet_configz();
        let k = configz["kubeletconfig"].as_object_mut().unwrap();
        for (field, v) in [
            ("imageGCHighThresholdPercent", high),
            ("imageGCLowThresholdPercent", low),
        ] {
            // Null stands for absent: the field left out, as the kubelet
            // serialises one it does not hold.
            if v.is_null() {
                k.remove(field);
            } else {
                k.insert(field.to_string(), v);
            }
        }
        e.state("configz-w-2.json", &configz.to_string());
        let o = e.run(&["w-2"], &[]);
        let out = text(&o);
        let stdout = String::from_utf8_lossy(&o.stdout).to_string();
        let lines = section(&stdout, "kubelet eviction thresholds on w-2");
        assert!(lines.iter().any(|l| l == line), "{case}: {stdout}");
        let refused = lines.iter().any(|l| {
            l == "CANNOT ANSWER — the kubelet's /configz carries an image garbage collection threshold that is not a whole percentage, so it is not printed"
        });
        assert_eq!(refused, !clean, "{case}: {stdout}");
        assert_eq!(o.status.success(), clean, "{case}: {out}");
        assert!(
            !lines
                .iter()
                .any(|l| l.contains("85.5") || l.contains("101")),
            "{case}: {stdout}"
        );
    }
}

#[test]
fn node_disk_usage_prints_thresholds_without_headroom_when_the_summary_is_unread() {
    let e = Estate::new("node-disk-usage-eviction-no-summary");
    let o = e.run(&["w-2"], &[("STUB_SUMMARY_FAIL", "1")]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    let stdout = String::from_utf8_lossy(&o.stdout).to_string();
    let lines = section(&stdout, "kubelet eviction thresholds on w-2");
    assert_eq!(
        lines[0], "hard nodefs.available: 10%; headroom unknown: the summary was not read",
        "{stdout}"
    );
    assert_eq!(
        lines[2], "hard imagefs.available: 15%; headroom unknown: the summary was not read",
        "{stdout}"
    );
}

#[test]
fn node_disk_usage_refuses_a_configz_that_is_not_a_kubelet_configuration() {
    for (case, body) in [
        (
            "status",
            json!({"kind": "Status", "status": "Failure"}).to_string(),
        ),
        (
            "hard-not-a-map",
            json!({"kubeletconfig": {"evictionHard": "nodefs.available<10%"}}).to_string(),
        ),
        ("html", "<html>bad gateway</html>".to_string()),
    ] {
        let e = Estate::new(&format!("node-disk-usage-configz-{case}"));
        e.state("configz-w-2.json", &body);
        let o = e.run(&["w-2"], &[]);
        let out = text(&o);
        assert_eq!(o.status.code(), Some(1), "{case}: {out}");
        assert!(
            out.contains("== kubelet eviction thresholds on w-2 (unread) =="),
            "{case}: {out}"
        );
        assert!(out.contains("CANNOT ANSWER"), "{case}: {out}");
        assert!(
            !out.contains("bad gateway"),
            "{case}: the body is not echoed: {out}"
        );
        assert!(out.contains("nodefs: capacity"), "{case}: {out}");
    }
}

#[test]
fn node_disk_usage_marks_missing_volume_estimates_and_counts_each_volume_once() {
    let e = Estate::new("node-disk-usage-incomplete-volume-estimates");
    e.state(
        "replicas.longhorn.io.json",
        &json!([
            replica("known-first", "pvc-known", "w-2", true, false),
            replica("known-second", "pvc-known", "w-2", false, true),
            replica("missing", "pvc-missing", "w-2", true, false),
            replica("unreported-first", "pvc-unreported", "w-2", true, false),
            replica("unreported-second", "pvc-unreported", "w-2", true, false),
            replica("malformed", "pvc-malformed", "w-2", true, false),
            replica("negative", "pvc-negative", "w-2", true, false),
            replica("zero", "pvc-zero", "w-2", true, false),
            replica("elsewhere", "pvc-elsewhere", "w-1", true, false),
        ])
        .to_string(),
    );
    let mut unreported = lh_volume("pvc-unreported", GIB, 0, None);
    unreported["status"] = json!({"state": "attached"});
    let mut malformed = lh_volume("pvc-malformed", GIB, 0, None);
    malformed["status"]["actualSize"] = json!("bad size");
    let mut negative = lh_volume("pvc-negative", GIB, 0, None);
    negative["status"]["actualSize"] = json!(-12);
    let mut zero = lh_volume("pvc-zero", GIB, 0, None);
    zero["status"]["actualSize"] = json!("0");
    e.state(
        "volumes.longhorn.io.json",
        &json!([
            lh_volume("pvc-known", 10 * GIB, 2 * GIB, None),
            unreported,
            malformed,
            negative,
            zero,
            lh_volume("pvc-elsewhere", 10 * GIB, 5 * GIB, None),
        ])
        .to_string(),
    );

    let o = e.run(&["w-2"], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    for want in [
        "8 longhorn replica(s), volume actual-size estimates: incomplete (2.0 GiB from 2 of 6 distinct volume(s), 4 unknown)",
        "CANNOT ANSWER — Longhorn volume actual-size estimates are incomplete",
        "replica missing: volume pvc-missing is not in volumes.longhorn.io",
        "replica unreported-first: volume pvc-unreported (no claim), size 1.0 GiB, volume actual unknown",
        "replica malformed: volume pvc-malformed (no claim), size 1.0 GiB, volume actual unknown",
        "replica negative: volume pvc-negative (no claim), size 1.0 GiB, volume actual unknown",
        "replica zero: volume pvc-zero (no claim), size 1.0 GiB, volume actual 0.0 GiB",
        "nodefs: capacity 110.0 GiB",
        "longhorn disk default-disk-0804",
    ] {
        assert!(out.contains(want), "says {want:?}:\n{out}");
    }
}

#[test]
fn node_disk_usage_does_not_print_zero_when_every_volume_estimate_is_unknown() {
    let e = Estate::new("node-disk-usage-no-volume-estimates");
    e.state("volumes.longhorn.io.json", "[]");
    let o = e.run(&["w-2"], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(
        out.contains("2 longhorn replica(s), volume actual-size estimates: unknown (0 of 2 distinct volume(s) reported a size)"),
        "{out}"
    );
}

#[test]
fn node_disk_usage_does_not_count_unnamed_references_as_a_distinct_volume() {
    let e = Estate::new("node-disk-usage-unnamed-volume-references");
    let mut missing = replica("missing", "unused", "w-2", true, false);
    missing["spec"]
        .as_object_mut()
        .unwrap()
        .remove("volumeName");
    let mut malformed = replica("malformed", "unused", "w-2", true, false);
    malformed["spec"]["volumeName"] = json!({"unexpected": true});
    e.state(
        "replicas.longhorn.io.json",
        &json!([
            replica("known", "pvc-a", "w-2", true, false),
            missing,
            replica("blank", " ", "w-2", true, false),
            malformed,
        ])
        .to_string(),
    );
    let o = e.run(&["w-2"], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    for want in [
        "4 longhorn replica(s), volume actual-size estimates: unknown (3 replica(s) have no usable volume name)",
        "replica known: volume pvc-a (pvc boss/pgdata-postgres-0), size 30.0 GiB, volume actual 21.0 GiB",
        "replica missing: volume name unknown",
        "replica blank: volume name unknown",
        "replica malformed: volume name unknown",
    ] {
        assert!(out.contains(want), "says {want:?}:\n{out}");
    }
}

#[test]
fn node_disk_usage_refuses_a_node_outside_the_cluster_before_any_door() {
    let e = Estate::new("node-disk-usage-refuse");
    for args in [
        vec!["forge"],
        vec!["w-9"],
        vec!["w-3"],
        vec!["W-2"],
        vec!["w-2", "extra"],
        vec![],
    ] {
        let o = e.run(&args, &[]);
        assert_eq!(o.status.code(), Some(78), "{args:?}: {}", text(&o));
    }
    assert!(
        e.calls().is_empty(),
        "a refusal opens no door: {:?}",
        e.calls()
    );
    let o = e.run(&["cp-1"], &[]);
    assert!(
        o.status.success(),
        "a read may look at a control plane: {}",
        text(&o)
    );
}

#[test]
fn node_disk_usage_that_cannot_read_a_section_is_not_a_clean_answer() {
    // No evidence is not a pass: a read that could not look must not
    // render as a node with nothing on it.
    for (switch, what, still) in [
        ("STUB_SUMMARY_FAIL", "stats/summary", "replica pvc-a-r-1"),
        ("STUB_SUMMARY_EMPTY", "stats/summary", "replica pvc-a-r-1"),
        (
            "STUB_LONGHORN_FAIL",
            "replicas.longhorn.io",
            "nodefs: capacity",
        ),
        ("STUB_CONFIGZ_FAIL", "proxy/configz", "nodefs: capacity"),
    ] {
        let e = Estate::new(&format!("node-disk-usage-{switch}"));
        let o = e.run(&["w-2"], &[(switch, "1")]);
        let out = text(&o);
        assert_eq!(o.status.code(), Some(1), "{switch}: {out}");
        assert!(out.contains("CANNOT ANSWER"), "{switch}: {out}");
        assert!(
            out.contains(what),
            "{switch} names what could not be read: {out}"
        );
        assert!(
            out.contains(still),
            "{switch}: the sections that could be read are still printed: {out}"
        );
    }
}

#[test]
fn node_disk_usage_says_so_when_longhorn_holds_no_such_node() {
    let e = Estate::new("node-disk-usage-no-lhnode");
    let o = e.run(&["w-1"], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains("longhorn node: NOT FOUND — nodes.longhorn.io holds no w-1"),
        "{out}"
    );
    assert!(out.contains("replica pvc-a-r-3"), "{out}");
}

/// Backlog fda4cf37 (the review of car 2d28fc01, run 75ec59af). One volume
/// whose `.status` is not an object stops the replica and volume join, and
/// the read printed "could not be read for a join" beside every orphan and
/// still exited 0. The volume has no replica on the node, so the replica
/// rows read cleanly and only the join is unread.
#[test]
fn node_disk_usage_that_cannot_join_replicas_to_volumes_is_not_a_clean_answer() {
    const WHY: &str = "replicas.longhorn.io and volumes.longhorn.io could not be read for a join";
    let e = Estate::new("node-disk-usage-unread-volume-join");
    let mut broken = lh_volume("pvc-c", 10 * GIB, GIB, None);
    broken["status"] = json!("attached");
    e.state(
        "volumes.longhorn.io.json",
        &json!([
            lh_volume("pvc-a", 30 * GIB, 21 * GIB, None),
            lh_volume("pvc-b", 10 * GIB, 2 * GIB, None),
            broken,
        ])
        .to_string(),
    );
    e.state(
        "orphans.json",
        &orphan_list(
            vec![orphan(
                "orphan-1",
                "w-2",
                "replica",
                json!({"DiskUUID": "disk-uuid-1", "DataName": "pvc-a-r-9"}),
                false,
            )],
            json!({"resourceVersion": "700"}),
        ),
    );
    let o = e.run(&["w-2"], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert_unread_once(&o, WHY);
    for still in [
        "replica pvc-a-r-1: volume pvc-a",
        "longhorn disk default-disk-0804 (/var/lib/longhorn/): maximum 110.0 GiB",
        "orphan orphan-1: replica, disk default-disk-0804 (disk-uuid-1)",
        "less longhorn replicas:",
    ] {
        assert!(out.contains(still), "{still:?} is still printed: {out}");
    }
    assert!(out.contains(&format!("ownership unjoined: {WHY}")), "{out}");
    assert!(out.contains(&format!("volume unjoined: {WHY}")), "{out}");
}

/// One CANNOT ANSWER line, carrying `why` and the reader's own words, and
/// the same words once in the closing refusal.
fn assert_unread_once(o: &Output, why: &str) {
    let stdout = String::from_utf8_lossy(&o.stdout).to_string();
    let said: Vec<&str> = stdout
        .lines()
        .filter(|l| l.starts_with("CANNOT ANSWER"))
        .collect();
    assert_eq!(said.len(), 1, "one unread section, said once: {}", text(o));
    assert!(
        said[0].starts_with(&format!("CANNOT ANSWER — {why}: jq: error")),
        "{said:?}"
    );
    let stderr = String::from_utf8_lossy(&o.stderr).to_string();
    let refusal = stderr
        .lines()
        .find(|l| l.contains("FAILED"))
        .unwrap_or_default();
    assert_eq!(refusal.matches(why).count(), 1, "{stderr}");
}

/// The same fallback one section down: the Longhorn node's disks. A value
/// that stops the listing alone left an empty section and exit 0, so it is
/// unread too; a value that stops both is said once.
#[test]
fn node_disk_usage_that_cannot_join_the_nodes_disks_is_not_a_clean_answer() {
    let list = orphan_list(
        vec![orphan(
            "orphan-1",
            "w-2",
            "replica",
            json!({"DiskUUID": "disk-uuid-1", "DataName": "pvc-a-r-9"}),
            false,
        )],
        json!({"resourceVersion": "700"}),
    );
    let disks = |uuid: Value, scheduled: Value| {
        json!({"diskStatus": {"default-disk-0804": {
            "diskUUID": uuid, "storageMaximum": 110 * GIB,
            "storageScheduled": scheduled, "storageAvailable": 31 * GIB
        }}})
    };
    const JOIN: &str = "the disks of nodes.longhorn.io could not be read for a join";
    const LIST: &str = "the disks of nodes.longhorn.io could not be listed";
    const ROW: &str = "longhorn disk default-disk-0804 (/var/lib/longhorn/): maximum 110.0 GiB";
    let unjoined = format!("disk disk-uuid-1 (unjoined: {JOIN})");
    for (name, status, why, still) in [
        // Both the listing and the join stop.
        ("status", json!("ready"), JOIN, unjoined.as_str()),
        // Only the join stops: the disk's row still prints.
        ("uuid", disks(json!(["u"]), json!(0)), JOIN, ROW),
        // Only the listing stops: the orphan is still joined to its disk.
        (
            "figure",
            disks(json!("disk-uuid-1"), json!({})),
            LIST,
            "orphan orphan-1: replica, disk default-disk-0804 (disk-uuid-1)",
        ),
    ] {
        let e = Estate::new(&format!("node-disk-usage-unread-disks-{name}"));
        e.state("orphans.json", &list);
        e.state(
            "lhnode-w-2.json",
            &json!({
                "metadata": {"name": "w-2", "namespace": "longhorn-system"},
                "spec": {"disks": {"default-disk-0804": {"path": "/var/lib/longhorn/", "storageReserved": 33 * GIB}}},
                "status": status
            })
            .to_string(),
        );
        let o = e.run(&["w-2"], &[]);
        let out = text(&o);
        assert_eq!(o.status.code(), Some(1), "{name}: {out}");
        assert_unread_once(&o, why);
        for still in [
            still,
            "replica pvc-a-r-1: volume pvc-a",
            "nodefs used: 79.0 GiB",
        ] {
            assert!(out.contains(still), "{name}: {still:?} is printed: {out}");
        }
    }
}

/// A cut message says it was cut (backlog fda4cf37): a reader of 200
/// characters could not tell a whole message from the start of one. The
/// mark is inside the 200, and a message of exactly 200 is left whole.
#[test]
fn node_disk_usage_marks_a_message_it_cuts() {
    let e = Estate::new("node-disk-usage-cut-message");
    for (length, printed) in [
        (200, "m".repeat(200)),
        (201, format!("{}... [cut]", "m".repeat(191))),
    ] {
        let mut o = orphan(
            "orphan-1",
            "w-2",
            "replica",
            json!({"DiskUUID": "disk-uuid-1", "DataName": "pvc-a-r-9"}),
            false,
        );
        o["status"]["conditions"] =
            json!([{"type": "Error", "status": "True", "message": "m".repeat(length)}]);
        e.state(
            "orphans.json",
            &orphan_list(vec![o], json!({"resourceVersion": "700"})),
        );
        let o = e.run(&["w-2"], &[]);
        assert!(o.status.success(), "{}", text(&o));
        assert_eq!(printed.chars().count(), 200);
        assert!(
            text(&o).contains(&format!("Error True, message \"{printed}\"; ")),
            "{length}: {}",
            text(&o)
        );
    }
}

fn orphan(name: &str, node: &str, kind: &str, params: Value, deleting: bool) -> Value {
    let mut o = json!({
        "apiVersion": "longhorn.io/v1beta2", "kind": "Orphan",
        "metadata": {"namespace": "longhorn-system", "name": name,
                     "uid": format!("{name}-uid"), "resourceVersion": "40"},
        "spec": {"nodeID": node, "orphanType": kind, "parameters": params},
        "status": {"ownerID": node, "conditions": []}
    });
    if deleting {
        o["metadata"]["deletionTimestamp"] = json!("2026-11-10T00:00:00Z");
    }
    o
}

fn orphan_list(items: Vec<Value>, meta: Value) -> String {
    json!({"apiVersion": "longhorn.io/v1beta2", "kind": "OrphanList", "metadata": meta, "items": items})
        .to_string()
}

/// Backlog 7aeae95b (2026-11-10, still true 2026-11-23): cp-1's nodefs
/// held about 106 GiB that no section of this read named, and the
/// candidate the packet named — Longhorn replica data no live replica
/// owns — is what Longhorn records as `orphans.longhorn.io`, which this
/// read never asked for. Design 3627da44 decides the shape: name each
/// orphan on the node with its type, its disk joined to the disks the
/// Longhorn node declares, and its identity; never present a count as
/// bytes (an Orphan carries no size); and treat a partial list as unread,
/// never as an empty one.
///
/// The review of car 499b43cc (run f6c42e2f, 2026-12-04) found two things
/// this test now pins. Each row prints the orphan's OWN DiskName and
/// DiskPath, as data: the path is what ties an orphan's bytes to nodefs
/// (/var/lib/longhorn) rather than to a separate Longhorn disk, and an
/// orphan whose UUID the node no longer declares had no location at all.
/// And the list's resourceVersion — the store's revision, which moves with
/// every write anywhere in the cluster — rides on stderr, never stdout,
/// so two reads of one node's state stay byte-identical. The fixtures use
/// orphanType "replica", the value Longhorn v1.11.3 emits for replica data
/// (remove-longhorn-disk.sh cites orphan.go).
#[test]
fn node_disk_usage_names_the_longhorn_orphans_on_the_node() {
    let e = Estate::new("node-disk-usage-orphans");
    let disk = |uuid: &str, data: &str| {
        json!({"DiskName": "default-disk-0804", "DiskUUID": uuid,
               "DiskPath": "/var/lib/longhorn/", "DataName": data})
    };
    e.state(
        "orphans.json",
        &orphan_list(
            vec![
                orphan(
                    "orphan-b",
                    "w-2",
                    "replica",
                    json!({"DiskName": "disk-before-reregister", "DiskUUID": "disk-uuid-gone",
                           "DiskPath": "/var/mnt/longhorn-old/", "DataName": "pvc-old-r-2"}),
                    true,
                ),
                orphan(
                    "orphan-a",
                    "w-2",
                    "replica",
                    disk("disk-uuid-1", "pvc-old-r-1"),
                    false,
                ),
                orphan(
                    "orphan-c",
                    "w-2",
                    "engine-instance",
                    json!({"InstanceName": "pvc-x-e-0"}),
                    false,
                ),
                orphan(
                    "orphan-elsewhere",
                    "w-1",
                    "replica",
                    disk("disk-uuid-9", "pvc-y-r-1"),
                    false,
                ),
            ],
            json!({"resourceVersion": "456"}),
        ),
    );
    let orphans_456 = std::fs::read_to_string(e.dir.join("state").join("orphans.json")).unwrap();
    let o = e.run(&["w-2"], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let stdout = String::from_utf8_lossy(&o.stdout).to_string();
    assert_eq!(
        section(&stdout, "longhorn orphans on w-2"),
        vec![
            "orphan orphan-a: replica, disk default-disk-0804 (disk-uuid-1), reported disk name default-disk-0804 path /var/lib/longhorn/, data pvc-old-r-1, uid orphan-a-uid; no replica on w-2 names this data directory; its name begins with no volume volumes.longhorn.io lists",
            "orphan orphan-b: replica, disk disk-uuid-gone (not a disk nodes.longhorn.io declares on w-2), reported disk name disk-before-reregister path /var/mnt/longhorn-old/, data pvc-old-r-2, uid orphan-b-uid, DELETING since 2026-11-10T00:00:00Z; no replica on w-2 names this data directory; its name begins with no volume volumes.longhorn.io lists",
            "orphan orphan-c: engine-instance, disk unreported, reported location none, instance pvc-x-e-0, uid orphan-c-uid; not replica data",
            "by disk: disk default-disk-0804 (disk-uuid-1) 1; disk disk-uuid-gone (not a disk nodes.longhorn.io declares on w-2) 1; disk unreported 1",
            "by ownership: no replica, name of no listed volume 2; not replica data 1",
            "an Orphan object carries no size: this names what holds data, not how much",
        ]
    );
    // The heading counts this node's orphans only. A namespace-wide count
    // moved with an orphan on another node, so two reads of one node's
    // state printed different stdout (review 499b43cc, N1).
    assert!(
        stdout.contains("== longhorn orphans on w-2 (3) =="),
        "{stdout}"
    );
    assert!(!stdout.contains("in longhorn-system"), "{stdout}");
    assert!(
        stdout.contains("; 3 longhorn orphan(s), unsized\n"),
        "the closing line counts them, and says it is a count: {stdout}"
    );
    // The list's revision is provenance, on stderr; stdout carries none of
    // it, so a cluster write elsewhere cannot change this node's answer.
    let stderr = String::from_utf8_lossy(&o.stderr).to_string();
    assert!(
        stderr.contains("orphans.longhorn.io read as one complete list at resourceVersion 456"),
        "{stderr}"
    );
    assert!(!stdout.contains("456"), "{stdout}");
    e.state(
        "orphans.json",
        &orphans_456.replace(
            "\"resourceVersion\":\"456\"",
            "\"resourceVersion\":\"81234599\"",
        ),
    );
    let moved = e.run(&["w-2"], &[]);
    assert!(moved.status.success(), "{}", text(&moved));
    assert!(
        String::from_utf8_lossy(&moved.stderr).contains("resourceVersion 81234599"),
        "the fixture moved the list's revision: {}",
        text(&moved)
    );
    assert_eq!(
        o.stdout, moved.stdout,
        "two reads of one node's state, the cluster's revision moved between them"
    );
    // The orphan list is the server's own body, read with one fixed GET;
    // a path an orphan reports is printed (above), never followed.
    let calls = e.calls();
    assert!(calls.iter().all(|c| c.starts_with("get ")), "{calls:?}");
    assert!(
        calls.iter().any(|c| c
            == "get --raw /apis/longhorn.io/v1beta2/namespaces/longhorn-system/orphans --request-timeout=20s"),
        "{calls:?}"
    );
    assert!(
        !calls.iter().any(|c| c.contains("/var/lib/longhorn")),
        "{calls:?}"
    );

    // An orphan on a node Longhorn holds no node object for keeps its disk
    // UUID, unjoined — and a node with none says none, off a complete list.
    let quiet = e.run(&["w-1"], &[]);
    let q = String::from_utf8_lossy(&quiet.stdout).to_string();
    assert!(quiet.status.success(), "{}", text(&quiet));
    assert!(
        q.contains("orphan orphan-elsewhere: replica, disk disk-uuid-9 (unjoined: nodes.longhorn.io holds no w-1), reported disk name default-disk-0804 path /var/lib/longhorn/, data pvc-y-r-1"),
        "{q}"
    );
    e.state(
        "orphans.json",
        &orphan_list(vec![], json!({"resourceVersion": "457"})),
    );
    let none = e.run(&["w-2"], &[]);
    assert!(none.status.success(), "{}", text(&none));
    assert_eq!(
        section(
            &String::from_utf8_lossy(&none.stdout),
            "longhorn orphans on w-2"
        ),
        vec!["none"]
    );

    // A partial list is unread, never empty: a continue token, remaining
    // items, no resourceVersion, a generic List or no list at all.
    for (label, body) in [
        (
            "continue",
            orphan_list(
                vec![],
                json!({"resourceVersion": "458", "continue": "next"}),
            ),
        ),
        (
            "remaining",
            orphan_list(
                vec![],
                json!({"resourceVersion": "458", "remainingItemCount": 3}),
            ),
        ),
        ("no rv", orphan_list(vec![], json!({}))),
        (
            "generic",
            json!({"apiVersion": "v1", "kind": "List", "metadata": {"resourceVersion": ""}, "items": []})
                .to_string(),
        ),
        ("empty", String::new()),
    ] {
        e.state("orphans.json", &body);
        let o = e.run(&["w-2"], &[]);
        let out = text(&o);
        assert_eq!(o.status.code(), Some(1), "{label}: {out}");
        assert!(out.contains("CANNOT ANSWER"), "{label}: {out}");
        assert!(out.contains("orphans.longhorn.io"), "{label}: {out}");
        assert!(
            out.contains("longhorn orphans unread"),
            "{label}: the closing line says so: {out}"
        );
        assert!(
            out.contains("replica pvc-a-r-1"),
            "{label}: the other sections still print: {out}"
        );
    }

    // A value an orphan reports is free text, some of it made on the host
    // (a directory name, a path). One carrying a control character could
    // print as a second row, or as "none", so the section is unread rather
    // than printed (review f6c42e2f, finding 4).
    e.state(
        "orphans.json",
        &orphan_list(
            vec![orphan(
                "orphan-a",
                "w-2",
                "replica",
                disk("disk-uuid-1", "pvc-old-r-1\norphan forged: replica"),
                false,
            )],
            json!({"resourceVersion": "459"}),
        ),
    );
    let forged = e.run(&["w-2"], &[]);
    let fo = text(&forged);
    assert_eq!(forged.status.code(), Some(1), "{fo}");
    assert!(fo.contains("CANNOT ANSWER"), "{fo}");
    assert!(fo.contains("longhorn orphans unread"), "{fo}");
    assert!(!fo.contains("\norphan forged"), "{fo}");

    // Below 32 is not the whole of it (review 499b43cc, N3): NEL (U+0085)
    // and the C1 controls, the line and paragraph separators (U+2028,
    // U+2029) that some readers break a line on, and the bidi formatting
    // characters that reorder what a reader sees (U+202E, U+2066) are
    // refused the same way.
    for (label, c) in [
        ("NEL", '\u{85}'),
        ("C1 CSI", '\u{9b}'),
        ("LINE SEPARATOR", '\u{2028}'),
        ("PARAGRAPH SEPARATOR", '\u{2029}'),
        ("RIGHT-TO-LEFT OVERRIDE", '\u{202e}'),
        ("LEFT-TO-RIGHT ISOLATE", '\u{2066}'),
        ("RIGHT-TO-LEFT MARK", '\u{200f}'),
    ] {
        e.state(
            "orphans.json",
            &orphan_list(
                vec![orphan(
                    "orphan-a",
                    "w-2",
                    "replica",
                    disk(
                        "disk-uuid-1",
                        &format!("pvc-old-r-1{c}orphan forged: replica"),
                    ),
                    false,
                )],
                json!({"resourceVersion": "459"}),
            ),
        );
        let forged = e.run(&["w-2"], &[]);
        let fo = text(&forged);
        assert_eq!(forged.status.code(), Some(1), "{label}: {fo}");
        assert!(fo.contains("longhorn orphans unread"), "{label}: {fo}");
        assert!(
            !fo.contains("== longhorn orphans on w-2 (1) =="),
            "{label}: {fo}"
        );
        // The refusal names the value without carrying the character on.
        assert!(!fo.contains(c), "{label}: {fo}");
    }

    // Bounded: fifty rows are named, the rest counted, the count complete.
    let many: Vec<Value> = (0..57)
        .map(|i| {
            orphan(
                &format!("orphan-{i:03}"),
                "w-2",
                "replica",
                disk("disk-uuid-1", &format!("pvc-z-r-{i}")),
                false,
            )
        })
        .collect();
    e.state(
        "orphans.json",
        &orphan_list(many, json!({"resourceVersion": "500"})),
    );
    let o = e.run(&["w-2"], &[]);
    assert!(o.status.success(), "{}", text(&o));
    let lines = section(
        &String::from_utf8_lossy(&o.stdout),
        "longhorn orphans on w-2",
    );
    assert_eq!(
        lines.iter().filter(|l| l.starts_with("orphan ")).count(),
        50
    );
    assert!(
        lines.contains(
            &"... 7 more orphan(s) on w-2, not listed; the count above and by disk is complete"
                .to_string()
        ),
        "{lines:?}"
    );
    assert!(
        lines.contains(&"by disk: disk default-disk-0804 (disk-uuid-1) 57".to_string()),
        "{lines:?}"
    );
}

/// Backlog 7aeae95b, run cba4427e (2026-12-11). The read of cp-1 at
/// 04:28Z that day (ops 103d5ac6) named seven replica orphans on its one
/// Longhorn disk, /var/lib/longhorn, and still about 106 GiB that no
/// section sizes. David's answer to design 3627da44 Q1 refuses a reclaim on
/// a control plane until a dedicated scope decision AND ownership evidence
/// are recorded; the design asks each candidate's in-use and ownership
/// checks first. This read already holds both lists that answer them, so
/// each orphan row now says, from Longhorn's own records: whether a replica
/// on the node names its data directory (spec.dataDirectoryName, compared
/// as a whole string), and whether its name begins with the name of a
/// volume volumes.longhorn.io lists. The second is a fact about two
/// strings, never a claim about how Longhorn names a directory — its
/// v1.11.3 source read on 2026-12-11 shows no helper that maps a data
/// directory to a volume. A replica that reports no data directory, or a
/// list that was not read, is said, never answered as "none".
#[test]
fn node_disk_usage_says_who_owns_each_orphan() {
    let e = Estate::new("node-disk-usage-orphan-owners");
    let rep = |name: &str, vol: &str, node: &str, dir: Option<&str>| {
        let mut r = replica(name, vol, node, true, false);
        match dir {
            Some(d) => r["spec"]["dataDirectoryName"] = json!(d),
            None => {
                r["spec"]
                    .as_object_mut()
                    .unwrap()
                    .remove("dataDirectoryName");
            }
        }
        r
    };
    let replicas = |extra: Vec<Value>| {
        let mut all = vec![
            rep(
                "pvc-1111-r-aaaa0001",
                "pvc-1111",
                "w-2",
                Some("pvc-1111-0a1b2c3d"),
            ),
            rep(
                "pvc-2222-r-bbbb0002",
                "pvc-2222",
                "w-2",
                Some("pvc-2222-11112222"),
            ),
            rep(
                "pvc-3333-r-cccc0003",
                "pvc-3333",
                "w-1",
                Some("pvc-3333-33334444"),
            ),
        ];
        all.extend(extra);
        json!(all).to_string()
    };
    e.state("replicas.longhorn.io.json", &replicas(vec![]));
    e.state(
        "volumes.longhorn.io.json",
        &json!([
            lh_volume("pvc-1111", 10 * GIB, GIB, None),
            lh_volume("pvc-2222", 10 * GIB, GIB, None),
            lh_volume("pvc-3333", 10 * GIB, GIB, None),
        ])
        .to_string(),
    );
    let data = |d: &str| {
        json!({"DiskName": "default-disk-0804", "DiskUUID": "disk-uuid-1",
               "DiskPath": "/var/lib/longhorn/", "DataName": d})
    };
    e.state(
        "orphans.json",
        &orphan_list(
            vec![
                orphan(
                    "orphan-1",
                    "w-2",
                    "replica",
                    data("pvc-1111-0a1b2c3d"),
                    false,
                ),
                orphan(
                    "orphan-2",
                    "w-2",
                    "replica",
                    data("pvc-2222-9f8e7d6c"),
                    false,
                ),
                orphan(
                    "orphan-3",
                    "w-2",
                    "replica",
                    data("pvc-9999-deadbeef"),
                    false,
                ),
                orphan(
                    "orphan-4",
                    "w-2",
                    "replica",
                    data("pvc-3333-33334444"),
                    false,
                ),
                orphan(
                    "orphan-5",
                    "w-2",
                    "engine-instance",
                    json!({"InstanceName": "pvc-x-e-0"}),
                    false,
                ),
            ],
            json!({"resourceVersion": "600"}),
        ),
    );
    let o = e.run(&["w-2"], &[]);
    assert!(o.status.success(), "{}", text(&o));
    let lines = section(
        &String::from_utf8_lossy(&o.stdout),
        "longhorn orphans on w-2",
    );
    let tail = |name: &str| -> String {
        lines
            .iter()
            .find(|l| l.starts_with(&format!("orphan {name}:")))
            .and_then(|l| l.split_once("; "))
            .map(|(_, t)| t.to_string())
            .unwrap_or_else(|| panic!("a row for {name}: {lines:?}"))
    };
    assert_eq!(
        tail("orphan-1"),
        "IN USE: a replica on w-2 names this data directory (pvc-1111-r-aaaa0001); its name begins with volume pvc-1111, which volumes.longhorn.io lists"
    );
    assert_eq!(
        tail("orphan-2"),
        "no replica on w-2 names this data directory; its name begins with volume pvc-2222, which volumes.longhorn.io lists"
    );
    assert_eq!(
        tail("orphan-3"),
        "no replica on w-2 names this data directory; its name begins with no volume volumes.longhorn.io lists"
    );
    // A replica on another node names that directory on ITS disk, not on
    // this one: data on w-2's disk is in use only by a replica on w-2.
    assert_eq!(
        tail("orphan-4"),
        "no replica on w-2 names this data directory; its name begins with volume pvc-3333, which volumes.longhorn.io lists"
    );
    assert_eq!(tail("orphan-5"), "not replica data");
    assert!(
        lines.contains(
            &"by ownership: named by a replica 1; no replica, name of a listed volume 2; no replica, name of no listed volume 1; not replica data 1"
                .to_string()
        ),
        "{lines:?}"
    );

    // A replica on the node that reports no data directory makes every
    // replica orphan's use unknown — never "no replica names it".
    e.state(
        "replicas.longhorn.io.json",
        &replicas(vec![rep("pvc-4444-r-dddd0004", "pvc-1111", "w-2", None)]),
    );
    let blind = e.run(&["w-2"], &[]);
    assert!(blind.status.success(), "{}", text(&blind));
    let b = String::from_utf8_lossy(&blind.stdout).to_string();
    assert!(
        b.contains("data pvc-2222-9f8e7d6c, uid orphan-2-uid; in use unknown: 1 replica(s) on w-2 report no data directory; its name begins with volume pvc-2222, which volumes.longhorn.io lists"),
        "{b}"
    );
    assert!(
        b.contains("by ownership: named by a replica 1; in use unknown 3; not replica data 1"),
        "a replica naming the directory still says so: {b}"
    );

    // A volume list that reads back empty while replicas exist is no
    // evidence that a volume is gone: the join is not made.
    e.state("replicas.longhorn.io.json", &replicas(vec![]));
    e.state("volumes.longhorn.io.json", "[]");
    let empty = e.run(&["w-2"], &[]);
    let eo = String::from_utf8_lossy(&empty.stdout).to_string();
    assert!(
        eo.contains("uid orphan-3-uid; ownership unjoined: volumes.longhorn.io listed no volume while replicas.longhorn.io lists 3 replica(s)"),
        "{eo}"
    );
    assert!(!eo.contains("begins with no volume"), "{eo}");

    // Replicas that could not be read leave every replica orphan unjoined,
    // and the run is not a clean answer.
    e.state("replicas.longhorn.io.json", "{}");
    e.state(
        "volumes.longhorn.io.json",
        &json!([lh_volume("pvc-1111", 10 * GIB, GIB, None)]).to_string(),
    );
    let unread = e.run(&["w-2"], &[]);
    let uo = String::from_utf8_lossy(&unread.stdout).to_string();
    assert_eq!(unread.status.code(), Some(1), "{}", text(&unread));
    assert!(
        uo.contains("uid orphan-1-uid; ownership unjoined: replicas.longhorn.io and volumes.longhorn.io were not read"),
        "{uo}"
    );
    assert!(
        uo.contains("by ownership: unjoined 4; not replica data 1"),
        "{uo}"
    );
    assert!(!uo.contains("no replica on w-2"), "{uo}");
}

/// Backlog 7aeae95b, run 7be90bbf (2026-12-13). The read of cp-1 at 06:57Z
/// that day (ops 67e754c3) named seven replica orphans whose names begin
/// with volumes Longhorn still lists, and said nothing of two facts design
/// 3627da44 asks of a candidate before any reclaim is proposed: what the
/// orphan's own controller reports of it, and whether the volume is whole
/// without it. Both are in lists this read already holds. The first is not
/// a detail: deleting an Orphan whose DataCleanable is not True removes the
/// object and leaves its data on the disk (Longhorn v1.11.3,
/// orphan_controller.go, read 2026-12-13). A replica holding the orphan's
/// own directory never counts toward the volume being whole without it, and
/// a figure Longhorn does not report reads as unknown, never as whole.
#[test]
fn node_disk_usage_says_what_each_orphans_removal_would_rest_on() {
    let e = Estate::new("node-disk-usage-orphan-evidence");
    let rep = |name: &str, vol: &str, node: &str, dir: &str| {
        let mut r = replica(name, vol, node, true, false);
        r["spec"]["dataDirectoryName"] = json!(dir);
        r
    };
    let vol = |name: &str, state: &str, robustness: &str, wanted: Value| {
        let mut v = lh_volume(name, 10 * GIB, GIB, None);
        v["spec"]["numberOfReplicas"] = wanted;
        v["status"]["state"] = json!(state);
        v["status"]["robustness"] = json!(robustness);
        v
    };
    let mut leaving = rep("f-2", "pvc-6666", "cp-1", "pvc-6666-b");
    leaving["metadata"]["deletionTimestamp"] = json!("2026-12-13T00:00:00Z");
    let replicas = vec![
        rep("a-1", "pvc-1111", "w-1", "pvc-1111-a"),
        rep("a-2", "pvc-1111", "cp-1", "pvc-1111-b"),
        rep("b-1", "pvc-2222", "w-1", "pvc-2222-a"),
        replica("b-2", "pvc-2222", "cp-1", true, true),
        rep("c-1", "pvc-3333", "w-1", "pvc-3333-a"),
        rep("c-2", "pvc-3333", "w-2", "pvc-3333-orphan"),
        rep("d-1", "pvc-4444", "w-1", "pvc-4444-a"),
        rep("d-2", "pvc-4444", "cp-1", "pvc-4444-b"),
        rep("e-1", "pvc-5555", "w-1", "pvc-5555-a"),
        rep("f-1", "pvc-6666", "w-1", "pvc-6666-a"),
        leaving,
    ];
    e.state(
        "replicas.longhorn.io.json",
        &Value::Array(replicas.clone()).to_string(),
    );
    e.state(
        "volumes.longhorn.io.json",
        &json!([
            vol("pvc-1111", "attached", "healthy", json!(2)),
            vol("pvc-2222", "attached", "degraded", json!(2)),
            vol("pvc-3333", "attached", "healthy", json!(2)),
            vol("pvc-4444", "detached", "unknown", json!(2)),
            vol("pvc-5555", "attached", "healthy", Value::Null),
            lh_volume("pvc-7777", 10 * GIB, GIB, None),
            vol("pvc-6666", "attached", "healthy", json!(2)),
        ])
        .to_string(),
    );
    let with = |name: &str, dir: &str, conditions: Value| {
        let mut o = orphan(
            name,
            "w-2",
            "replica",
            json!({"DiskName": "default-disk-0804", "DiskUUID": "disk-uuid-1",
                   "DiskPath": "/var/lib/longhorn/", "DataName": dir}),
            false,
        );
        o["status"]["conditions"] = conditions;
        o
    };
    let clean = || json!([{"type": "DataCleanable", "status": "True"}, {"type": "Error", "status": "False"}]);
    let mut instance = orphan(
        "orphan-8",
        "w-2",
        "engine-instance",
        json!({"InstanceName": "pvc-x-e-0"}),
        false,
    );
    instance["status"]["conditions"] =
        json!([{"type": "InstanceExist", "status": "True", "reason": "running"}]);
    let mut elsewhere = with("orphan-9", "pvc-1111-z", clean());
    elsewhere["spec"]["nodeID"] = json!("w-1");
    let mut unowned = with(
        "orphan-7",
        "pvc-9999-x",
        json!([{"type": "Error", "status": "True", "message": "failed to delete\norphan forged: replica"}]),
    );
    unowned["status"]["ownerID"] = json!("");
    let orphans = vec![
        with("orphan-1", "pvc-1111-x", clean()),
        with(
            "orphan-2",
            "pvc-2222-x",
            json!([{"type": "DataCleanable", "status": "False", "reason": "DiskChanged"}, {"type": "Error", "status": "False"}]),
        ),
        with("orphan-3", "pvc-3333-orphan", clean()),
        with("orphan-4", "pvc-4444-x", clean()),
        with("orphan-5", "pvc-5555-x", clean()),
        with("orphan-6", "pvc-6666-x", clean()),
        unowned,
        instance,
        elsewhere,
    ];
    let list = orphan_list(orphans, json!({"resourceVersion": "700"}));
    e.state("orphans.json", &list);
    const TITLE: &str = "longhorn orphan evidence on w-2";
    let o = e.run(&["w-2"], &[]);
    assert!(o.status.success(), "{}", text(&o));
    let stdout = String::from_utf8_lossy(&o.stdout).to_string();
    let whole = "owner w-2, DataCleanable True, Error False";
    assert_eq!(
        section(&stdout, TITLE),
        vec![
            format!("orphan orphan-1: {whole}; volume pvc-1111: attached, healthy, 2 of 2 wanted replica(s) healthy apart from this directory (cp-1, w-1)"),
            "orphan orphan-2: owner w-2, DataCleanable False (DiskChanged), Error False; volume pvc-2222: attached, degraded, 1 of 2 wanted replica(s) healthy apart from this directory (w-1)".to_string(),
            format!("orphan orphan-3: {whole}; volume pvc-3333: attached, healthy, 1 of 2 wanted replica(s) healthy apart from this directory (w-1)"),
            format!("orphan orphan-4: {whole}; volume pvc-4444: detached, robustness unknown, 2 of 2 wanted replica(s) healthy apart from this directory (cp-1, w-1)"),
            format!("orphan orphan-5: {whole}; volume pvc-5555: attached, healthy, 1 replica(s) healthy apart from this directory (w-1), wanted count unreported"),
            format!("orphan orphan-6: {whole}; volume pvc-6666: attached, healthy, 1 of 2 wanted replica(s) healthy apart from this directory (w-1)"),
            "orphan orphan-7: owner unreported, DataCleanable unreported, Error True, message \"failed to delete?orphan forged: replica\"; its name begins with no listed volume".to_string(),
            "orphan orphan-8: owner w-2, InstanceExist True (running), Error unreported; not replica data".to_string(),
            "by controller, replica data: DataCleanable True 5; DataCleanable False 1; DataCleanable unreported 1".to_string(),
            "by volume, replica data: whole without it 1; not whole without it 3; unknown 2; no listed volume 1".to_string(),
            "Longhorn's records as read, a replica healthy by its healthyAt, failedAt and deletion time: what a removal would rest on, never permission for one".to_string(),
        ]
    );

    // A volume that reports neither robustness nor a wanted count keeps its
    // row, and is unknown: it is never dropped, and never whole.
    e.state(
        "orphans.json",
        &orphan_list(
            vec![
                with("orphan-1", "pvc-7777-x", clean()),
                with("orphan-2", "", clean()),
            ],
            json!({"resourceVersion": "702"}),
        ),
    );
    let o = e.run(&["w-2"], &[]);
    let lines = section(&String::from_utf8_lossy(&o.stdout), TITLE);
    assert_eq!(
        lines[0],
        format!(
            "orphan orphan-1: {whole}; volume pvc-7777: attached, robustness unreported, 0 replica(s) healthy apart from this directory, wanted count unreported"
        )
    );
    assert!(
        lines.contains(&"by volume, replica data: unknown 2".to_string()),
        "{lines:?}"
    );
    assert_eq!(
        lines[1],
        format!("orphan orphan-2: {whole}; volume unknown: no data name")
    );
    e.state("orphans.json", &list);

    // A healthy replica on this node that names no directory may be the one
    // holding the orphan's data, so it does not count as another copy.
    let mut blind = replicas.clone();
    blind[1]["spec"]["nodeID"] = json!("w-2");
    blind[1]["spec"]["dataDirectoryName"] = json!("");
    e.state(
        "replicas.longhorn.io.json",
        &Value::Array(blind).to_string(),
    );
    let o = e.run(&["w-2"], &[]);
    let lines = section(&String::from_utf8_lossy(&o.stdout), TITLE);
    assert!(
        lines[0].ends_with("1 of 2 wanted replica(s) healthy apart from this directory (w-1)"),
        "{lines:?}"
    );
    assert!(
        lines.contains(
            &"by volume, replica data: not whole without it 4; unknown 2; no listed volume 1"
                .to_string()
        ),
        "{lines:?}"
    );

    // Lists that were not read leave every volume unjoined, never whole.
    e.state("replicas.longhorn.io.json", "{}");
    let o = e.run(&["w-2"], &[]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let lines = section(&String::from_utf8_lossy(&o.stdout), TITLE);
    assert_eq!(
        lines[0],
        format!(
            "orphan orphan-1: {whole}; volume unjoined: replicas.longhorn.io and volumes.longhorn.io were not read"
        )
    );
    assert!(
        lines.contains(&"by volume, replica data: unjoined 7".to_string()),
        "{lines:?}"
    );

    // An orphan list that was not read, or that names none here, has no
    // evidence section: the section above already says which.
    for body in [
        String::new(),
        orphan_list(vec![], json!({"resourceVersion": "701"})),
    ] {
        e.state("orphans.json", &body);
        let o = e.run(&["w-2"], &[]);
        assert!(
            !String::from_utf8_lossy(&o.stdout).contains("longhorn orphan evidence"),
            "{}",
            text(&o)
        );
    }
}

/// Backlog 7aeae95b, run 05f0fa0a (2026-12-13). Every reader of this verb
/// did one subtraction by hand, and one of them (54f5840a's) took the wrong
/// figures. Design 3627da44 lets the read print it as "a clearly labeled
/// approximate arithmetic comparison, its formula/limitations and unknown
/// categories", never as an exact remainder. The fixture is the read of
/// cp-1 of 2026-12-11 04:28Z (ops 103d5ac6): nodefs 163.1 of 236.2 GiB,
/// imagefs and containerfs both 7.4, four healthy replicas estimated at
/// 49.4 GiB on the one Longhorn disk, and orphans nothing sizes.
fn cp1_estate(name: &str) -> (Estate, Value) {
    let e = Estate::new(name);
    let capacity = 2362 * GIB / 10;
    let images = json!({"time": "2026-12-11T04:28:10Z", "capacityBytes": capacity, "usedBytes": 74 * GIB / 10, "availableBytes": 731 * GIB / 10});
    let summary = json!({
        "node": {
            "nodeName": "cp-1",
            "fs": {"time": "2026-12-11T04:28:14Z", "capacityBytes": capacity, "usedBytes": 1631 * GIB / 10, "availableBytes": 731 * GIB / 10},
            "runtime": {"imageFs": images.clone(), "containerFs": images}
        },
        "pods": [
            {
                "podRef": {"namespace": "kube-system", "name": "cilium-a"},
                "containers": [{"name": "agent", "rootfs": {"usedBytes": GIB}, "logs": {"usedBytes": GIB / 2}}],
                "ephemeral-storage": {"usedBytes": GIB + GIB / 2}
            },
            {
                "podRef": {"namespace": "kube-system", "name": "done-b"},
                "containers": null,
                "ephemeral-storage": {"usedBytes": GIB / 2}
            }
        ]
    });
    e.state("summary-cp-1.json", &summary.to_string());
    let actual = [235 * GIB / 10, 165 * GIB / 10, 91 * GIB / 10, 2 * GIB / 10];
    e.state(
        "replicas.longhorn.io.json",
        &Value::Array(
            (0..actual.len())
                .map(|i| replica(&format!("r-{i}"), &format!("pvc-{i}"), "cp-1", true, false))
                .collect(),
        )
        .to_string(),
    );
    e.state(
        "volumes.longhorn.io.json",
        &Value::Array(
            actual
                .iter()
                .enumerate()
                .map(|(i, a)| lh_volume(&format!("pvc-{i}"), 20 * GIB, *a, None))
                .collect(),
        )
        .to_string(),
    );
    e.state(
        "lhnode-cp-1.json",
        &lh_node("cp-1", "/var/lib/longhorn", json!(capacity)).to_string(),
    );
    e.state(
        "orphans.json",
        &orphan_list(
            vec![
                orphan(
                    "orphan-a",
                    "cp-1",
                    "replica",
                    json!({"DataName": "x-1", "DiskUUID": "disk-uuid-1"}),
                    false,
                ),
                orphan(
                    "orphan-b",
                    "cp-1",
                    "replica",
                    json!({"DataName": "x-2", "DiskUUID": "disk-uuid-1"}),
                    false,
                ),
            ],
            json!({"resourceVersion": "7"}),
        ),
    );
    (e, summary)
}

fn lh_node(node: &str, path: &str, maximum: Value) -> Value {
    json!({
        "metadata": {"name": node, "namespace": "longhorn-system"},
        "spec": {"disks": {"disk-a": {"path": path, "storageReserved": GIB}}},
        "status": {"diskStatus": {"disk-a": {
            "diskUUID": "disk-uuid-1", "storageMaximum": maximum, "storageScheduled": GIB, "storageAvailable": GIB
        }}}
    })
}

const ARITHMETIC: &str = "nodefs arithmetic on";
const NOT_RECLAIM: &str = "this is arithmetic between figures read at different times, not a measurement, not ownership and not bytes to reclaim; a volume's actual size is Longhorn's estimate, not what its replica allocates here";
const UNMEASURED: &str = "no read here measures etcd, host logs, containerd's compressed image content or data directories Longhorn does not record: what they hold is inside that figure too";

#[test]
fn node_disk_usage_states_what_its_figures_leave_unexplained_on_nodefs() {
    let (e, _) = cp1_estate("node-disk-usage-arithmetic");
    let o = e.run(&["cp-1"], &[]);
    assert!(o.status.success(), "{}", text(&o));
    let stdout = String::from_utf8_lossy(&o.stdout).to_string();
    assert_eq!(
        section(&stdout, ARITHMETIC),
        vec![
            "nodefs used: 163.1 GiB",
            "less imagefs used: 7.4 GiB (its capacity is nodefs's to the byte, so it is read as the same filesystem; containerfs reports the same figures and is not subtracted again)",
            "less pod logs and local storage: 1.0 GiB (2 pod(s), each pod's ephemeral bytes without its container layers, which imagefs already holds)",
            "less longhorn replicas: 49.3 GiB (4 healthy replica(s) on a disk whose capacity is nodefs's to the byte, each at its volume's actual-size estimate)",
            "left unexplained: 105.4 GiB, approximately",
            "the 2 longhorn orphan(s) named above are unsized: what they hold on nodefs is inside that figure, so what is neither named nor an orphan's is at most that",
            UNMEASURED,
            NOT_RECLAIM,
        ],
        "{stdout}"
    );
    // The exact remainder stays unavailable beside it (design 3627da44).
    assert!(
        stdout.contains("nodefs remainder: unavailable as an exact figure"),
        "{stdout}"
    );
    // When each figure was taken is stated apart from stdout, which two
    // reads of one state still print byte for byte.
    let stderr = String::from_utf8_lossy(&o.stderr).to_string();
    assert!(
        stderr.contains("nodefs used is as of 2026-12-11T04:28:14Z and imagefs used as of 2026-12-11T04:28:10Z; Longhorn's volume estimates and disk capacities report no time"),
        "{stderr}"
    );
    assert!(!stdout.contains("2026-12-11T04"), "{stdout}");
    assert_eq!(o.stdout, e.run(&["cp-1"], &[]).stdout);
}

/// One line of the arithmetic, found by how it starts.
fn arithmetic_line(o: &Output, starts: &str) -> String {
    let stdout = String::from_utf8_lossy(&o.stdout).to_string();
    section(&stdout, ARITHMETIC)
        .into_iter()
        .find(|l| l.starts_with(starts))
        .unwrap_or_else(|| panic!("a line starting {starts:?}:\n{stdout}"))
}

/// An unknown figure leaves the remainder unknown and is never subtracted
/// as zero. What the known figures leave is printed only as a bound.
#[test]
fn node_disk_usage_leaves_the_remainder_unknown_when_a_figure_is_unknown() {
    type Change = fn(&Estate, &mut Value);
    let cases: [(&str, Change, &str, &str); 8] = [
        (
            "imagefs",
            |_, s| s["node"]["runtime"]["imageFs"]["usedBytes"] = Value::Null,
            "less imagefs used: unknown (the summary reports no imagefs used bytes)",
            "112.8",
        ),
        (
            "containerfs",
            |_, s| s["node"]["runtime"]["containerFs"]["usedBytes"] = json!(GIB),
            "less imagefs used: unknown (containerfs reports other figures than imagefs, and which bytes are on nodefs is not established)",
            "112.8",
        ),
        (
            "imagefs-capacity",
            |_, s| {
                for fs in ["imageFs", "containerFs"] {
                    s["node"]["runtime"][fs]["capacityBytes"] = json!(2362 * GIB / 10 - 4096);
                }
            },
            "less imagefs used: unknown (whether it is on nodefs is not established: its capacity is unreported, or close to nodefs's and not equal)",
            "112.8",
        ),
        (
            "ephemeral",
            |_, s| s["pods"][1]["ephemeral-storage"] = json!({}),
            "less pod logs and local storage: unknown (1 of 2 pod(s) report ephemeral, container layer or log bytes this read cannot use)",
            "106.4",
        ),
        (
            "layers-exceed",
            |_, s| s["pods"][0]["ephemeral-storage"]["usedBytes"] = json!(GIB / 4),
            "less pod logs and local storage: unknown (1 of 2 pod(s) report ephemeral, container layer or log bytes this read cannot use)",
            "106.4",
        ),
        (
            "failed-replica",
            |e, _| {
                e.state(
                    "replicas.longhorn.io.json",
                    &json!([
                        replica("r-0", "pvc-0", "cp-1", true, false),
                        replica("r-1", "pvc-1", "cp-1", false, true),
                    ])
                    .to_string(),
                );
            },
            "less longhorn replicas: unknown (1 of 2 replica(s) are on nodefs without being healthy or without a volume estimate)",
            "154.7",
        ),
        (
            "disk-capacity",
            |e, _| {
                e.state(
                    "lhnode-cp-1.json",
                    &lh_node("cp-1", "/var/lib/longhorn", json!(2362 * GIB / 10 - 4096))
                        .to_string(),
                );
            },
            "less longhorn replicas: unknown (4 of 4 replica(s) are on a disk this read cannot place on or off nodefs)",
            "154.7",
        ),
        (
            "no-longhorn-node",
            |e, _| std::fs::remove_file(e.dir.join("state/lhnode-cp-1.json")).unwrap(),
            "less longhorn replicas: unknown (4 of 4 replica(s) are on a disk this read cannot place on or off nodefs)",
            "154.7",
        ),
    ];
    for (name, change, line, at_most) in cases {
        let (e, mut summary) = cp1_estate(&format!("node-disk-usage-arithmetic-{name}"));
        change(&e, &mut summary);
        e.state("summary-cp-1.json", &summary.to_string());
        let o = e.run(&["cp-1"], &[]);
        let starts = line.split(": ").next().unwrap();
        assert_eq!(arithmetic_line(&o, starts), line, "{name}");
        assert_eq!(
            arithmetic_line(&o, "left unexplained"),
            format!(
                "left unexplained: unknown, because a figure above is unknown; at most {at_most} GiB, which is nodefs used less the known figures only"
            ),
            "{name}"
        );
    }

    // A section that was not read at all.
    let (e, _) = cp1_estate("node-disk-usage-arithmetic-no-longhorn");
    let o = e.run(&["cp-1"], &[("STUB_LONGHORN_FAIL", "1")]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(
        arithmetic_line(&o, "less longhorn replicas"),
        "less longhorn replicas: unknown (the replicas and their volumes were not read)"
    );
    assert_eq!(
        arithmetic_line(&o, "the longhorn orphans"),
        "the longhorn orphans were not read: what any hold on nodefs is inside that figure, unnamed"
    );
    let o = e.run(&["cp-1"], &[("STUB_SUMMARY_FAIL", "1")]);
    let stdout = String::from_utf8_lossy(&o.stdout).to_string();
    assert_eq!(
        section(&stdout, ARITHMETIC),
        vec!["unavailable: the summary that holds nodefs used was not read, or reports none"],
        "{stdout}"
    );
}

/// Only bytes on nodefs are subtracted from nodefs: a replica on another
/// disk, or an imagefs of its own, is named as elsewhere and left out.
#[test]
fn node_disk_usage_subtracts_only_what_is_on_nodefs() {
    let (e, mut summary) = cp1_estate("node-disk-usage-arithmetic-elsewhere");
    for fs in ["imageFs", "containerFs"] {
        summary["node"]["runtime"][fs]["capacityBytes"] = json!(500 * GIB);
    }
    e.state("summary-cp-1.json", &summary.to_string());
    e.state(
        "lhnode-cp-1.json",
        &lh_node("cp-1", "/var/mnt/u-longhorn", json!(900 * GIB)).to_string(),
    );
    let o = e.run(&["cp-1"], &[]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(
        arithmetic_line(&o, "less imagefs used"),
        "less imagefs used: 0.0 GiB (it is another filesystem, of 500.0 GiB)"
    );
    assert_eq!(
        arithmetic_line(&o, "less longhorn replicas"),
        "less longhorn replicas: 0.0 GiB (0 healthy replica(s) on a disk whose capacity is nodefs's to the byte, each at its volume's actual-size estimate; 4 on another filesystem, not subtracted)"
    );
    assert_eq!(
        arithmetic_line(&o, "left unexplained"),
        "left unexplained: 162.1 GiB, approximately"
    );
}

/// Figures that add to more than nodefs used contradict each other: that is
/// said, never clamped to zero (design 3627da44).
#[test]
fn node_disk_usage_says_when_its_figures_exceed_nodefs_used() {
    let (e, mut summary) = cp1_estate("node-disk-usage-arithmetic-exceeds");
    summary["node"]["fs"]["usedBytes"] = json!(40 * GIB);
    e.state("summary-cp-1.json", &summary.to_string());
    let o = e.run(&["cp-1"], &[]);
    let want = "left unexplained: cannot be stated — the known figures above exceed nodefs used by 17.7 GiB, so they do not describe one set of bytes";
    assert_eq!(arithmetic_line(&o, "left unexplained"), want);
    // With no figure left, nothing is said to be inside it.
    assert!(!text(&o).contains("inside that figure"), "{}", text(&o));
    // So do the known figures alone, when another is unknown.
    summary["pods"][1]["ephemeral-storage"] = json!({});
    e.state("summary-cp-1.json", &summary.to_string());
    let o = e.run(&["cp-1"], &[]);
    assert_eq!(
        arithmetic_line(&o, "left unexplained"),
        want.replace("17.7", "16.7")
    );
}

#[test]
fn the_verb_file_bounds_what_a_packet_can_ask() {
    let p = repo_root().join("infra/ops/verbs/node-disk-usage.json");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(&p).expect("the verb file"))
        .expect("the verb file is JSON");
    assert_eq!(v["hosts"], json!(["forge"]));
    assert_eq!(v["argv"], json!([SCRIPT, "{1}"]), "the node, nothing else");
    assert_eq!(v["params"][0]["name"], "node");
    assert!(v["params"][0].get("default").is_none(), "names its node");
    assert!(v["timeout"].as_u64().is_some());
    let about = v["about"].as_str().unwrap_or_default();
    assert!(about.starts_with("READ-ONLY"), "{about}");
    // Seven reads now (alarm 54f5840a): the registry 15 s, seven kubectl
    // reads 170 s at worst, the door image's first pull 120 s.
    assert!(about.contains("/configz"), "{about}");
    assert!(about.contains("left unexplained"), "{about}");
    assert!(v["timeout"].as_u64().unwrap() >= 15 + 170 + 120, "{v}");
    assert!(!about.contains("MUTATING"), "{about}");
    assert!(v["effect"].is_null(), "a read declares no effect");
    // The script writes the orphan list's moving resourceVersion to stderr
    // so stdout is the node's state alone; without separate capture the
    // runner records the two streams together and the promise is lost
    // (review 499b43cc, N2).
    assert_eq!(v["capture"], "separate-streams", "{p:?}");
}

// The first attribution slice collects complete, bounded source documents;
// it does not interpret an orphan count or a volume's actualSize as disk bytes.
#[test]
fn disk_evidence_retains_native_documents_without_inventing_allocated_bytes() {
    let e = Estate::new("disk-evidence-native-documents");
    let stub = STUB.replace("case \"$1 $2\" in", "[ ! -f \"$S/deny-$2\" ] || { echo 'Forbidden: original native denial' >&2; exit 1; }\ncase \"$1 $2\" in").replace(
        "\"get node\")",
        r#""get namespace" | "get daemonset" | "get customresourcedefinition")
    echo 'fixture native warning' >&2
    cat "$S/$2.json"; exit 0 ;;
"get orphans.longhorn.io")
    # kubectl v1.33.3 ordinary get reassembles this generic envelope;
    # it loses the server's resourceVersion and pagination witness.
    echo 'fixture native warning' >&2
    jq '{apiVersion:"v1",kind:"List",metadata:{resourceVersion:""},items:.items}' "$S/orphans.longhorn.io.json"
    exit $? ;;
"get node")"#,
    ).replace(
        "\"get --raw\")",
        r#""get --raw")
    if [ "$3" = /apis/longhorn.io/v1beta2/namespaces/longhorn-system/orphans ]; then
        [ "$#" -eq 4 ] && [ "$4" = --request-timeout=20s ] || { echo 'stub: raw read has unexpected flags' >&2; exit 2; }
        [ ! -f "$S/deny-orphans.longhorn.io" ] || { echo 'Forbidden: original native denial' >&2; exit 1; }
        echo 'fixture native warning' >&2
        cat "$S/orphans.longhorn.io.json"; exit 0
    fi"#,
    );
    write_exec(&e.dir.join("bin/sudo"), &stub);
    let identity = |kind: &str, name: &str, namespace: Option<&str>| {
        let mut v = json!({"apiVersion":"v1","kind":kind,"metadata":{"name":name,"uid":format!("{name}-uid"),"resourceVersion":"123"}});
        if let Some(ns) = namespace {
            v["metadata"]["namespace"] = json!(ns);
        }
        v
    };
    let ns = identity("Namespace", "longhorn-system", None);
    e.state("namespace.json", &ns.to_string());
    let mut node = identity("Node", "w-2", None);
    node["status"] = json!({"addresses":[{"type":"InternalIP","address":test_net_1(16).to_string()}],"nodeInfo":{"kubeletVersion":"v1.33.3","osImage":"Talos (v1.10.7)"}});
    e.state("node-w-2.json", &node.to_string());
    let mut ds = identity("DaemonSet", "longhorn-manager", Some("longhorn-system"));
    ds["apiVersion"] = json!("apps/v1");
    ds["spec"] = json!({"template":{"spec":{"containers":[{"name":"longhorn-manager","image":"longhornio/longhorn-manager:v1.11.3"}]}}});
    e.state("daemonset.json", &ds.to_string());
    let mut crd = identity("CustomResourceDefinition", "orphans.longhorn.io", None);
    crd["apiVersion"] = json!("apiextensions.k8s.io/v1");
    crd["spec"] = json!({"group":"longhorn.io","scope":"Namespaced","names":{"plural":"orphans","kind":"Orphan","listKind":"OrphanList"},"versions":[{"name":"v1beta2","served":true,"storage":true,"schema":{"openAPIV3Schema":{"type":"object"}}}]});
    e.state("customresourcedefinition.json", &crd.to_string());
    let orphans = json!({"apiVersion":"longhorn.io/v1beta2","kind":"OrphanList","metadata":{"resourceVersion":"456"},"items":[{"apiVersion":"longhorn.io/v1beta2","kind":"Orphan","metadata":{"name":"unmeasured","namespace":"longhorn-system","uid":"orphan-uid","resourceVersion":"450"},"spec":{"nodeID":"w-2","orphanType":"replica","parameters":{"DiskPath":"/do/not/follow","DiskUUID":"disk-uuid-1"}},"status":{"conditions":[]}}]});
    e.state("orphans.longhorn.io.json", &orphans.to_string());
    let mut lh = identity("Node", "w-2", Some("longhorn-system"));
    lh["apiVersion"] = json!("longhorn.io/v1beta2");
    lh["spec"] = json!({"disks":{"disk-one":{"path":"/var/lib/longhorn"}}});
    lh["status"] = json!({"diskStatus":{"disk-one":{"diskUUID":"disk-uuid-1"}}});
    e.state("lhnode-w-2.json", &lh.to_string());
    // Positive tool-envelope control: the old argv must see a real generic
    // kubectl List, not the typed server body that only --raw preserves.
    let ordinary = Command::new(e.dir.join("bin/sudo"))
        .args([
            "--kubeconfig=/kc",
            "get",
            "orphans.longhorn.io",
            "-n",
            "longhorn-system",
            "--chunk-size=64",
            "-o",
            "json",
        ])
        .env("STUB_ARGV", e.dir.join("ordinary-argv"))
        .env("STUB_STATE", e.dir.join("state"))
        .output()
        .unwrap();
    assert!(ordinary.status.success(), "{}", text(&ordinary));
    let ordinary_list: Value = serde_json::from_slice(&ordinary.stdout).unwrap();
    assert_eq!(ordinary_list["apiVersion"], "v1");
    assert_eq!(ordinary_list["kind"], "List");
    assert_eq!(ordinary_list["metadata"], json!({"resourceVersion":""}));
    assert_eq!(ordinary_list["items"], orphans["items"]);
    let run = |args: &[&str]| {
        let path = format!(
            "{}:{}",
            e.dir.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        Command::new("bash")
            .arg(repo_root().join("infra/forge/node-disk-evidence.sh"))
            .args(args)
            .env("PATH", path)
            .env_remove("HOME")
            .env_remove("BOSS_JOBS_URL")
            .env("BOSS_SOR_ENV", e.dir.join("absent-sor.env"))
            .env("BOSS_MACHINE_TOKEN_DIR", e.dir.join("no-machine-token"))
            .env(
                "BOSS_ESTATE_NODES_URL",
                format!("file://{}", e.dir.join("nodes.json").display()),
            )
            .env("BOSS_FORGE_REGISTRY_HOST", "reg.test")
            .env("BOSS_OPS_DIR", e.dir.join("boss-ops"))
            .env("STUB_ARGV", e.dir.join("argv"))
            .env("STUB_STATE", e.dir.join("state"))
            .output()
            .unwrap()
    };
    let decode = |encoded: &str| {
        write_file(&e.dir.join("original.b64"), encoded);
        let o = Command::new("base64")
            .arg("--decode")
            .arg(e.dir.join("original.b64"))
            .output()
            .unwrap();
        assert!(o.status.success());
        o.stdout
    };
    let o = run(&["w-2"]);
    assert!(o.status.success(), "{}", text(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(
        decode(
            v["raw_stderr_base64"]["orphans"]
                .as_str()
                .expect("successful native warnings must survive collection")
        ),
        b"fixture native warning\n"
    );
    for (name, original) in [
        ("node", &node),
        ("namespace", &ns),
        ("manager_desired", &ds),
        ("orphan_crd", &crd),
        ("orphans", &orphans),
        ("longhorn_node", &lh),
    ] {
        assert_eq!(
            decode(v["raw_documents_base64"][name].as_str().unwrap()),
            original.to_string().as_bytes(),
            "full original {name}"
        );
    }
    assert_eq!(v["identities"]["node"]["uid"], "w-2-uid");
    assert!(
        v.get("documents").is_none(),
        "do not duplicate whole parsed documents alongside originals"
    );
    assert_eq!(v["attribution"]["allocated_bytes"], "UNKNOWN");
    assert_eq!(v["attribution"]["remainder_bytes"], "UNAVAILABLE");
    assert!(v["collection_started_at"].as_str().is_some());
    assert!(v["collection_finished_at"].as_str().is_some());
    let calls = e.calls();
    assert_eq!(calls.len(), 6, "{calls:?}");
    assert!(
        calls
            .iter()
            .all(|c| c.starts_with("get ") && !c.contains("/do/not/follow"))
    );
    assert_eq!(
        calls.iter().filter(|c| c.starts_with("get --raw ")).collect::<Vec<_>>(),
        [&"get --raw /apis/longhorn.io/v1beta2/namespaces/longhorn-system/orphans --request-timeout=20s".to_string()]
    );
    // The complete native documents are evidence even when no size exists.
    // Paging, identity, version and oversized inputs must not appear complete.
    for bad in [
        json!({"apiVersion":"longhorn.io/v1beta2","kind":"OrphanList","metadata":{"resourceVersion":"456","continue":"next"},"items":[]}),
        json!({"apiVersion":"longhorn.io/v1beta2","kind":"OrphanList","metadata":{"resourceVersion":"456","remainingItemCount":1},"items":[]}),
        json!({"apiVersion":"longhorn.io/v1beta2","kind":"OrphanList","metadata":{},"items":[]}),
        json!({"apiVersion":"longhorn.io/v999","kind":"OrphanList","metadata":{"resourceVersion":"456"},"items":[]}),
        json!({"apiVersion":"longhorn.io/v1beta2","kind":"OrphanList","metadata":{"resourceVersion":"456"},"items":[{"apiVersion":"longhorn.io/v1beta2","kind":"Orphan","metadata":{"namespace":"other","name":"bad","uid":"bad","resourceVersion":"1"}}]}),
    ] {
        e.state("orphans.longhorn.io.json", &bad.to_string());
        let o = run(&["w-2"]);
        assert!(!o.status.success(), "accepted {bad}: {}", text(&o));
        assert!(o.stdout.is_empty(), "no apparently complete prefix");
        assert!(text(&o).contains("CANNOT ANSWER"));
    }
    e.state("orphans.longhorn.io.json", &orphans.to_string());
    // No size decoding occurs, even when the source carries malformed,
    // negative or future-version fields; the original document stays intact.
    for size in [Value::Null, json!("not-a-size"), json!(-1), json!(17)] {
        let mut raw = orphans.clone();
        raw["items"][0]["status"]["size"] = size;
        e.state("orphans.longhorn.io.json", &raw.to_string());
        let o = run(&["w-2"]);
        assert!(o.status.success(), "{}", text(&o));
        let v: Value = serde_json::from_slice(&o.stdout).unwrap();
        let original: Value = serde_json::from_slice(&decode(
            v["raw_documents_base64"]["orphans"].as_str().unwrap(),
        ))
        .unwrap();
        assert_eq!(original, raw);
        assert_eq!(v["attribution"]["allocated_bytes"], "UNKNOWN");
    }
    let raw_body = format!(
        " \n{}\n",
        orphans.to_string().replace(
            "\"conditions\":[]",
            "\"conditions\":[],\"uninterpretedSize\":9007199254740993"
        )
    );
    e.state("orphans.longhorn.io.json", &raw_body);
    let o = run(&["w-2"]);
    assert!(o.status.success(), "{}", text(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(
        decode(v["raw_documents_base64"]["orphans"].as_str().unwrap()),
        raw_body.as_bytes(),
        "whitespace and integers above jq's exact range survive in the original artifact"
    );
    e.state("orphans.longhorn.io.json", &orphans.to_string());
    for resource in [
        "node",
        "namespace",
        "daemonset",
        "customresourcedefinition",
        "orphans.longhorn.io",
        "nodes.longhorn.io",
    ] {
        e.state(&format!("deny-{resource}"), "deny");
        let o = run(&["w-2"]);
        assert!(!o.status.success(), "denied {resource}: {}", text(&o));
        assert!(o.stdout.is_empty());
        assert!(text(&o).contains("Forbidden: original native denial"));
        std::fs::remove_file(e.dir.join("state").join(format!("deny-{resource}"))).unwrap();
    }
    for bad in [
        json!({"apiVersion":"v1","kind":"Node","metadata":{"name":"other","uid":"node-uid","resourceVersion":"1"},"status":node["status"]}),
        json!({"apiVersion":"v1","kind":"Node","metadata":{"name":"w-2","uid":"","resourceVersion":"1"},"status":node["status"]}),
        json!({"apiVersion":"v1","kind":"Node","metadata":{"name":"w-2","uid":"node-uid","resourceVersion":"1"},"status":{"addresses":[{"type":"InternalIP","address":test_net_1(99).to_string()}]}}),
    ] {
        e.state("node-w-2.json", &bad.to_string());
        let o = run(&["w-2"]);
        assert!(!o.status.success(), "wrong node: {}", text(&o));
        assert!(o.stdout.is_empty());
    }
    e.state("node-w-2.json", &node.to_string());
    let before = e.calls().len();
    for args in [vec!["w-2", "/arbitrary/path"], vec!["forge"], vec![]] {
        let o = run(&args);
        assert_eq!(o.status.code(), Some(78), "{}", text(&o));
    }
    assert_eq!(
        e.calls().len(),
        before,
        "argument refusal opens no native door"
    );
    e.state(
        "orphans.longhorn.io.json",
        &json!({"apiVersion":"longhorn.io/v1beta2","kind":"OrphanList","metadata":{"resourceVersion":"456"},"items":[]}).to_string(),
    );
    let o = run(&["w-2"]);
    assert!(o.status.success(), "complete empty list: {}", text(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    let original: Value = serde_json::from_slice(&decode(
        v["raw_documents_base64"]["orphans"].as_str().unwrap(),
    ))
    .unwrap();
    assert_eq!(original["items"], json!([]));
    assert_eq!(v["attribution"]["allocated_bytes"], "UNKNOWN");
    e.state("orphans.longhorn.io.json", &orphans.to_string());
    for body in ["", "{", "{} {}"] {
        e.state("orphans.longhorn.io.json", body);
        let o = run(&["w-2"]);
        assert!(!o.status.success(), "unread raw collection: {}", text(&o));
        assert!(o.stdout.is_empty());
    }
    let mut large_orphans = orphans.clone();
    large_orphans["metadata"]["annotations"] = json!({"fixture":"x".repeat(1_048_576)});
    e.state("orphans.longhorn.io.json", &large_orphans.to_string());
    let o = run(&["w-2"]);
    assert!(!o.status.success(), "oversized raw input: {}", text(&o));
    assert!(o.stdout.is_empty());
    assert!(text(&o).contains("exceeds1MiB"));
    e.state("orphans.longhorn.io.json", &orphans.to_string());
    for body in ["", "{", "{} {}"] {
        e.state("customresourcedefinition.json", body);
        let o = run(&["w-2"]);
        assert!(!o.status.success(), "invalid document: {}", text(&o));
        assert!(o.stdout.is_empty());
    }
    let mut not_served = crd.clone();
    not_served["spec"]["versions"][0]["served"] = json!(false);
    e.state("customresourcedefinition.json", &not_served.to_string());
    let o = run(&["w-2"]);
    assert!(!o.status.success(), "unserved API: {}", text(&o));
    assert!(o.stdout.is_empty());
    e.state("customresourcedefinition.json", &crd.to_string());
    let mut duplicate = orphans.clone();
    duplicate["items"]
        .as_array_mut()
        .unwrap()
        .push(orphans["items"][0].clone());
    e.state("orphans.longhorn.io.json", &duplicate.to_string());
    let o = run(&["w-2"]);
    assert!(!o.status.success(), "duplicate identity: {}", text(&o));
    assert!(o.stdout.is_empty());
    e.state("orphans.longhorn.io.json", &orphans.to_string());
    let mut large = crd.clone();
    large["metadata"]["annotations"] = json!({"fixture":"x".repeat(100_000)});
    e.state("customresourcedefinition.json", &large.to_string());
    let o = run(&["w-2"]);
    assert!(
        !o.status.success(),
        "oversized complete evidence must refuse"
    );
    assert!(o.stdout.is_empty());
    let verb: Value = serde_json::from_str(
        &std::fs::read_to_string(repo_root().join("infra/ops/verbs/read-node-disk-evidence.json"))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(verb["hosts"], json!(["forge"]));
    assert_eq!(
        verb["argv"],
        json!(["infra/forge/node-disk-evidence.sh", "{1}"])
    );
    assert_eq!(verb["params"].as_array().unwrap().len(), 1);
    assert_eq!(verb["params"][0]["name"], "node");
    assert!(verb["about"].as_str().unwrap().starts_with("READ-ONLY:"));
    assert!(verb["effect"].is_null());
}
