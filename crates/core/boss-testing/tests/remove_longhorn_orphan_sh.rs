//! The orphan-reclaim pair (backlog 7aeae95b, design 3627da44 Q1): the
//! read-only `plan-a-longhorn-orphan-removal` (`infra/forge/
//! remove-longhorn-orphan.sh --plan`) and the passkey-approved
//! `remove-longhorn-orphan`.
//!
//! WHY. Alarm 95ef7f0e (disk_tight:cp-1) has had no reclaim door since
//! 2026-11-10. node-disk-usage now names seven replica orphans on cp-1
//! beside about 106 GiB of nodefs nothing it reads accounts for (ops
//! c968ecd6, 2026-12-13), each DataCleanable True with its volume whole
//! without it, and nothing could remove one. David's answer to Q1 permits
//! one door for one named orphan, a signed plan and his passkey on every
//! destructive run, and refused a control plane until a separate scope
//! decision was recorded. Design 649827d1's Q1 (David, 2026-11-30) is
//! that decision: a control plane is in scope for bytes a named
//! controller disowns, never while another control-plane member is
//! NotReady — so cp-1 is now planned, with its peers' Ready signed.
//!
//! THE BOUND each test below pins, one refusal per conjunct: one orphan
//! object, not being deleted, of type replica with a replica-directory
//! DataName; its node a Talos node whose kind the registry and the
//! cluster agree on, and on a control plane every control plane Ready;
//! its controller owner that node, DataCleanable True, Error not True,
//! the Longhorn node Ready and reporting the orphan's non-empty disk UUID
//! at its path; no replica anywhere naming the directory, none on the
//! node naming none; its volume attached, healthy, with its wanted count
//! (one or more) of active healthy copies under other directories;
//! Longhorn v1.11.3. (Review 9acafd9b F3 found nine checks no test here
//! turns red on removing; that gap is still open.) The
//! write is ONE delete preconditioned on the uid and resourceVersion, and
//! its effect is read back: NotFound, not recorded again, the volume
//! still healthy.
//!
//! HOW THIS IS MEASURED. The script runs for real; `sudo` is stubbed on
//! PATH as a small cluster behind the kubectl door, and the estate
//! registry is served from a file. The stub's delete honours the
//! DeleteOptions preconditions as the API server does, so a delete bound
//! to the wrong object fails here too. Nothing here reaches a cluster.

use boss_testing::{repo_root, scratch_dir, write_exec, write_file};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Output};

const SCRIPT: &str = "infra/forge/remove-longhorn-orphan.sh";
const ORPHAN: &str = "orphan-192bf82253bc0ae54b02cd5c643e921183b2dc38286a9ee6e088a0240712f368";
const VOL: &str = "pvc-93e11a6e-6999-41a8-9df3-622f36b7ff56";
const DATA: &str = "pvc-93e11a6e-6999-41a8-9df3-622f36b7ff56-483565cd";
const DISK: &str = "default-disk-1030700000000";
const DISK_UUID: &str = "844915d9-6a5b-4da9-9619-8f3d188d632b";

/// The stand-in behind the kubectl door. State under $STUB_STATE:
/// `ip-<node>` its InternalIP, `cp-<node>` a control-plane label,
/// `orphan.json` the one orphan (absent: NotFound), `lh-<node>.json` the
/// Longhorn node, `vol.json` the volume, `replicas.json` the replica
/// items, `version` the current-longhorn-version value. A delete --raw of
/// the orphan reads its DeleteOptions on stdin and refuses, as the API
/// server does, a uid or resourceVersion that is not the object's.
/// STUB_ORPHAN bends ONE fact after an accepted delete: `stays` (the
/// finalizer never runs), `again` (the directory is recorded again under
/// the same name with a new uid), `degraded` (the volume degrades).
/// STUB_RV_MOVED=1 bumps the orphan's resourceVersion at delete time;
/// STUB_FORBIDDEN=1 answers every longhorn.io read as RBAC does. The
/// control-plane list (`get nodes -l …control-plane`) is every node with a
/// `cp-<node>` file, Ready from `ready-<node>` (True when absent; `none`
/// reports no Ready condition at all); STUB_CPS_UNREAD=1 answers it as
/// RBAC does; STUB_CPS_HIDE leaves the names it lists (space-separated)
/// out of the list though their Nodes still read as control planes; and
/// STUB_CPS_FLIP=<node> reads that node Ready=False on every list read
/// after the STUB_CPS_FLIP_AFTER-th, counted in `cps-reads`.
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
forbid() {
    [ -z "${STUB_FORBIDDEN:-}" ] || { echo "Error from server (Forbidden): $1 is forbidden" >&2; exit 1; }
}
case "$1 $2" in
"get nodes")
    [ -z "${STUB_CPS_UNREAD:-}" ] || { echo "Error from server (Forbidden): nodes is forbidden" >&2; exit 1; }
    reads=$(( $(cat "$S/cps-reads" 2>/dev/null || echo 0) + 1 ))
    echo "$reads" > "$S/cps-reads"
    items=""
    for f in "$S"/cp-*; do
        [ -e "$f" ] || continue
        n="${f##*/cp-}"
        case " ${STUB_CPS_HIDE:-} " in *" $n "*) continue ;; esac
        r="$(cat "$S/ready-$n" 2>/dev/null || echo True)"
        [ "$n" = "${STUB_CPS_FLIP:-}" ] && [ "$reads" -gt "${STUB_CPS_FLIP_AFTER:-0}" ] && r=False
        conds="[{\"type\":\"Ready\",\"status\":\"$r\"}]"
        [ "$r" = none ] && conds="[{\"type\":\"MemoryPressure\",\"status\":\"False\"}]"
        items="$items${items:+,}{\"kind\":\"Node\",\"metadata\":{\"name\":\"$n\"},\"status\":{\"conditions\":$conds}}"
    done
    printf '{"apiVersion":"v1","kind":"List","items":[%s]}\n' "$items"
    exit 0 ;;
