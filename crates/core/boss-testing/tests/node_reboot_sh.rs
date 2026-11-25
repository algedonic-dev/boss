//! `plan-a-node-reboot` and `reboot-node` (`infra/forge/reboot-node.sh`,
//! backlog 1695feb6): a graceful Talos reboot of ONE node, worker or
//! control plane, under a plan a passkey signs.
//!
//! WHY. Design 1bc4b4ed said reboot, upgrade, reset and etcd membership
//! never become verbs, so a Talos reboot was a hand command with the
//! admin talosconfig. David reopened it on 2026-10-18: every infra act is
//! a website-approved verb, and a rare, risky control-plane act is where
//! a rendered plan and a quorum check help most. So the plan shows etcd's
//! quorum, and a control plane whose reboot would break it — a second
//! control plane not Ready, a member reporting errors, members that
//! disagree about who is a member — is refused at the plan AND again at
//! the write, which re-renders before it acts.
//!
//! THE EFFECT IS READ BACK: a new boot id, Ready=True, Talos answering
//! with the version it ran before, and (a control plane) its etcd member
//! healthy, on two consecutive reads. The tests judge the line with the
//! runner's own engine (jq `test`) against the verb file's `effect`.
//!
//! HOW THIS IS MEASURED. As node_maintenance_verbs_sh.rs: the script runs
//! for real with `sudo` stubbed on PATH as a small stateful cluster behind
//! the two doors, and the estate registry served from a file. Every door
//! call lands in `argv`, so a refusal can be shown to have rebooted
//! nothing. Nothing here reaches a cluster.

use boss_testing::{repo_root, scratch_dir, write_exec, write_file};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Output};

const REBOOT: &str = "infra/forge/reboot-node.sh";

/// The stand-in behind both doors. State, one file each under
/// $STUB_STATE: `ip-<node>` its InternalIP, `cp-<node>` a control-plane
/// label, `boot-<node>` its boot id, `notready-<node>` Ready=False,
/// `down-<ip>` powered off (Talos silent, Ready=Unknown), `tag-<ip>` its
/// Talos version (default v1.13.8), `mid-<node>` its etcd member id,
/// `etcderr-<node>` its etcd status reports an error, `unsched-<node>`
/// cordoned, `pdbs.json`, `pods-<node>.json`, and Longhorn's
/// `lhnode-<node>` (a Ready Longhorn node), `replicas.json` and
/// `volumes.json`; a reboot leaves `rebooted-<node>`. Switches:
/// STUB_STAYS_UP=1 (a reboot accepted and never taken), STUB_NEW_TAG=<tag>
/// (the node comes back on another version), STUB_SPLIT=<ip> (etcd
/// members at that address omits one), STUB_CORDON_ON_BOOT=1 (the node
/// comes back cordoned), STUB_PODS_DOWN_AFTER=1 (its pods come back not
/// Ready), STUB_DEGRADED_AFTER=<volume> (that volume reads degraded after),
/// STUB_REPLACED_AFTER=1 (what Talos v1.13.8's reboot does to them, review
/// bcad9f0b B2: the kubelet's graceful node shutdown leaves every pod but a
/// static one Failed and still listed on the node, a DaemonSet's comes back
/// on it under a new name, and any other controller's under a new name on
/// another node, w-9). A pod's node is its file's; `get pods` without a
/// node selector lists every node's.
const STUB: &str = r#"#!/bin/sh
case "$*" in
'-n docker image inspect '*|'-n docker create '*|'-n docker rm '*) exit 0 ;;
'-n docker container inspect '*) exit 1 ;;
esac
printf '%s\n' "$*" >> "$STUB_ARGV"
S="$STUB_STATE"
tool=""
while [ $# -gt 0 ]; do
    case "$1" in
    --kubeconfig=/kc) tool=kubectl; shift; break ;;
    --talosconfig=/tc) tool=talosctl; shift; break ;;
    esac
    shift
