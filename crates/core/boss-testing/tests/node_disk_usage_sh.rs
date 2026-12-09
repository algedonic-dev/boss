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
/// list). Switches:
/// STUB_SUMMARY_FAIL=1 (the summary read cannot look), STUB_SUMMARY_EMPTY=1
/// (it answers exit 0 and no bytes), STUB_LONGHORN_FAIL=1 (every Longhorn
/// read cannot look).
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
        "node-disk-usage: w-2 — nodefs used 79.0 of 110.0 GiB (31.0 available); imagefs used 20.0 GiB; 3 pod(s) use 14.6 GiB ephemeral; 2 longhorn replica(s) hold 23.0 GiB actual",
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
            "replica pvc-a-r-1: volume pvc-a (pvc boss/pgdata-postgres-0), size 30.0 GiB, actual 21.0 GiB, disk disk-uuid-1, healthy",
            "replica pvc-b-r-2: volume pvc-b (no claim), size 10.0 GiB, actual 2.0 GiB, disk disk-uuid-1, failed",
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
            "orphan orphan-a: replica, disk default-disk-0804 (disk-uuid-1), reported disk name default-disk-0804 path /var/lib/longhorn/, data pvc-old-r-1, uid orphan-a-uid",
            "orphan orphan-b: replica, disk disk-uuid-gone (not a disk nodes.longhorn.io declares on w-2), reported disk name disk-before-reregister path /var/mnt/longhorn-old/, data pvc-old-r-2, uid orphan-b-uid, DELETING since 2026-11-10T00:00:00Z",
            "orphan orphan-c: engine-instance, disk unreported, reported location none, instance pvc-x-e-0, uid orphan-c-uid",
            "by disk: disk default-disk-0804 (disk-uuid-1) 1; disk disk-uuid-gone (not a disk nodes.longhorn.io declares on w-2) 1; disk unreported 1",
            "an Orphan object carries no size: this names what holds data, not how much",
        ]
    );
    assert!(
        stdout.contains("== longhorn orphans on w-2 (3 of 4 in longhorn-system) =="),
        "{stdout}"
    );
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
    assert!(!about.contains("MUTATING"), "{about}");
    assert!(v["effect"].is_null(), "a read declares no effect");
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