"get node")
    n="$3"
    [ -f "$S/ip-$n" ] || { echo "Error from server (NotFound): nodes \"$n\" not found" >&2; exit 1; }
    labels='"kubernetes.io/hostname":"'"$n"'"'
    [ -f "$S/cp-$n" ] && labels="$labels"',"node-role.kubernetes.io/control-plane":""'
    printf '{"kind":"Node","metadata":{"name":"%s","uid":"uid-%s","labels":{%s}},"spec":{},"status":{"addresses":[{"type":"InternalIP","address":"%s"}]}}\n' "$n" "$n" "$labels" "$(cat "$S/ip-$n")"
    exit 0 ;;
"get orphans.longhorn.io")
    forbid orphans.longhorn.io
    [ -f "$S/orphan.json" ] || { echo "Error from server (NotFound): orphans.longhorn.io \"$3\" not found" >&2; exit 1; }
    cat "$S/orphan.json"; exit 0 ;;
"get nodes.longhorn.io")
    forbid nodes.longhorn.io
    f="$S/lh-$3.json"
    [ -f "$f" ] || { echo "Error from server (NotFound): nodes.longhorn.io \"$3\" not found" >&2; exit 1; }
    cat "$f"; exit 0 ;;
"get volumes.longhorn.io")
    forbid volumes.longhorn.io
    [ -f "$S/vol.json" ] || { echo "Error from server (NotFound): volumes.longhorn.io \"$3\" not found" >&2; exit 1; }
    cat "$S/vol.json"; exit 0 ;;
"get replicas.longhorn.io")
    forbid replicas.longhorn.io
    printf '{"apiVersion":"v1","kind":"List","items":%s}\n' "$(cat "$S/replicas.json")"; exit 0 ;;
"get settings.longhorn.io")
    forbid settings.longhorn.io
    printf '{"kind":"Setting","metadata":{"name":"%s"},"value":"%s"}\n' "$3" "$(cat "$S/version")"; exit 0 ;;
"get --raw")
    printf '{"node":{"fs":{"usedBytes":%s}}}\n' "$(cat "$S/used" 2>/dev/null || echo 177271799808)"; exit 0 ;;
"delete --raw")
    body="$(cat)"
    [ -f "$S/orphan.json" ] || { echo "Error from server (NotFound): orphans.longhorn.io not found" >&2; exit 1; }
    python3 - "$S" "$body" "${STUB_ORPHAN:-}" "${STUB_RV_MOVED:-}" <<'PY' || exit 1
import json, os, sys
S, body, mode, moved = sys.argv[1], json.loads(sys.argv[2]), sys.argv[3], sys.argv[4]
o = json.load(open(S + "/orphan.json"))
if moved:
    o["metadata"]["resourceVersion"] = "99"
pre = body.get("preconditions", {})
if pre.get("uid") != o["metadata"]["uid"] or pre.get("resourceVersion") != o["metadata"]["resourceVersion"]:
    print("Error from server (Conflict): Operation cannot be fulfilled: the ResourceVersion in the precondition does not match", file=sys.stderr)
    sys.exit(1)
if mode == "stays":
    o["metadata"]["deletionTimestamp"] = "2026-12-15T00:00:00Z"
    json.dump(o, open(S + "/orphan.json", "w"))
elif mode == "again":
    o["metadata"]["uid"] = "a-new-uid"
    json.dump(o, open(S + "/orphan.json", "w"))
else:
    os.remove(S + "/orphan.json")
if mode == "degraded":
    v = json.load(open(S + "/vol.json"))
    v["status"]["robustness"] = "degraded"
    json.dump(v, open(S + "/vol.json", "w"))
PY
    echo '{"kind":"Status","status":"Success"}'; exit 0 ;;
esac
echo "stub: unexpected kubectl call: $*" >&2
exit 2
"#;

struct Cluster {
    dir: PathBuf,
}

fn needs_tools() {
    for tool in ["jq", "sha256sum", "python3"] {
        let ok = Command::new(tool)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
        assert!(
            ok,
            "remove_longhorn_orphan_sh: no {tool} on this box — the gate image has it, and a \
             trust-boundary test that cannot run must fail, never pass by returning early"
        );
    }
}

fn registry_row(id: &str, address: &str, role: &str) -> Value {
    json!({
        "id": id, "label": id, "address": address, "role": role, "roles": [],
        "cpu": 4, "memory_gb": 15, "disk_gb": 236, "notes": null, "retired": false
    })
}

/// cp-1's first orphan as ops c968ecd6 read it on 2026-12-13, moved onto
/// a worker (w-2) so the bound that refuses a control plane can be told
/// from every other.
fn orphan(node: &str) -> Value {
    json!({
        "apiVersion": "longhorn.io/v1beta2", "kind": "Orphan",
        "metadata": {"namespace": "longhorn-system", "name": ORPHAN,
                     "uid": "d179acec-551d-4a7b-92c4-9cd02e1d5c8c", "resourceVersion": "40"},
        "spec": {"nodeID": node, "orphanType": "replica",
                 "parameters": {"DiskName": DISK, "DiskUUID": DISK_UUID,
                                "DiskPath": "/var/lib/longhorn/", "DataName": DATA}},
        "status": {"ownerID": node, "conditions": [
            {"type": "DataCleanable", "status": "True"},
            {"type": "Error", "status": "False"}]}
    })
}