done
node_json() {
    n="$1"
    [ -f "$S/ip-$n" ] || { echo "Error from server (NotFound): nodes \"$n\" not found" >&2; exit 1; }
    ip=$(cat "$S/ip-$n")
    labels='"kubernetes.io/hostname":"'"$n"'"'
    [ -f "$S/cp-$n" ] && labels="$labels"',"node-role.kubernetes.io/control-plane":""'
    spec='{}'
    [ -f "$S/unsched-$n" ] && spec='{"unschedulable":true}'
    ready=True
    [ -f "$S/notready-$n" ] && ready=False
    [ -f "$S/down-$ip" ] && ready=Unknown
    boot="boot-$n-0"
    [ -f "$S/boot-$n" ] && boot=$(cat "$S/boot-$n")
    printf '{"kind":"Node","metadata":{"name":"%s","uid":"uid-%s","labels":{%s}},"spec":%s,"status":{"nodeInfo":{"bootID":"%s"},"addresses":[{"type":"InternalIP","address":"%s"},{"type":"Hostname","address":"%s"}],"conditions":[{"type":"MemoryPressure","status":"False"},{"type":"Ready","status":"%s"}]}}' "$n" "$n" "$labels" "$spec" "$boot" "$ip" "$n" "$ready"
}
node_of() {
    for f in "$S"/ip-*; do
        [ "$(cat "$f")" = "$1" ] && { basename "$f" | sed 's/^ip-//'; return 0; }
    done
    return 1
}
pods_view() {
    n="$1"
    f="$S/pods-$n.json"
    if [ -f "$S/rebooted-$n" ] && [ -n "${STUB_PODS_DOWN_AFTER:-}" ]; then
        jq -c --arg n "$n" 'map(.spec.nodeName = $n | .status.conditions = [{type: "Ready", status: "False"}])' "$f"
    elif [ -f "$S/rebooted-$n" ] && [ -n "${STUB_REPLACED_AFTER:-}" ]; then
        jq -c --arg n "$n" 'map(.spec.nodeName = $n
            | ((.metadata.annotations // {})["kubernetes.io/config.mirror"] != null) as $mirror
            | ([.metadata.ownerReferences[]? | .kind] | .[0] // "") as $k
            | if $mirror then [.]
              else [.status = {phase: "Failed", reason: "Terminated", conditions: [{type: "Ready", status: "False"}]}]
                   + (if $k == "" or $k == "Job" then []
                      else [.metadata.name += "-new" | .spec.nodeName = (if $k == "DaemonSet" then $n else "w-9" end)] end)
              end) | add // []' "$f"
    else
        jq -c --arg n "$n" 'map(.spec.nodeName = $n)' "$f"
    fi
}
if [ "$tool" = kubectl ]; then
    case "$1 $2" in
    "get nodes")
        printf '{"kind":"List","items":['
        sep=""
        for f in "$S"/cp-*; do
            [ -f "$f" ] || continue
            n=$(basename "$f" | sed 's/^cp-//')
            printf '%s' "$sep"; node_json "$n"; sep=","
        done
        printf ']}\n'
        exit 0 ;;
    "get node")
        node_json "$3"; echo; exit 0 ;;
    "get pods")
        n=$(printf '%s' "$*" | sed -n 's/.*spec.nodeName=\([^ ]*\).*/\1/p')
        all='[]'
        for f in "$S"/pods-*.json; do
            [ -f "$f" ] || continue
            m=$(basename "$f" .json | sed 's/^pods-//')
            all=$(pods_view "$m" | jq -c --argjson a "$all" '$a + .')
        done
        if [ -n "$n" ]; then
            printf '%s' "$all" | jq -c --arg n "$n" '{kind: "List", items: map(select(.spec.nodeName == $n))}'
        else
            printf '%s' "$all" | jq -c '{kind: "List", items: .}'
        fi
        exit 0 ;;
    "get pdb")
        f="$S/pdbs.json"
        [ -f "$f" ] || echo '[]' > "$f"
        printf '{"kind":"List","items":%s}\n' "$(cat "$f")"
        exit 0 ;;
    "get nodes.longhorn.io")
        if [ -f "$S/lhnode-$3" ]; then
            printf '{"kind":"Node","metadata":{"name":"%s"},"status":{"conditions":[{"type":"Ready","status":"True"},{"type":"Schedulable","status":"True"}]}}\n' "$3"
            exit 0
        fi
        echo "Error from server (NotFound): nodes.longhorn.io \"$3\" not found" >&2
        exit 1 ;;
    "get replicas.longhorn.io")
        f="$S/replicas.json"
        [ -f "$f" ] || echo '[]' > "$f"
        printf '{"kind":"List","items":%s}\n' "$(cat "$f")"
        exit 0 ;;
    "get volumes.longhorn.io")
        f="$S/volumes.json"
        [ -f "$f" ] || echo '[]' > "$f"
        if [ -n "${STUB_DEGRADED_AFTER:-}" ] && ls "$S"/rebooted-* > /dev/null 2>&1; then
            jq -c --arg v "$STUB_DEGRADED_AFTER" '{kind: "List", items: map(if .metadata.name == $v then .status.robustness = "degraded" else . end)}' "$f"
        else
            printf '{"kind":"List","items":%s}\n' "$(cat "$f")"
        fi
        exit 0 ;;
    esac
    echo "stub: unexpected kubectl call: $*" >&2
    exit 2
fi
if [ "$tool" = talosctl ]; then
    [ "$1" = -n ] || { echo "stub: talosctl without -n: $*" >&2; exit 2; }
    ip="$2"; shift 2
    if [ -f "$S/down-$ip" ]; then
        echo "error: rpc error: code = Unavailable desc = connection error: dial tcp $ip:50000: connect: no route to host" >&2
        exit 1
    fi
    n=$(node_of "$ip") || { echo "stub: no node at $ip" >&2; exit 2; }
    case "$1 ${2:-}" in
    "reboot --wait=false")
        if [ -z "${STUB_STAYS_UP:-}" ]; then
            old="boot-$n-0"
            [ -f "$S/boot-$n" ] && old=$(cat "$S/boot-$n")
            echo "$old-r" > "$S/boot-$n"
            : > "$S/rebooted-$n"
            [ -n "${STUB_NEW_TAG:-}" ] && echo "$STUB_NEW_TAG" > "$S/tag-$ip"
            [ -n "${STUB_CORDON_ON_BOOT:-}" ] && : > "$S/unsched-$n"
        fi
        exit 0 ;;
    "version "*)
        tag=v1.13.8
        [ -f "$S/tag-$ip" ] && tag=$(cat "$S/tag-$ip")
        printf 'Client:\n\tTag:         v1.13.8\n\tSHA:         abcdef\nServer:\n\tNODE:        %s\n\tTag:         %s\n\tSHA:         abcdef\n' "$ip" "$tag"
        exit 0 ;;
    "etcd members")
        printf 'NODE         ID                 HOSTNAME   PEER URLS                  CLIENT URLS                LEARNER\n'
        skip=""
        [ "${STUB_SPLIT:-}" = "$ip" ] && skip=yes
        for f in "$S"/mid-*; do
            [ -f "$f" ] || continue
            m=$(basename "$f" | sed 's/^mid-//')
            mip=$(cat "$S/ip-$m")
            if [ -n "$skip" ]; then skip=""; continue; fi
            printf '%s   %s   %s   https://%s:2380   https://%s:2379   false\n' "$ip" "$(cat "$f")" "$m" "$mip" "$mip"
        done
        exit 0 ;;
    "etcd status")
        [ -f "$S/mid-$n" ] || { echo "error: etcd is not running on $ip" >&2; exit 1; }
        mid=$(cat "$S/mid-$n")
        printf 'NODE         MEMBER             DB SIZE   IN USE            LEADER             RAFT INDEX   RAFT TERM   RAFT APPLIED INDEX   LEARNER   ERRORS\n'
        if [ -f "$S/etcderr-$n" ]; then
            printf '%s   %s   20 MB     6.3 MB (31.21%%)   %s   1234   5   1234   false   etcdserver: no leader\n' "$ip" "$mid" "$mid"
        else
            printf '%s   %s   20 MB     6.3 MB (31.21%%)   %s   1234   5   1234   false\n' "$ip" "$mid" "$mid"
        fi
        exit 0 ;;
    esac
fi
echo "stub: unexpected call: $*" >&2
exit 2
"#;

struct Estate {
    dir: PathBuf,
}

fn needs_tools() {
    // awk is asked to run, not for --version: mawk has no such flag.
    for (tool, arg) in [
        ("jq", "--version"),
        ("curl", "--version"),
        ("sha256sum", "--version"),
        ("awk", "BEGIN { exit 0 }"),
    ] {
        let ok = Command::new(tool)
            .arg(arg)
            .output()
            .is_ok_and(|o| o.status.success());
        assert!(
            ok,
            "node_reboot_sh: no {tool} on this box — the gate image has it, and a \
             trust-boundary test that cannot run must fail, never pass by returning early"
        );
    }
}

fn node(id: &str, address: &str, role: &str) -> Value {
    json!({
        "id": id, "label": id, "address": address, "role": role, "roles": [],
        "cpu": 4, "memory_gb": 15, "disk_gb": 100, "notes": null, "retired": false
    })
}

impl Estate {
    /// Three control planes, each an etcd member, and two workers — the
    /// shape infra/estate/estate.toml declares.
    fn new(name: &str) -> Self {
        needs_tools();
        let dir = scratch_dir(name);
        std::fs::create_dir_all(dir.join("bin")).expect("bin");
        std::fs::create_dir_all(dir.join("state")).expect("state");
        write_exec(&dir.join("bin/sudo"), STUB);
        let e = Estate { dir };
        e.registry(json!([
            node("forge", "10.20.0.15", "forge"),
            node("cp-1", "10.20.0.11", "talos-control-plane"),
            node("cp-2", "10.20.0.12", "talos-control-plane"),
            node("cp-3", "10.20.0.13", "talos-control-plane"),
            node("w-1", "10.20.0.14", "talos-worker"),
            node("w-2", "10.20.0.16", "talos-worker"),
        ]));
        for (n, ip) in [
            ("cp-1", "10.20.0.11"),
            ("cp-2", "10.20.0.12"),
            ("cp-3", "10.20.0.13"),
            ("w-1", "10.20.0.14"),
            ("w-2", "10.20.0.16"),
        ] {
            e.state(&format!("ip-{n}"), ip);
        }
        for (n, id) in [
            ("cp-1", "1a2b3c4d5e6f0001"),
            ("cp-2", "1a2b3c4d5e6f0002"),
            ("cp-3", "1a2b3c4d5e6f0003"),
        ] {
            e.state(&format!("cp-{n}"), "");
            e.state(&format!("mid-{n}"), id);
        }
        e
    }

    fn registry(&self, nodes: Value) {
        write_file(
            &self.dir.join("nodes.json"),
            &json!({ "data": nodes }).to_string(),
        );
    }

    fn state(&self, file: &str, body: &str) {
        write_file(&self.dir.join("state").join(file), body);
    }

    /// A Ready Longhorn node object for <node>.
    fn longhorn_node(&self, n: &str) {
        self.state(&format!("lhnode-{n}"), "");
    }

    /// Longhorn's replicas and volumes, as the API lists them.
    fn longhorn(&self, replicas: Value, volumes: Value) {
        self.state("replicas.json", &replicas.to_string());
        self.state("volumes.json", &volumes.to_string());
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let path = format!(
            "{}:{}",
            self.dir.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut c = Command::new("bash");
        c.arg(repo_root().join(REBOOT))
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
            .env("BOSS_TALOSCTL", self.dir.join("talosctl"))
            .env("BOSS_REBOOT_WAIT_S", "4")
            .env("BOSS_REBOOT_POLL_S", "1")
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
                    .or_else(|| l.split_once("--talosconfig=/tc "))
                    .map(|(_, rest)| rest.to_string())
                    .unwrap_or_else(|| l.to_string())
            })
            .collect()
    }

    fn rebooted(&self) -> bool {
        self.calls().iter().any(|c| c.contains(" reboot"))
    }

    fn plan(&self, node: &str) -> (String, String) {
        let o = self.run(&["--plan", node], &[]);
        assert!(o.status.success(), "the plan renders: {}", text(&o));
        let stderr = String::from_utf8_lossy(&o.stderr).to_string();
        let hash = stderr
            .lines()
            .find_map(|l| l.strip_prefix("plan-sha256: "))
            .unwrap_or_else(|| panic!("plan-sha256 on stderr: {stderr}"))
            .trim()
            .to_string();
        (String::from_utf8_lossy(&o.stdout).to_string(), hash)
    }
}