fn lh_node(name: &str) -> Value {
    json!({
        "apiVersion": "longhorn.io/v1beta2", "kind": "Node",
        "metadata": {"name": name, "namespace": "longhorn-system"},
        "spec": {"disks": {DISK: {"path": "/var/lib/longhorn", "allowScheduling": true}}},
        "status": {"conditions": [{"type": "Ready", "status": "True"}],
                   "diskStatus": {DISK: {"diskUUID": DISK_UUID}}}
    })
}

fn volume() -> Value {
    json!({
        "apiVersion": "longhorn.io/v1beta2", "kind": "Volume",
        "metadata": {"name": VOL, "namespace": "longhorn-system"},
        "spec": {"numberOfReplicas": 2},
        "status": {"state": "attached", "robustness": "healthy"}
    })
}

fn replica(name: &str, vol: &str, node: &str, dir: &str) -> Value {
    json!({"metadata": {"name": name, "namespace": "longhorn-system"},
           "spec": {"volumeName": vol, "nodeID": node, "dataDirectoryName": dir,
                    "active": true,
                    "healthyAt": "2026-12-01T00:00:00Z", "failedAt": ""}})
}

/// The volume's two healthy copies on w-3, and one replica of another
/// volume on w-2 under its own directory.
fn replicas() -> Value {
    json!([
        replica(
            &format!("{VOL}-r-1"),
            VOL,
            "w-3",
            &format!("{VOL}-aaaaaaaa")
        ),
        replica(
            &format!("{VOL}-r-2"),
            VOL,
            "w-3",
            &format!("{VOL}-bbbbbbbb")
        ),
        replica("pvc-other-r-1", "pvc-other", "w-2", "pvc-other-cccccccc"),
    ])
}

impl Cluster {
    fn new(name: &str) -> Self {
        needs_tools();
        let dir = scratch_dir(&format!("remove-longhorn-orphan-{name}"));
        std::fs::create_dir_all(dir.join("bin")).expect("bin");
        std::fs::create_dir_all(dir.join("state")).expect("state");
        write_exec(&dir.join("bin/sudo"), STUB);
        let c = Cluster { dir };
        write_file(
            &c.dir.join("nodes.json"),
            &json!({"data": [
                registry_row("forge", "10.20.0.15", "forge"),
                registry_row("cp-1", "10.20.0.11", "talos-control-plane"),
                registry_row("cp-2", "10.20.0.12", "talos-control-plane"),
                registry_row("cp-3", "10.20.0.13", "talos-control-plane"),
                registry_row("w-2", "10.20.0.16", "talos-worker"),
            ]})
            .to_string(),
        );
        c.state("ip-cp-1", "10.20.0.11");
        c.state("cp-cp-1", "");
        // Its two peers, which the cluster lists as control planes.
        for (n, ip) in [("cp-2", "10.20.0.12"), ("cp-3", "10.20.0.13")] {
            c.state(&format!("ip-{n}"), ip);
            c.state(&format!("cp-{n}"), "");
        }
        c.state("ip-w-2", "10.20.0.16");
        c.json("orphan.json", orphan("w-2"));
        c.json("lh-w-2.json", lh_node("w-2"));
        c.json("lh-cp-1.json", lh_node("cp-1"));
        c.json("vol.json", volume());
        c.json("replicas.json", replicas());
        c.state("version", "v1.11.3");
        c
    }

    fn state(&self, file: &str, body: &str) {
        write_file(&self.dir.join("state").join(file), body);
    }

    fn json(&self, file: &str, v: Value) {
        self.state(file, &v.to_string());
    }

    fn bend(&self, file: &str, f: impl Fn(&mut Value)) {
        let p = self.dir.join("state").join(file);
        let mut v: Value =
            serde_json::from_str(&std::fs::read_to_string(&p).expect(file)).expect("json");
        f(&mut v);
        self.json(file, v);
    }

    fn bend_registry(&self, f: impl Fn(&mut Vec<Value>)) {
        let p = self.dir.join("nodes.json");
        let mut v: Value =
            serde_json::from_str(&std::fs::read_to_string(&p).expect("nodes.json")).expect("json");
        f(v["data"].as_array_mut().expect("data"));
        write_file(&p, &v.to_string());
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
            .env(
                "BOSS_ESTATE_NODES_URL",
                format!("file://{}", self.dir.join("nodes.json").display()),
            )
            .env("BOSS_FORGE_REGISTRY_HOST", "reg.test")
            .env("BOSS_OPS_DIR", self.dir.join("boss-ops"))
            .env("BOSS_TALOSCTL", self.dir.join("talosctl"))
            .env("BOSS_LONGHORN_ORPHAN_WAIT_S", "2")
            .env("BOSS_LONGHORN_ORPHAN_POLL_S", "1")
            .env("BOSS_LONGHORN_ORPHAN_SETTLE_S", "0")
            .env("STUB_ARGV", self.dir.join("argv"))
            .env("STUB_STATE", self.dir.join("state"));
        for (k, v) in env {
            c.env(k, v);
        }
        c.output().expect("the script runs")
    }

    fn argv(&self) -> String {
        std::fs::read_to_string(self.dir.join("argv")).unwrap_or_default()
    }