/// A pod on the node, owned by one `<kind> <name>-owner`, Running and
/// Ready when `ready`.
fn pod(ns: &str, name: &str, owner: &str, ready: bool, labels: Value) -> Value {
    json!({
        "metadata": {"namespace": ns, "name": name, "labels": labels,
                     "ownerReferences": [{"kind": owner, "name": format!("{name}-owner"), "controller": true}]},
        "status": {"phase": "Running",
                   "conditions": [{"type": "Ready", "status": if ready { "True" } else { "False" }}]}
    })
}

/// A static pod's mirror on the node, Running and Ready: the kubelet runs
/// it from a manifest and the API holds its mirror, owned by the Node.
fn mirror_pod(ns: &str, name: &str, node: &str) -> Value {
    json!({
        "metadata": {"namespace": ns, "name": name, "labels": {},
                     "annotations": {"kubernetes.io/config.mirror": "0f0f"},
                     "ownerReferences": [{"kind": "Node", "name": node, "controller": true}]},
        "status": {"phase": "Running", "conditions": [{"type": "Ready", "status": "True"}]}
    })
}

/// A Longhorn replica of <volume> on <node>. Healthy is Longhorn's own
/// test: `spec.healthyAt` set and `spec.failedAt` empty.
fn replica(volume: &str, node: &str, healthy: bool) -> Value {
    json!({
        "metadata": {"name": format!("{volume}-r-{node}")},
        "spec": {"volumeName": volume, "nodeID": node,
                 "healthyAt": if healthy { "2026-11-01T10:00:00Z" } else { "" },
                 "failedAt": if healthy { "" } else { "2026-11-02T10:00:00Z" }}
    })
}

/// A Longhorn volume bound to <ns>/<pvc>, attached to <node>.
fn volume(name: &str, ns: &str, pvc: &str, node: &str, robustness: &str) -> Value {
    json!({
        "metadata": {"name": name},
        "status": {"state": "attached", "robustness": robustness, "currentNodeID": node,
                   "kubernetesStatus": {"namespace": ns, "pvcName": pvc}}
    })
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

/// The lines of `out` reboot-node's declared `effect` matches, judged by
/// the runner's own engine (jq's `test`).
fn effect_lines(out: &str) -> Vec<String> {
    let re = verb("reboot-node")["effect"]
        .as_str()
        .expect("reboot-node declares an `effect`")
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

// ------------------------------------------------------------------ plan

#[test]
fn the_reboot_plan_names_the_node_its_boot_id_its_version_and_the_quorum() {
    let e = Estate::new("reboot-plan-worker");
    let (plan, hash) = e.plan("w-1");
    for want in [
        "node: w-1",
        "address: 10.20.0.14",
        "estate role: talos-worker",
        "boot id: boot-w-1-0",
        "talos version: v1.13.8",
        "command: talosctl -n 10.20.0.14 reboot --wait=false",
        "voting members: 3, quorum: 2, answering healthy now: 3",
        "member 1a2b3c4d5e6f0002 (cp-2): healthy",
        "control plane cp-3 (10.20.0.13): Ready=True",
        "w-1 is a worker and no etcd member",
        "etcd membership: read at 3 of 3 control planes, every view the same",
        // N4: the way back from a node that does not return, never a
        // "rollback target" a reboot cannot have.
        "if w-1 does not come back: a reboot installs nothing, so there is no version to roll back to — it runs Talos v1.13.8 and boots it again. The way back is a hand at its console",
        "meanwhile: the controller-owned pods above are replaced as soon as the kubelet's graceful shutdown leaves them Failed",
        "the forge's cluster-watchdog",
    ] {
        assert!(plan.contains(want), "the plan says {want:?}:\n{plan}");
    }
    assert!(
        !plan.contains("20 MB") && !plan.contains("1234"),
        "no database size or raft index in the signed bytes: {plan}"
    );
    assert_eq!(hash.len(), 64, "{hash}");
    assert!(!e.rebooted(), "the plan reboots nothing: {:?}", e.calls());
    assert!(effect_lines(&plan).is_empty(), "{plan}");
    let (again, hash2) = e.plan("w-1");
    assert_eq!(
        (plan, hash),
        (again, hash2),
        "two renders are byte-identical"
    );
}

#[test]
fn a_control_plane_plan_counts_the_quorum_without_it() {
    let e = Estate::new("reboot-plan-cp");
    let (plan, _) = e.plan("cp-2");
    assert!(plan.contains("estate role: talos-control-plane"), "{plan}");
    assert!(
        plan.contains("without cp-2 (1a2b3c4d5e6f0002): 2 of 3 voting members answer healthy, quorum 2 — holds"),
        "{plan}"
    );
}

#[test]
fn a_control_plane_is_refused_when_another_is_not_ready() {
    // The item's own example: a second control plane not Ready.
    let e = Estate::new("reboot-cp-other-notready");
    e.state("notready-cp-3", "");
    let o = e.run(&["--plan", "cp-1"], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains("cp-3 Ready=False"), "names the node: {out}");
    assert!(o.stdout.is_empty(), "a refusal renders no plan: {out}");
    // ...and the write, which re-renders, refuses the same way.
    let o = e.run(&["cp-1", &"a".repeat(64)], &[]);
    assert_eq!(o.status.code(), Some(78), "{}", text(&o));
    assert!(!e.rebooted(), "{:?}", e.calls());
}

#[test]
fn a_control_plane_is_refused_when_its_reboot_would_break_quorum() {
    // cp-3 is Ready to Kubernetes but its etcd member reports an error:
    // without cp-1, one healthy voting member of three is below quorum.
    let e = Estate::new("reboot-cp-quorum");
    e.state("etcderr-cp-3", "");
    let o = e.run(&["--plan", "cp-1"], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(
        out.contains("1 of 3 voting etcd member(s) answer healthy, and quorum is 2"),
        "{out}"
    );
    assert!(
        out.contains("etcdserver: no leader"),
        "names the error: {out}"
    );
    // A worker's reboot does not touch the quorum: it renders, and says so.
    let (plan, _) = e.plan("w-2");
    assert!(plan.contains("answering healthy now: 2"), "{plan}");
    assert!(
        plan.contains("reports errors: etcdserver: no leader"),
        "{plan}"
    );
}

#[test]
fn members_that_disagree_about_the_membership_refuse_the_plan() {
    let e = Estate::new("reboot-split");
    let o = e.run(&["--plan", "w-1"], &[("STUB_SPLIT", "10.20.0.12")]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains("differs from another control plane"), "{out}");
}

/// Review 44ef5a88's blocking finding, as the cluster stands on any
/// schedulable node that runs Longhorn: its instance-manager pod, the
/// instance-manager budget at 0 (Longhorn holds it at 0 until a cordon),
/// and no volume whose only healthy replica is here. The car refused this
/// plan (exit 78, naming last-replica volumes that do not exist), so it
/// could never reboot cp-1 or cp-3. A Talos reboot drains nothing — its
/// Reboot sequence has no cordon-and-drain phase (read in Talos v1.13.8's
/// v1alpha1_sequencer.go; Shutdown, Upgrade and a graceful Reset have
/// one) — so no budget is consulted and none may refuse it.
#[test]
fn a_longhorn_node_with_its_instance_manager_budget_at_zero_renders_a_plan() {
    let e = Estate::new("reboot-pdb");
    e.longhorn_node("cp-1");
    e.state(
        "pods-cp-1.json",
        &json!([
            pod(
                "longhorn-system",
                "instance-manager-aaaa",
                "InstanceManager",
                true,
                json!({"longhorn.io/component": "instance-manager", "longhorn.io/node": "cp-1"})
            ),
            pod(
                "boss",
                "postgres-0",
                "StatefulSet",
                true,
                json!({"app": "postgres"})
            ),
            pod(
                "boss",
                "boss-6d9f-x2x2",
                "ReplicaSet",
                true,
                json!({"app": "boss"})
            ),
            pod("gates", "gate-run-1-abcde", "Job", true, json!({})),
        ])
        .to_string(),
    );
    e.state(
        "pdbs.json",
        &json!([{
            "metadata": {"namespace": "longhorn-system", "name": "instance-manager-aaaa"},
            "spec": {"selector": {"matchLabels": {"longhorn.io/component": "instance-manager"}}},
            "status": {"disruptionsAllowed": 0}
        }])
        .to_string(),
    );
    // A volume with a healthy replica here AND one on cp-2: not its last.
    e.longhorn(
        json!([
            replica("pvc-aaa", "cp-1", true),
            replica("pvc-aaa", "cp-2", true)
        ]),
        json!([volume(
            "pvc-aaa",
            "boss",
            "data-postgres-0",
            "cp-1",
            "healthy"
        )]),
    );
    let (plan, hash) = e.plan("cp-1");
    // N1: the plan says which pods the reboot stops — the system of
    // record's postgres and app among them, and a gate Job's pod.
    for want in [
        "== pods the reboot stops (4)",
        "pod boss/postgres-0 (StatefulSet postgres-0-owner) — read back: StatefulSet postgres-0-owner at 1 Running and Ready pod(s) again, wherever they run",
        "pod boss/boss-6d9f-x2x2 (ReplicaSet boss-6d9f-x2x2-owner) — read back: ReplicaSet boss-6d9f-x2x2-owner at 1 Running and Ready pod(s) again, wherever they run",
        "pod gates/gate-run-1-abcde (Job gate-run-1-abcde-owner) — not read back: the pod of a Job is not restarted",
        "longhorn node cp-1: Ready=True",
        "volume pvc-aaa (pvc boss/data-postgres-0, attached to cp-1, robustness healthy) — read back healthy",
        "no disruption budget is consulted",
    ] {
        assert!(plan.contains(want), "the plan says {want:?}:\n{plan}");
    }
    assert!(!plan.contains("cordons and drains"), "{plan}");
    // ...and the write reboots it and reads Longhorn and the pods back.
    let o = e.run(&["cp-1", &hash], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let hits = effect_lines(&out);
    assert_eq!(hits.len(), 1, "one effect line: {out}");
    assert!(
        hits[0].contains("longhorn node Ready, 1 volume(s) healthy")
            && hits[0].contains("3 pod(s) back Ready")
            && hits[0].contains("cordoned no as before"),
        "{hits:?}"
    );
}

/// What a reboot does break in Longhorn: a volume ATTACHED on another
/// node whose only healthy replica is here loses every replica its
/// engine has while this node is down. That refuses. The same last
/// replica on a volume attached HERE stops with the node and its
/// workload, and is listed, not refused.
#[test]
fn a_volume_attached_elsewhere_whose_only_healthy_replica_is_here_refuses_the_plan() {
    let e = Estate::new("reboot-last-replica");
    e.longhorn_node("w-1");
    e.longhorn(
        json!([
            replica("pvc-bbb", "w-1", true),
            replica("pvc-bbb", "w-2", false)
        ]),
        json!([volume("pvc-bbb", "gates", "gate-cache", "w-2", "degraded")]),
    );
    let o = e.run(&["--plan", "w-1"], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(
        out.contains("volume pvc-bbb (pvc gates/gate-cache, attached to w-2"),
        "names the volume and where it is attached: {out}"
    );
    assert!(o.stdout.is_empty(), "a refusal renders no plan: {out}");
    // Attached on w-1 itself: it stops with the node — listed, not refused.
    e.longhorn(
        json!([replica("pvc-bbb", "w-1", true)]),
        json!([volume("pvc-bbb", "dev", "work", "w-1", "healthy")]),
    );
    let (plan, _) = e.plan("w-1");
    assert!(
        plan.contains("volume pvc-bbb (pvc dev/work, attached to w-1, robustness healthy) — read back healthy; its only healthy replica: offline until w-1 is back"),
        "{plan}"
    );
}

/// N2: Talos uncordons on boot only what it cordoned itself, so a node
/// cordoned before the reboot comes back cordoned — and a node that was
/// schedulable and comes back cordoned is not back. The read-back holds
/// the cordon to the one the plan signed.
#[test]
fn a_node_that_comes_back_with_another_cordon_is_not_an_effect() {
    let e = Estate::new("reboot-cordon");
    let (_, hash) = e.plan("w-1");
    let o = e.run(&["w-1", &hash], &[("STUB_CORDON_ON_BOOT", "1")]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(effect_lines(&out).is_empty(), "{out}");
    assert!(out.contains("cordoned yes (was no)"), "{out}");
    // Cordoned before, cordoned after: as before, and the line says so.
    let e = Estate::new("reboot-cordon-before");
    e.state("unsched-w-1", "");
    let (plan, hash) = e.plan("w-1");
    assert!(plan.contains("cordoned: yes"), "{plan}");
    let o = e.run(&["w-1", &hash], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        effect_lines(&out)[0].contains("cordoned yes as before"),
        "{out}"
    );
}

/// N5: a pod the plan read back Ready that is not Ready again, and a
/// volume that was healthy and is not, hold the effect.
#[test]
fn a_node_whose_pods_or_volumes_are_not_back_is_not_an_effect() {
    let e = Estate::new("reboot-pods-back");
    e.state(
        "pods-w-1.json",
        &json!([
            pod("boss", "web-0", "StatefulSet", true, json!({})),
            pod(
                "kube-system",
                "kube-proxy-abcde",
                "DaemonSet",
                true,
                json!({})
            )
        ])
        .to_string(),
    );
    let (_, hash) = e.plan("w-1");
    let o = e.run(&["w-1", &hash], &[("STUB_PODS_DOWN_AFTER", "1")]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(
        out.contains(
            "pods not back: boss/web-0 (StatefulSet web-0-owner at 0 of 1 Running and Ready)"
        ),
        "{out}"
    );
    assert!(
        out.contains("kube-system/kube-proxy-abcde (no Running and Ready pod of DaemonSet kube-proxy-abcde-owner on w-1)"),
        "{out}"
    );
    let e = Estate::new("reboot-volume-back");
    e.longhorn_node("w-1");
    e.longhorn(
        json!([
            replica("pvc-ccc", "w-1", true),
            replica("pvc-ccc", "w-2", true)
        ]),
        json!([volume("pvc-ccc", "a", "b", "w-2", "healthy")]),
    );
    let (_, hash) = e.plan("w-1");
    let o = e.run(&["w-1", &hash], &[("STUB_DEGRADED_AFTER", "pvc-ccc")]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(
        out.contains("volumes not healthy: pvc-ccc (degraded)"),
        "{out}"
    );
}

/// Review bcad9f0b B2, measured in Talos v1.13.8's source: Sequencer.Reboot
/// runs StopAllPods, which first triggers the kubelet's graceful node
/// shutdown (30 s, 10 s for critical pods, by Talos's kubelet defaults).
/// The kubelet records every pod but a static one Failed, and its
/// controller replaces it under a NEW name — a DaemonSet's on this node,
/// a ReplicaSet's or StatefulSet's wherever the scheduler puts it — while
/// the old one stays listed here as Failed. The car judged pods back by
/// name, so every real reboot of a node running a DaemonSet (every node)
/// read as NOT proven back after 1200 s. The read-back judges by owner:
/// a DaemonSet by a Ready pod of it on the node, any other controller by
/// its Ready count back at the plan's, wherever its pods run, and a
/// static pod by its name.
#[test]
fn pods_that_come_back_under_new_names_are_an_effect() {
    let e = Estate::new("reboot-replaced");
    e.state(
        "pods-cp-1.json",
        &json!([
            pod(
                "kube-system",
                "kube-flannel-ds-abcde",
                "DaemonSet",
                true,
                json!({})
            ),
            pod(
                "longhorn-system",
                "longhorn-manager-fghij",
                "DaemonSet",
                true,
                json!({})
            ),
            pod("boss", "boss-6d9f-x2x2", "ReplicaSet", true, json!({})),
            pod("boss", "postgres-0", "StatefulSet", true, json!({})),
            mirror_pod("kube-system", "kube-apiserver-cp-1", "cp-1"),
            pod("gates", "gate-run-1-abcde", "Job", true, json!({})),
        ])
        .to_string(),
    );
    let (plan, hash) = e.plan("cp-1");
    let o = e.run(&["cp-1", &hash], &[("STUB_REPLACED_AFTER", "1")]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let hits = effect_lines(&out);
    assert_eq!(hits.len(), 1, "one effect line: {out}");
    assert!(hits[0].contains("5 pod(s) back Ready"), "{hits:?}");
    for want in [
        "controller-owned pods are terminated and replaced",
        "pod kube-system/kube-flannel-ds-abcde (DaemonSet kube-flannel-ds-abcde-owner) — read back: a Running and Ready pod of DaemonSet kube-flannel-ds-abcde-owner on cp-1",
        "pod boss/boss-6d9f-x2x2 (ReplicaSet boss-6d9f-x2x2-owner) — read back: ReplicaSet boss-6d9f-x2x2-owner at 1 Running and Ready pod(s) again, wherever they run",
        "pod kube-system/kube-apiserver-cp-1 (static mirror pod) — read back Running and Ready by its name",
        "pod gates/gate-run-1-abcde (Job gate-run-1-abcde-owner) — not read back: the pod of a Job is not restarted",
    ] {
        assert!(plan.contains(want), "the plan says {want:?}:\n{plan}");
    }
    for untrue in ["evicted or moved", "300 s", "each starts again on"] {
        assert!(
            !plan.contains(untrue),
            "the plan claims {untrue:?}, untrue of a Talos reboot:\n{plan}"
        );
    }
}

/// N7: a control plane whose Talos does not answer `etcd members` is
/// named in the plan, with how many views agreed — never skipped.
#[test]
fn the_plan_says_how_many_control_planes_answered_the_membership() {
    let e = Estate::new("reboot-views");
    let (plan, _) = e.plan("w-1");
    assert!(
        plan.contains("etcd membership: read at 3 of 3 control planes, every view the same"),
        "{plan}"
    );
    e.state("down-10.20.0.13", "");
    let (plan, _) = e.plan("w-1");
    assert!(
        plan.contains("etcd membership: read at 2 of 3 control planes, every view the same"),
        "{plan}"
    );
    assert!(
        plan.contains("control plane cp-3 did not answer etcd members"),
        "{plan}"
    );
}

#[test]
fn a_node_with_no_talos_role_or_whose_kind_the_cluster_disputes_is_refused() {
    let e = Estate::new("reboot-bounds");
    let o = e.run(&["--plan", "forge"], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains("not a Talos node"), "{out}");
    assert!(
        e.calls().is_empty(),
        "refused before any door opens: {:?}",
        e.calls()
    );
    // The registry calls w-1 a worker; the cluster labels it a control plane.
    e.state("cp-w-1", "");
    let o = e.run(&["--plan", "w-1"], &[]);
    assert_eq!(o.status.code(), Some(78), "{}", text(&o));
    for bad in ["W-1", "w-1,cp-1", "10.20.0.14"] {
        let o = e.run(&["--plan", bad], &[]);
        assert_eq!(o.status.code(), Some(78), "{bad}: {}", text(&o));
    }
    assert!(!e.rebooted(), "{:?}", e.calls());
}

// ----------------------------------------------------------------- write

#[test]
fn reboot_node_runs_only_the_signed_plan_and_reads_the_node_back() {
    let e = Estate::new("reboot-write-worker");
    let (plan, hash) = e.plan("w-1");
    let o = e.run(&["w-1", &hash], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let reboots: Vec<String> = e
        .calls()
        .into_iter()
        .filter(|c| c.contains(" reboot"))
        .collect();
    assert_eq!(
        reboots,
        vec!["-n 10.20.0.14 reboot --wait=false".to_string()],
        "one graceful reboot of the registry's address, never --mode or --force"
    );
    assert!(
        String::from_utf8_lossy(&o.stdout).starts_with(&plan),
        "the approved plan is printed first, the capture before the act: {out}"
    );
    let hits = effect_lines(&out);
    assert_eq!(hits.len(), 1, "one effect line: {out}");
    assert!(
        hits[0].contains("boot id boot-w-1-0 became boot-w-1-0-r")
            && hits[0].contains("not a member: a worker"),
        "{hits:?}"
    );
}

#[test]
fn a_control_plane_reboot_reads_its_etcd_member_back() {
    let e = Estate::new("reboot-write-cp");
    let (_, hash) = e.plan("cp-2");
    let o = e.run(&["cp-2", &hash], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let hits = effect_lines(&out);
    assert_eq!(hits.len(), 1, "one effect line: {out}");
    assert!(
        hits[0].contains("etcd member 1a2b3c4d5e6f0002 healthy"),
        "{hits:?}"
    );
}

#[test]
fn reboot_node_refuses_a_hash_that_is_not_todays_plan() {
    let e = Estate::new("reboot-drift");
    let (_, hash) = e.plan("cp-1");
    // A control plane went NotReady after the plan was signed — and the
    // re-render refuses on the quorum before it compares any hash.
    e.state("notready-cp-2", "");
    let o = e.run(&["cp-1", &hash], &[]);
    assert_eq!(o.status.code(), Some(78), "{}", text(&o));
    // A worker's plan moved under it (its version changed): the hash says so.
    let (_, hash) = e.plan("w-1");
    e.state("tag-10.20.0.14", "v1.13.9");
    let o = e.run(&["w-1", &hash], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains(&hash), "names the approved hash: {out}");
    for bad in ["not-a-hash", "ABC"] {
        let o = e.run(&["w-1", bad], &[]);
        assert_eq!(o.status.code(), Some(78), "{}", text(&o));
    }
    assert!(!e.rebooted(), "{:?}", e.calls());
}

#[test]
fn a_second_run_of_an_applied_plan_is_refused() {
    let e = Estate::new("reboot-twice");
    let (_, hash) = e.plan("w-1");
    let o = e.run(&["w-1", &hash], &[]);
    assert!(o.status.success(), "{}", text(&o));
    let before = e.calls().len();
    let o = e.run(&["w-1", &hash], &[]);
    assert_eq!(o.status.code(), Some(78), "{}", text(&o));
    assert!(
        !e.calls()[before..].iter().any(|c| c.contains(" reboot")),
        "the boot id moved, so the signed plan no longer holds: {:?}",
        e.calls()
    );
}

#[test]
fn a_reboot_the_node_never_took_is_not_an_effect() {
    let e = Estate::new("reboot-stays-up");
    let (_, hash) = e.plan("w-1");
    let o = e.run(&["w-1", &hash], &[("STUB_STAYS_UP", "1")]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(effect_lines(&out).is_empty(), "{out}");
    assert!(out.contains("NOT proven back"), "{out}");
    // N4: no rollback target a reboot cannot have; the way back instead.
    assert!(!out.contains("Rollback target"), "{out}");
    assert!(
        out.contains("a reboot installs nothing, so the way back is a hand at its console"),
        "names the way back: {out}"
    );
}

#[test]
fn a_node_back_on_another_version_is_not_an_effect() {
    let e = Estate::new("reboot-new-tag");
    let (_, hash) = e.plan("w-1");
    let o = e.run(&["w-1", &hash], &[("STUB_NEW_TAG", "v1.14.0")]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(effect_lines(&out).is_empty(), "{out}");
    assert!(
        out.contains("Talos API v1.14.0 (was v1.13.8)")
            && out.contains("It ran Talos v1.13.8 before this reboot"),
        "{out}"
    );
}

// ----------------------------------------------------------------- verbs

#[test]
fn the_reboot_verb_files_bound_what_a_packet_can_ask() {
    let w = verb("reboot-node");
    let p = verb("plan-a-node-reboot");
    assert!(w["about"].as_str().unwrap_or_default().contains("MUTATING"));
    assert!(!p["about"].as_str().unwrap_or_default().contains("MUTATING"));
    assert_eq!(w["requires_approval"], true);
    assert_eq!(w["plan_verb"], "plan-a-node-reboot");
    assert_eq!(w["approvers"], json!(["emp-david"]));
    assert_eq!(w["hosts"], json!(["forge"]));
    assert_eq!(p["hosts"], json!(["forge"]));
    assert_eq!(w["argv"], json!([REBOOT, "{1}", "{2}"]));
    assert_eq!(p["argv"], json!([REBOOT, "--plan", "{1}"]));
    let names = |v: &Value| -> Vec<String> {
        v["params"]
            .as_array()
            .expect("params")
            .iter()
            .map(|x| x["name"].as_str().unwrap_or_default().to_string())
            .collect()
    };
    assert_eq!(names(&w), ["node", "plan_sha256"], "one node per request");
    assert_eq!(names(&p), ["node"]);
    // The script's own read-back fits inside the runner's kill.
    assert!(w["timeout"].as_u64().unwrap_or(0) > 1200 + 300, "{w}");
}

/// N6: the script's header names the verb file's own timeout, and N3:
/// neither the script nor the verb rows claim a drain a Talos reboot
/// does not run.
#[test]
fn the_script_and_its_rows_say_what_the_reboot_does() {
    let w = verb("reboot-node");
    let p = verb("plan-a-node-reboot");
    let script = std::fs::read_to_string(repo_root().join(REBOOT)).expect("script");
    let timeout = w["timeout"].as_u64().expect("timeout");
    assert!(
        script.contains(&format!("inside the verb's {timeout} s timeout")),
        "the header names the verb file's timeout, {timeout} s"
    );
    for (what, body) in [
        ("reboot-node.sh", script.as_str()),
        ("reboot-node.json", w["about"].as_str().unwrap_or_default()),
        (
            "plan-a-node-reboot.json",
            p["about"].as_str().unwrap_or_default(),
        ),
    ] {
        assert!(
            !body.contains("cordons and drains"),
            "{what} claims Talos's reboot cordons and drains — its Reboot sequence runs no drain"
        );
        // Review bcad9f0b B2: the kubelet's graceful node shutdown leaves
        // controller-owned pods Failed and their controllers replace them,
        // so no pod "starts again" in place.
        for untrue in ["evicted or moved", "starts again on the node"] {
            assert!(
                !body.contains(untrue),
                "{what} claims {untrue:?} — a Talos reboot terminates and replaces controller-owned pods"
            );
        }
    }
}