    fn deletes(&self) -> Vec<String> {
        self.argv()
            .lines()
            .filter(|l| l.contains("kubectl --kubeconfig=/kc delete "))
            .map(str::to_string)
            .collect()
    }

    fn plan(&self) -> (String, String) {
        self.plan_on("w-2")
    }

    fn plan_on(&self, node: &str) -> (String, String) {
        let o = self.run(&["--plan", node, ORPHAN], &[]);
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

    /// A refusal: exit 78, no delete, no plan on stdout, and the text.
    fn refused(&self, args: &[&str]) -> String {
        let o = self.run(args, &[]);
        let out = text(&o);
        assert_eq!(o.status.code(), Some(78), "{args:?} is refused: {out}");
        assert!(
            self.deletes().is_empty(),
            "a refusal deletes nothing: {}",
            self.argv()
        );
        assert!(
            !String::from_utf8_lossy(&o.stdout)
                .lines()
                .any(|l| l.starts_with("plan: ")),
            "a refusal renders no plan: {out}"
        );
        out
    }

    fn orphan_present(&self) -> bool {
        self.dir.join("state/orphan.json").exists()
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

/// The lines of `out` the write's declared `effect` matches, judged by
/// the runner's own engine (jq's `test`).
fn effect_lines(out: &str) -> Vec<String> {
    let re = verb("remove-longhorn-orphan")["effect"]
        .as_str()
        .expect("remove-longhorn-orphan declares an `effect`")
        .to_string();
    out.lines()
        .filter(|l| {
            let o = Command::new("jq")
                .args(["-n", "--arg", "re", &re, "--arg", "l", l, "$l | test($re)"])
                .output()
                .expect("jq runs");
            assert!(o.status.success(), "jq judges {re:?}: {o:?}");
            String::from_utf8_lossy(&o.stdout).trim() == "true"
        })
        .map(str::to_string)
        .collect()
}

// ------------------------------------------------------------------- plan

#[test]
fn the_plan_renders_one_orphan_on_a_worker_and_deletes_nothing() {
    let c = Cluster::new("plan");
    let (plan, hash) = c.plan();
    for want in [
        "plan: remove-longhorn-orphan",
        &format!("orphan: {ORPHAN} (uid d179acec-551d-4a7b-92c4-9cd02e1d5c8c), type replica"),
        "node: w-2",
        "address: 10.20.0.16",
        "estate role: talos-worker",
        &format!("disk: {DISK} (diskUUID {DISK_UUID}) at /var/lib/longhorn"),
        &format!("data: {DATA}"),
        "owner w-2, DataCleanable True",
        &format!("volume: {VOL} attached, robustness healthy, 2 of 2 wanted"),
        &format!("replica {VOL}-r-1 on w-3"),
        &format!(
            "kubectl delete --raw /apis/longhorn.io/v1beta2/namespaces/longhorn-system/orphans/{ORPHAN}"
        ),
        "preconditioned on the uid",
    ] {
        assert!(plan.contains(want), "the plan says {want:?}:\n{plan}");
    }
    assert_eq!(hash.len(), 64, "{hash}");
    assert!(c.deletes().is_empty(), "the plan deletes nothing");
    assert!(c.orphan_present());
    assert!(effect_lines(&plan).is_empty(), "{plan}");
    // A worker reads no control-plane list and signs none.
    assert!(!plan.contains("control planes:"), "{plan}");
    assert!(!c.argv().contains(" get nodes "), "{}", c.argv());

    // Deterministic, and blind to the resourceVersion and nodefs used.
    let (again, hash2) = c.plan();
    assert_eq!((&plan, &hash), (&again, &hash2));
    c.bend("orphan.json", |o| {
        o["metadata"]["resourceVersion"] = json!("41")
    });
    c.state("used", "1");
    assert_eq!(c.plan().1, hash, "neither is signed");

    // The uid IS signed: an orphan recorded anew is a different plan.
    c.bend("orphan.json", |o| o["metadata"]["uid"] = json!("another"));
    assert_ne!(c.plan().1, hash, "the orphan's uid is signed");
}

/// Design 649827d1 Q1 (David, 2026-11-30) gave the door a control-plane
/// scope: cp-1's own orphans, the ones alarm 95ef7f0e is about, are
/// planned — with every control plane's Ready named in the signed bytes.
#[test]
fn an_orphan_on_a_control_plane_is_planned_with_its_peers_signed() {
    let c = Cluster::new("control-plane");
    c.json("orphan.json", orphan("cp-1"));
    let o = c.run(&["--plan", "cp-1", ORPHAN], &[]);
    let out = text(&o);
    assert!(o.status.success(), "cp-1 is planned: {out}");
    let plan = String::from_utf8_lossy(&o.stdout).to_string();
    for want in [
        "node: cp-1",
        "address: 10.20.0.11",
        "estate role: talos-control-plane",
        "control planes: cp-1 Ready=True, cp-2 Ready=True, cp-3 Ready=True",
        "owner cp-1, DataCleanable True",
    ] {
        assert!(plan.contains(want), "the plan says {want:?}:\n{plan}");
    }
    assert!(c.deletes().is_empty(), "the plan deletes nothing");
}

/// Never while another control-plane member is NotReady (649827d1 Q1):
/// refused at the plan, and at the write when a peer went down after
/// the signature — the peers are signed, so the hash moves.
#[test]
fn a_control_plane_with_a_peer_not_ready_is_refused_at_plan_and_write() {
    let c = Cluster::new("cp-peer-down");
    c.json("orphan.json", orphan("cp-1"));
    c.state("ready-cp-2", "False");
    let out = c.refused(&["--plan", "cp-1", ORPHAN]);
    assert!(
        out.contains("a control plane is not Ready (cp-2 Ready=False;)"),
        "{out}"
    );
    assert!(
        !c.argv().contains("orphans.longhorn.io"),
        "judged before the orphan is read: {}",
        c.argv()
    );

    // Signed with every peer up, then cp-3 goes Unknown: the write
    // refuses and deletes nothing.
    c.state("ready-cp-2", "True");
    let o = c.run(&["--plan", "cp-1", ORPHAN], &[]);
    assert!(o.status.success(), "{}", text(&o));
    let stderr = String::from_utf8_lossy(&o.stderr).to_string();
    let hash = stderr
        .lines()
        .find_map(|l| l.strip_prefix("plan-sha256: "))
        .unwrap_or_else(|| panic!("plan-sha256 on stderr: {stderr}"))
        .trim()
        .to_string();
    c.state("ready-cp-3", "Unknown");
    let out = c.refused(&["cp-1", ORPHAN, &hash]);
    assert!(out.contains("cp-3 Ready=Unknown"), "{out}");
    assert!(c.orphan_present());

    // Stricter than Q1's words, on purpose: the node itself not Ready is
    // refused too, since a NotReady member is one fewer for etcd however
    // it is counted.
    c.state("ready-cp-3", "True");
    c.state("ready-cp-1", "False");
    let out = c.refused(&["--plan", "cp-1", ORPHAN]);
    assert!(out.contains("cp-1 Ready=False"), "{out}");
}

/// A control-plane list that could not be read is no quorum: CANNOT
/// ANSWER, no plan.
#[test]
fn a_control_plane_whose_peers_cannot_be_read_cannot_answer() {
    let c = Cluster::new("cp-unread");
    c.json("orphan.json", orphan("cp-1"));
    let o = c.run(&["--plan", "cp-1", ORPHAN], &[("STUB_CPS_UNREAD", "1")]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(text(&o).contains("CANNOT ANSWER"), "{}", text(&o));
    assert!(!String::from_utf8_lossy(&o.stdout).contains("plan: "));
}

/// Review 701b4e08 F1: a control plane the estate registry declares and
/// the cluster does not list — its Node gone, or its label lost while it
/// is rebuilt — is no Ready peer. The list was judged alone, so with cp-2
/// absent the plan read "cp-1 Ready=True, cp-3 Ready=True — every control
/// plane Ready" and the write deleted. The two sets must be equal, the
/// difference named, and a retired row is history, not a member.
#[test]
fn a_declared_control_plane_the_cluster_does_not_list_is_refused() {
    let c = Cluster::new("cp-unlisted");
    c.json("orphan.json", orphan("cp-1"));
    std::fs::remove_file(c.dir.join("state/cp-cp-2")).expect("rm");
    let out = c.refused(&["--plan", "cp-1", ORPHAN]);
    assert!(
        out.contains("declares control plane(s) the cluster does not list: cp-2"),
        "{out}"
    );
    assert!(
        !c.argv().contains("orphans.longhorn.io"),
        "judged before the orphan is read: {}",
        c.argv()
    );

    // Signed with all three listed, then cp-3 drops out of the list: the
    // write refuses and deletes nothing.
    c.state("cp-cp-2", "");
    let (_, hash) = c.plan_on("cp-1");
    std::fs::remove_file(c.dir.join("state/cp-cp-3")).expect("rm");
    let out = c.refused(&["cp-1", ORPHAN, &hash]);
    assert!(out.contains("does not list: cp-3"), "{out}");
    assert!(c.orphan_present());

    // The reverse: a control plane the cluster lists and the registry
    // does not declare is a disagreement, refused.
    c.state("cp-cp-3", "");
    c.state("cp-cp-4", "");
    let out = c.refused(&["--plan", "cp-1", ORPHAN]);
    assert!(
        out.contains("lists control plane(s) the estate registry does not declare: cp-4"),
        "{out}"
    );

    // A retired control-plane row is not a member the cluster owes.
    std::fs::remove_file(c.dir.join("state/cp-cp-4")).expect("rm");
    let mut retired = registry_row("cp-9", "10.20.0.19", "talos-control-plane");
    retired["retired"] = json!(true);
    c.bend_registry(|rows| rows.push(retired.clone()));
    let (plan, _) = c.plan_on("cp-1");
    assert!(
        plan.contains("control planes: cp-1 Ready=True, cp-2 Ready=True, cp-3 Ready=True"),
        "{plan}"
    );
}

/// Review 701b4e08 F3: the list checks no test turned red on removing.
#[test]
fn an_empty_list_a_list_without_the_node_and_no_ready_condition_are_refused() {
    let c = Cluster::new("cp-list-shapes");
    c.json("orphan.json", orphan("cp-1"));
    // An empty list: no evidence is not a quorum.
    let o = c.run(
        &["--plan", "cp-1", ORPHAN],
        &[("STUB_CPS_HIDE", "cp-1 cp-2 cp-3")],
    );
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(out.contains("lists no control-plane Node"), "{out}");
    assert!(c.deletes().is_empty());
    // The node itself missing from a list that names its peers.
    let o = c.run(&["--plan", "cp-1", ORPHAN], &[("STUB_CPS_HIDE", "cp-1")]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(
        out.contains("control-plane list does not name cp-1"),
        "{out}"
    );
    // A Node that reports no Ready condition is not Ready.
    c.state("ready-cp-2", "none");
    let out = c.refused(&["--plan", "cp-1", ORPHAN]);
    assert!(
        out.contains("a control plane is not Ready (cp-2 Ready=unreported;)"),
        "{out}"
    );
}

/// Review 701b4e08 F2: the peers are read again just before the delete,
/// not only at the plan's re-render — a peer that goes NotReady during
/// the Longhorn reads in between stops the write.
#[test]
fn a_peer_that_goes_down_after_the_writes_own_read_stops_the_delete() {
    let c = Cluster::new("cp-flip");
    c.json("orphan.json", orphan("cp-1"));
    let (_, hash) = c.plan_on("cp-1");
    std::fs::remove_file(c.dir.join("state/cps-reads")).expect("rm");
    let o = c.run(
        &["cp-1", ORPHAN, &hash],
        &[("STUB_CPS_FLIP", "cp-2"), ("STUB_CPS_FLIP_AFTER", "1")],
    );
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains("cp-2 Ready=False"), "{out}");
    assert!(c.deletes().is_empty(), "nothing deleted: {}", c.argv());
    assert!(c.orphan_present());
}

/// Review 701b4e08 F3/F4: an approved write on a control plane runs to
/// its effect, and reads every control plane's Ready again after the
/// settle, printed as evidence beside the effect.
#[test]
fn an_approved_write_on_a_control_plane_reads_its_peers_after_the_effect() {
    let c = Cluster::new("cp-write");
    c.json("orphan.json", orphan("cp-1"));
    let (plan, hash) = c.plan_on("cp-1");
    assert!(plan.contains("estate role: talos-control-plane"), "{plan}");
    let o = c.run(&["cp-1", ORPHAN, &hash], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert_eq!(c.deletes().len(), 1, "one delete: {}", c.argv());
    assert!(!c.orphan_present());
    assert_eq!(effect_lines(&out).len(), 1, "one effect line: {out}");
    assert!(
        out.contains(
            "control planes after the delete: cp-1 Ready=True, cp-2 Ready=True, cp-3 Ready=True"
        ),
        "{out}"
    );
}

/// The registry and the cluster must agree on the kind of node, both
/// ways, and a node that is not Talos opens no door (review 9acafd9b F5:
/// the scope needed node_agree_cluster, not only node_require_talos).
#[test]
fn a_registry_and_cluster_that_disagree_are_refused() {
    let c = Cluster::new("cp-disagree");
    c.json("orphan.json", orphan("cp-1"));
    // A registry row edited to call a control plane a worker.
    write_file(
        &c.dir.join("nodes.json"),
        &json!({"data": [registry_row("cp-1", "10.20.0.11", "talos-worker")]}).to_string(),
    );
    let out = c.refused(&["--plan", "cp-1", ORPHAN]);
    assert!(out.contains("calls it a control plane"), "{out}");
    assert!(
        !c.argv().contains("orphans.longhorn.io"),
        "the orphan is never read on a disagreement: {}",
        c.argv()
    );

    // A registry control plane the cluster does not label as one.
    write_file(
        &c.dir.join("nodes.json"),
        &json!({"data": [registry_row("cp-1", "10.20.0.11", "talos-control-plane")]}).to_string(),
    );
    std::fs::remove_file(c.dir.join("state/cp-cp-1")).expect("rm");
    let out = c.refused(&["--plan", "cp-1", ORPHAN]);
    assert!(out.contains("carries no control-plane label"), "{out}");

    // Not a Talos node at all: refused before any door.
    let f = Cluster::new("cp-forge");
    let out = f.refused(&["--plan", "forge", ORPHAN]);
    assert!(out.contains("not a Talos node"), "{out}");
    assert!(f.argv().is_empty(), "no door opened: {}", f.argv());
}

/// The node the packet names must be the orphan's own: naming a worker
/// cannot aim the door at a control plane's orphan.
#[test]
fn a_node_that_is_not_the_orphans_own_is_refused() {
    let c = Cluster::new("other-node");
    c.json("orphan.json", orphan("cp-1"));
    let out = c.refused(&["--plan", "w-2", ORPHAN]);
    assert!(out.contains("recorded on node 'cp-1', not w-2"), "{out}");
}

/// One bend per conjunct, each refused with nothing deleted and the
/// refusal naming it.
fn bound_refuses(name: &str, bend: impl Fn(&Cluster), says: &str) {
    let c = Cluster::new(&format!("bound-{name}"));
    bend(&c);
    let out = c.refused(&["--plan", "w-2", ORPHAN]);
    assert!(out.contains(says), "{name} names {says:?}: {out}");
}

#[test]
fn each_conjunct_of_the_bound_refuses_on_its_own() {
    bound_refuses(
        "absent",
        |c| std::fs::remove_file(c.dir.join("state/orphan.json")).expect("rm"),
        "records no orphan",
    );
    bound_refuses(
        "deleting",
        |c| {
            c.bend("orphan.json", |o| {
                o["metadata"]["deletionTimestamp"] = json!("2026-12-15T00:00:00Z")
            })
        },
        "being deleted already",
    );
    bound_refuses(
        "instance",
        |c| {
            c.bend("orphan.json", |o| {
                o["spec"]["orphanType"] = json!("engine-instance")
            })
        },
        "not replica",
    );
    bound_refuses(
        "data-shape",
        |c| {
            c.bend("orphan.json", |o| {
                o["spec"]["parameters"]["DataName"] = json!("../../etc")
            })
        },
        "not a replica directory",
    );
    bound_refuses(
        "owner",
        |c| c.bend("orphan.json", |o| o["status"]["ownerID"] = json!("w-3")),
        "controller owner is w-3",
    );
    bound_refuses(
        "not-cleanable",
        |c| {
            c.bend("orphan.json", |o| {
                o["status"]["conditions"][0]["status"] = json!("False")
            })
        },
        "DataCleanable reads False",
    );
    bound_refuses(
        "cleanable-unreported",
        |c| c.bend("orphan.json", |o| o["status"]["conditions"] = json!([])),
        "DataCleanable reads unreported",
    );
    bound_refuses(
        "error",
        |c| {
            c.bend("orphan.json", |o| {
                o["status"]["conditions"][1]["status"] = json!("True")
            })
        },
        "Error reads True",
    );
    bound_refuses(
        "node-not-ready",
        |c| {
            c.bend("lh-w-2.json", |n| {
                n["status"]["conditions"][0]["status"] = json!("False")
            })
        },
        "Ready=False",
    );
    bound_refuses(
        "disk-gone",
        |c| {
            c.bend("orphan.json", |o| {
                o["spec"]["parameters"]["DiskUUID"] = json!("disk-before-reregister")
            })
        },
        "is no disk Longhorn reports",
    );
    bound_refuses(
        "disk-path",
        |c| {
            c.bend("orphan.json", |o| {
                o["spec"]["parameters"]["DiskPath"] = json!("/var/mnt/data")
            })
        },
        "is not the path of disk",
    );
    bound_refuses(
        "in-use",
        |c| {
            c.bend("replicas.json", |r| {
                r.as_array_mut()
                    .expect("items")
                    .push(replica("pvc-x-r-9", VOL, "w-2", DATA))
            })
        },
        "it is in use",
    );
    bound_refuses(
        "nameless",
        |c| {
            c.bend("replicas.json", |r| {
                r.as_array_mut()
                    .expect("items")
                    .push(replica("pvc-y-r-9", "pvc-y", "w-2", ""))
            })
        },
        "name no data directory",
    );
    bound_refuses(
        "volume-absent",
        |c| std::fs::remove_file(c.dir.join("state/vol.json")).expect("rm"),
        "which Longhorn does not list",
    );
    bound_refuses(
        "detached",
        |c| c.bend("vol.json", |v| v["status"]["state"] = json!("detached")),
        "not attached",
    );
    bound_refuses(
        "degraded",
        |c| {
            c.bend("vol.json", |v| {
                v["status"]["robustness"] = json!("degraded")
            })
        },
        "robustness degraded",
    );
    bound_refuses(
        "no-count",
        |c| {
            c.bend("vol.json", |v| {
                v["spec"]
                    .as_object_mut()
                    .expect("spec")
                    .remove("numberOfReplicas");
            })
        },
        "no spec.numberOfReplicas",
    );
    bound_refuses(
        "short",
        |c| c.bend("vol.json", |v| v["spec"]["numberOfReplicas"] = json!(3)),
        "2 of 3 wanted",
    );
    // A copy that is failed, or being deleted, keeps nothing whole.
    bound_refuses(
        "failed-copy",
        |c| {
            c.bend("replicas.json", |r| {
                r[0]["spec"]["failedAt"] = json!("2026-12-14T00:00:00Z")
            })
        },
        "1 of 2 wanted",
    );
    bound_refuses("version", |c| c.state("version", "v1.12.0"), "not v1.11.3");
    // Review 9acafd9b F1: a record on ANOTHER node naming this directory
    // is in use, never a surviving copy (Longhorn matches by disk).
    bound_refuses(
        "named-elsewhere",
        |c| {
            c.bend("replicas.json", |r| {
                r.as_array_mut()
                    .expect("items")
                    .push(replica("pvc-z-r-9", VOL, "w-9", DATA))
            })
        },
        "pvc-z-r-9 on w-9 name",
    );
    // F2: an inactive record is no copy (lh_healthy requires active).
    bound_refuses(
        "inactive-copy",
        |c| c.bend("replicas.json", |r| r[0]["spec"]["active"] = json!(false)),
        "1 of 2 wanted",
    );
    // Review 701b4e08 F3: a healthy copy that names no directory is not
    // a copy under some OTHER directory, so it keeps nothing whole.
    bound_refuses(
        "nameless-copy",
        |c| {
            c.bend("replicas.json", |r| {
                r[0]["spec"]["dataDirectoryName"] = json!("")
            })
        },
        "1 of 2 wanted",
    );
    // F6: a wanted count of zero, and no DiskUUID on either side.
    bound_refuses(
        "zero-count",
        |c| c.bend("vol.json", |v| v["spec"]["numberOfReplicas"] = json!(0)),
        "a count below one",
    );
    bound_refuses(
        "no-disk-uuid",
        |c| {
            c.bend("orphan.json", |o| {
                o["spec"]["parameters"]["DiskUUID"] = json!("")
            });
            c.bend("lh-w-2.json", |n| {
                n["status"]["diskStatus"][DISK]["diskUUID"] = json!("")
            });
        },
        "names no DiskUUID",
    );
}

#[test]
fn a_bad_name_or_hash_is_refused_before_any_door() {
    let c = Cluster::new("argv");
    for args in [
        vec!["--plan", "w-2", "orphan-xyz"],
        vec!["--plan", "W-2", ORPHAN],
        vec!["--plan", ORPHAN],
        vec!["--plan"],
        vec!["w-2", ORPHAN],
        vec!["w-2", ORPHAN, "not-a-hash"],
    ] {
        c.refused(&args);
    }
    assert!(c.argv().is_empty(), "no door opened: {}", c.argv());
}

#[test]
fn a_read_that_could_not_look_cannot_answer() {
    let c = Cluster::new("forbidden");
    let o = c.run(&["--plan", "w-2", ORPHAN], &[("STUB_FORBIDDEN", "1")]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(text(&o).contains("CANNOT ANSWER"), "{}", text(&o));
    assert!(!String::from_utf8_lossy(&o.stdout).contains("plan: "));
}

// ------------------------------------------------------------------ write

#[test]
fn the_write_deletes_only_the_signed_orphan_and_reads_it_back() {
    let c = Cluster::new("write");
    let (_, hash) = c.plan();
    let o = c.run(&["w-2", ORPHAN, &hash], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let deletes = c.deletes();
    assert_eq!(deletes.len(), 1, "one delete: {}", c.argv());
    assert!(
        deletes[0].contains(&format!(
            "delete --raw /apis/longhorn.io/v1beta2/namespaces/longhorn-system/orphans/{ORPHAN} -f -"
        )),
        "{deletes:?}"
    );
    assert!(
        !c.orphan_present(),
        "the stub deleted it only on matching preconditions"
    );
    let effects = effect_lines(&out);
    assert_eq!(effects.len(), 1, "one effect line: {out}");
    assert!(effects[0].contains(VOL), "{effects:?}");
    assert!(
        out.contains("177271799808 bytes before the delete"),
        "{out}"
    );

    // At most once: the same approval again finds nothing to remove.
    let o = c.run(&["w-2", ORPHAN, &hash], &[]);
    let again = text(&o);
    assert_eq!(o.status.code(), Some(78), "{again}");
    assert!(again.contains("records no orphan"), "{again}");
    assert_eq!(c.deletes().len(), 1, "no second delete: {}", c.argv());
}

#[test]
fn the_write_refuses_a_hash_that_is_not_todays_plan() {
    let c = Cluster::new("stale-hash");
    let (_, hash) = c.plan();
    c.bend("replicas.json", |r| {
        r[1]["spec"]["dataDirectoryName"] = json!(format!("{VOL}-dddddddd"))
    });
    let out = c.refused(&["w-2", ORPHAN, &hash]);
    assert!(out.contains("not the approved plan"), "{out}");
    assert!(c.orphan_present());
}

/// The delete is bound to the object the write's own read judged: a
/// resourceVersion that moved under it is refused by the server, and
/// that is a failure naming that nothing was deleted, never an effect.
#[test]
fn a_delete_whose_precondition_the_server_refuses_is_not_an_effect() {
    let c = Cluster::new("rv-moved");
    let (_, hash) = c.plan();
    let o = c.run(&["w-2", ORPHAN, &hash], &[("STUB_RV_MOVED", "1")]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(out.contains("is NOT deleted"), "{out}");
    // Review 9acafd9b F4: the recovery it names is one the verb accepts.
    assert!(
        out.contains(&format!("plan-a-longhorn-orphan-removal w-2 {ORPHAN}")),
        "{out}"
    );
    assert!(effect_lines(&out).is_empty(), "{out}");
    assert!(c.orphan_present());
}

fn read_back_fails(mode: &str, says: &str) {
    let c = Cluster::new(&format!("readback-{mode}"));
    let (_, hash) = c.plan();
    let o = c.run(&["w-2", ORPHAN, &hash], &[("STUB_ORPHAN", mode)]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{mode}: {out}");
    assert!(out.contains(says), "{mode} names {says:?}: {out}");
    assert!(effect_lines(&out).is_empty(), "{mode}: {out}");
}

#[test]
fn a_finalizer_that_never_runs_is_not_an_effect() {
    read_back_fails("stays", "has not finished");
}

#[test]
fn a_directory_recorded_again_is_not_an_effect() {
    read_back_fails("again", "NOT proven removed");
}

#[test]
fn a_volume_that_degrades_after_the_delete_is_not_an_effect() {
    read_back_fails("degraded", "not attached healthy");
}

// ------------------------------------------------------------------ verbs

#[test]
fn the_verb_files_bound_what_a_packet_can_ask() {
    let w = verb("remove-longhorn-orphan");
    let p = verb("plan-a-longhorn-orphan-removal");
    assert_eq!(w["requires_approval"], true);
    assert_eq!(w["plan_verb"], "plan-a-longhorn-orphan-removal");
    assert_eq!(w["approvers"], json!(["emp-david"]));
    assert_ne!(p["requires_approval"], true, "the plan is read-only");
    assert_eq!(w["argv"], json!([SCRIPT, "{1}", "{2}", "{3}"]));
    assert_eq!(p["argv"], json!([SCRIPT, "--plan", "{1}", "{2}"]));
    assert_eq!(w["params"][0]["name"], "node");
    assert_eq!(w["params"][0], p["params"][0], "one node pattern");
    assert_eq!(w["params"][1], p["params"][1], "one orphan pattern");
    assert_eq!(w["params"][1]["pattern"], "^orphan-[0-9a-f]{64}$");
    assert!(
        w["about"].as_str().unwrap_or_default().contains("MUTATING")
            && p["about"]
                .as_str()
                .unwrap_or_default()
                .starts_with("READ-ONLY"),
        "each says what it is"
    );
}
