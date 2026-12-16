//! The two ops verbs that set the tags of ONE Longhorn node (backlog
//! e4fdfd80, slice 1): the read-only `plan-a-longhorn-node-tags`
//! (`infra/forge/tag-longhorn-node.sh --plan`) and the passkey-approved
//! `set-longhorn-node-tags`.
//!
//! WHY. Plan A step 4 (a4f981e4, approved by David 2026-12-07T14:50Z)
//! pins the system of record's volume to w-3 with a nodeSelector, and a
//! nodeSelector names tags every admitted node carries. Measured on
//! origin/main 3b3c7e09a1 (2026-12-07, triage run aeb033a5): node tags
//! come only from the Talos annotation node.longhorn.io/default-node-tags
//! (w-1, w-2, w-4 carry dev-build; w-3 none), read-longhorn-node-tags
//! only reads, and set-longhorn-disk-tags writes DISK tags. No door set
//! a Longhorn node's spec.tags.
//!
//! THE BOUND each test below pins: the node is a registry talos-worker
//! the cluster agrees on; the tags are one of a fixed set of spellings;
//! Longhorn reads the node Ready and Schedulable; the tags differ from
//! the node's now; no tag the node's Talos annotation declares is
//! dropped; and no replica on the node belongs to a volume whose
//! nodeSelector the new tags would no longer hold (or, for a volume with
//! none, that Longhorn's allow-empty-node-selector-volume, read and never
//! assumed, keeps admitting). The write is one compare-and-set patch, and
//! its effect is read back.
//!
//! HOW THIS IS MEASURED. The script runs for real. `sudo` is stubbed on
//! PATH as a small cluster behind the kubectl door, and the estate
//! registry is served from a file. Nothing here reaches a cluster.

use boss_testing::{repo_root, scratch_dir, write_exec, write_file};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Output};

const SCRIPT: &str = "infra/forge/tag-longhorn-node.sh";
const EMPTY_SEL: &str = "setting-allow-empty-node-selector-volume";

/// The stand-in behind the kubectl door. State under $STUB_STATE:
/// `ip-<node>` its InternalIP, `cp-<node>` a control-plane label,
/// `ann-<node>` the value of its node.longhorn.io/default-node-tags
/// annotation, `lh-<node>.json` the Longhorn node, `replicas.json` and
/// `volumes.json` the items of those lists, and `setting-<name>` a
/// settings.longhorn.io value (absent is NotFound). A patch of
/// nodes.longhorn.io applies the JSON patch's `test` of /spec and its one
/// `replace` (or `add`) of /spec/tags. STUB_NODE bends ONE fact of what
/// Longhorn then holds: `wrongtags`, `otherchanged` (another spec field
/// moved with it) or `notready`. STUB_FORBIDDEN=1 answers every
/// longhorn.io read as RBAC does; STUB_PATCH_FAIL=1 refuses the patch.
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
    esac
    shift
done
[ "$tool" = kubectl ] || { echo "stub: unexpected call: $*" >&2; exit 2; }
case "$1 $2" in
"get node")
    n="$3"
    [ -f "$S/ip-$n" ] || { echo "Error from server (NotFound): nodes \"$n\" not found" >&2; exit 1; }
    ann='{}'
    [ -f "$S/ann-$n" ] && ann=$(jq -n --arg v "$(cat "$S/ann-$n")" '{"node.longhorn.io/default-node-tags": $v}')
    labels='{"kubernetes.io/hostname":"'"$n"'"}'
    [ -f "$S/cp-$n" ] && labels='{"kubernetes.io/hostname":"'"$n"'","node-role.kubernetes.io/control-plane":""}'
    jq -n -c --arg n "$n" --arg ip "$(cat "$S/ip-$n")" --argjson ann "$ann" --argjson labels "$labels" \
        '{kind: "Node", metadata: {name: $n, uid: "uid-\($n)", labels: $labels, annotations: $ann}, spec: {},
          status: {addresses: [{type: "InternalIP", address: $ip}], conditions: [{type: "Ready", status: "True"}]}}'
    exit 0 ;;
"get nodes.longhorn.io"|"get replicas.longhorn.io"|"get volumes.longhorn.io"|"get settings.longhorn.io")
    if [ -n "${STUB_FORBIDDEN:-}" ]; then
        echo "Error from server (Forbidden): $2 is forbidden" >&2
        exit 1
    fi
    case "$2" in
    settings.longhorn.io)
        f="$S/setting-$3"
        [ -f "$f" ] || { echo "Error from server (NotFound): settings.longhorn.io \"$3\" not found" >&2; exit 1; }
        printf '{"apiVersion":"longhorn.io/v1beta2","kind":"Setting","metadata":{"name":"%s","namespace":"longhorn-system"},"value":"%s"}\n' "$3" "$(cat "$f")" ;;
    nodes.longhorn.io)
        f="$S/lh-$3.json"
        [ -f "$f" ] || { echo "Error from server (NotFound): nodes.longhorn.io \"$3\" not found" >&2; exit 1; }
        cat "$f" ;;
    replicas.longhorn.io)
        printf '{"apiVersion":"longhorn.io/v1beta2","kind":"List","items":%s}\n' "$(cat "$S/replicas.json" 2>/dev/null || echo '[]')" ;;
    volumes.longhorn.io)
        printf '{"apiVersion":"longhorn.io/v1beta2","kind":"List","items":%s}\n' "$(cat "$S/volumes.json" 2>/dev/null || echo '[]')" ;;
    esac
    exit 0 ;;
"patch nodes.longhorn.io")
    n="$3"; f="$S/lh-$n.json"; p=""
    while [ $# -gt 0 ]; do [ "$1" = -p ] && p="$2"; shift; done
    [ -z "${STUB_PATCH_FAIL:-}" ] || { echo "Error from server: admission webhook \"validator.longhorn.io\" denied the request" >&2; exit 1; }
    [ "$(printf '%s' "$p" | jq 'length')" = 2 ] || { echo "stub: a patch of two operations is expected: $p" >&2; exit 2; }
    want=$(printf '%s' "$p" | jq -c '.[0] | select(.op == "test" and .path == "/spec") | .value')
    [ -n "$want" ] && jq -e --argjson w "$want" '.spec == $w' "$f" > /dev/null \
        || { echo "The request is invalid: the test operation failed" >&2; exit 1; }
    op=$(printf '%s' "$p" | jq -r '.[1].op')
    path=$(printf '%s' "$p" | jq -r '.[1].path')
    val=$(printf '%s' "$p" | jq -c '.[1].value')
    [ "$path" = /spec/tags ] || { echo "stub: not the tags path: $path" >&2; exit 2; }
    case "$op" in
    replace) jq -e '.spec | has("tags")' "$f" > /dev/null \
                 || { echo "The request is invalid: replace of a missing member" >&2; exit 1; } ;;
    add) ;;
    *) echo "stub: unexpected op $op" >&2; exit 2 ;;
    esac
    jq --argjson v "$val" --arg mode "${STUB_NODE:-}" '
        .spec.tags = $v
        | if $mode == "wrongtags" then .spec.tags = ["scratch"] else . end
        | if $mode == "otherchanged" then .spec.allowScheduling = false else . end
        | if $mode == "notready"
          then .status.conditions = [{type: "Ready", status: "False", reason: "ManagerPodDown"},
                                     {type: "Schedulable", status: "True"}]
          else . end' "$f" > "$f.new" && mv "$f.new" "$f"
    echo "node.longhorn.io/$n patched"; exit 0 ;;
esac
echo "stub: unexpected kubectl call: $*" >&2
exit 2
"#;

struct Cluster {
    dir: PathBuf,
}

fn needs_tools() {
    for tool in ["jq", "sha256sum"] {
        let ok = Command::new(tool)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
        assert!(
            ok,
            "tag_longhorn_node_sh: no {tool} on this box — the gate image has it, and a \
             trust-boundary test that cannot run must fail, never pass by returning early"
        );
    }
}

fn registry_row(id: &str, address: &str, role: &str) -> Value {
    json!({
        "id": id, "label": id, "address": address, "role": role, "roles": [],
        "cpu": 4, "memory_gb": 15, "disk_gb": 100, "notes": null, "retired": false
    })
}

fn lh_node(name: &str, tags: Value) -> Value {
    json!({
        "apiVersion": "longhorn.io/v1beta2", "kind": "Node",
        "metadata": {"name": name, "namespace": "longhorn-system"},
        "spec": {"allowScheduling": true, "evictionRequested": false, "tags": tags,
                 "disks": {"default-disk-0814": {"allowScheduling": true, "path": "/var/lib/longhorn",
                                                 "storageReserved": 0, "tags": []}}},
        "status": {"conditions": [{"type": "Ready", "status": "True"},
                                  {"type": "Schedulable", "status": "True"}]}
    })
}

fn replica(name: &str, volume: &str, node: &str) -> Value {
    json!({"metadata": {"name": name, "namespace": "longhorn-system"},
           "spec": {"volumeName": volume, "nodeID": node, "diskID": "uuid", "diskPath": "/var/lib/longhorn"}})
}

fn volume(name: &str, node_selector: Value) -> Value {
    json!({"metadata": {"name": name, "namespace": "longhorn-system"},
           "spec": {"numberOfReplicas": 2, "nodeSelector": node_selector}})
}

impl Cluster {
    fn new(name: &str) -> Self {
        needs_tools();
        let dir = scratch_dir(&format!("tag-longhorn-node-{name}"));
        std::fs::create_dir_all(dir.join("bin")).expect("bin");
        std::fs::create_dir_all(dir.join("state")).expect("state");
        write_exec(&dir.join("bin/sudo"), STUB);
        let c = Cluster { dir };
        write_file(
            &c.dir.join("nodes.json"),
            &json!({"data": [
                registry_row("cp-1", "10.20.0.11", "talos-control-plane"),
                registry_row("w-1", "10.20.0.14", "talos-worker"),
                registry_row("w-3", "10.20.0.17", "talos-worker"),
            ]})
            .to_string(),
        );
        c.state("ip-cp-1", "10.20.0.11");
        c.state("cp-cp-1", "");
        c.state("ip-w-1", "10.20.0.14");
        c.state("ip-w-3", "10.20.0.17");
        c.state("ann-w-1", r#"["dev-build"]"#);
        c.lh("w-3", lh_node("w-3", json!([])));
        c.lh("w-1", lh_node("w-1", json!(["dev-build"])));
        c.state(EMPTY_SEL, "true");
        c
    }

    fn state(&self, file: &str, body: &str) {
        write_file(&self.dir.join("state").join(file), body);
    }

    fn lh(&self, node: &str, v: Value) {
        self.state(&format!("lh-{node}.json"), &v.to_string());
    }

    fn lh_now(&self, node: &str) -> Value {
        let p = self.dir.join("state").join(format!("lh-{node}.json"));
        serde_json::from_str(&std::fs::read_to_string(p).expect("longhorn node")).expect("json")
    }

    fn items(&self, file: &str, items: Value) {
        self.state(file, &items.to_string());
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
            .env("BOSS_LONGHORN_NODE_WAIT_S", "2")
            .env("BOSS_LONGHORN_NODE_POLL_S", "1")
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

    fn patches(&self) -> Vec<String> {
        self.argv()
            .lines()
            .filter(|l| l.contains("kubectl --kubeconfig=/kc patch "))
            .map(str::to_string)
            .collect()
    }

    fn plan(&self, node: &str, tags: &str) -> (String, String) {
        let o = self.run(&["--plan", node, tags], &[]);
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

    /// A refusal: exit 78, no patch, no plan on stdout, and what it said.
    fn refused(&self, args: &[&str]) -> String {
        let o = self.run(args, &[]);
        let out = text(&o);
        assert_eq!(o.status.code(), Some(78), "{args:?} is refused: {out}");
        assert!(
            self.patches().is_empty(),
            "a refusal patches nothing: {}",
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
    let re = verb("set-longhorn-node-tags")["effect"]
        .as_str()
        .expect("set-longhorn-node-tags declares an `effect`")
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
fn the_plan_renders_w3_tagged_durable_and_patches_nothing() {
    let c = Cluster::new("plan");
    let (plan, hash) = c.plan("w-3", "durable");
    for want in [
        "plan: set-longhorn-node-tags",
        "node: w-3",
        "address: 10.20.0.17",
        "estate role: talos-worker",
        "kubernetes node uid: uid-w-3",
        "tags now: []",
        "tags after: [durable]",
        "talos declares: []",
        "longhorn setting allow-empty-node-selector-volume: true",
        "kubectl patch nodes.longhorn.io w-3 -n longhorn-system --type=json",
    ] {
        assert!(plan.contains(want), "the plan says {want:?}:\n{plan}");
    }
    assert_eq!(hash.len(), 64, "{hash}");
    assert!(
        c.patches().is_empty(),
        "the plan patches nothing: {}",
        c.argv()
    );
    assert!(effect_lines(&plan).is_empty(), "{plan}");
    let (again, hash2) = c.plan("w-3", "durable");
    assert_eq!((&plan, &hash), (&again, &hash2), "deterministic");
    assert_ne!(
        c.plan("w-3", "dev-build,durable").1,
        hash,
        "other tags, another plan"
    );
}

#[test]
fn what_the_bound_does_not_admit_is_refused_before_any_door() {
    let c = Cluster::new("bounds");
    for args in [
        vec!["--plan", "w-3"],
        vec!["--plan", "w-3", "durable", "extra"],
        vec!["--plan", "W-3", "durable"],
        vec!["--plan", "-w", "durable"],
        vec!["--plan", "w-3", ""],
        vec!["--plan", "w-3", "postgres"],
        vec!["--plan", "w-3", "durable,dev-build"],
        vec!["--plan", "w-3", "durable,durable"],
        vec!["--plan", "w-3", "Durable"],
        // The write without a signed hash: the plan stops for the passkey.
        vec!["w-3", "durable"],
        vec!["w-3", "durable", "not-a-hash"],
    ] {
        c.refused(&args);
    }
    assert!(c.argv().is_empty(), "no door opened: {}", c.argv());
    let out = c.refused(&["--plan", "cp-1", "durable"]);
    assert!(out.contains("talos-worker"), "{out}");
    assert!(c.argv().is_empty(), "no door opened: {}", c.argv());
}

#[test]
fn a_node_longhorn_does_not_read_ready_and_schedulable_is_refused() {
    let c = Cluster::new("not-ready");
    let mut v = lh_node("w-3", json!([]));
    v["status"]["conditions"][1]["status"] = json!("False");
    c.lh("w-3", v);
    let out = c.refused(&["--plan", "w-3", "durable"]);
    assert!(out.contains("Schedulable"), "{out}");
    let mut v = lh_node("w-3", json!([]));
    v["status"]["conditions"][0]["status"] = json!("False");
    c.lh("w-3", v);
    let out = c.refused(&["--plan", "w-3", "durable"]);
    assert!(out.contains("Ready"), "{out}");
}

#[test]
fn tags_the_node_already_carries_are_refused() {
    let c = Cluster::new("same");
    c.lh("w-3", lh_node("w-3", json!(["durable"])));
    let out = c.refused(&["--plan", "w-3", "durable"]);
    assert!(out.contains("already"), "{out}");
    let (plan, _) = c.plan("w-3", "none");
    assert!(plan.contains("tags after: []"), "{plan}");
}

#[test]
fn a_tag_the_nodes_talos_annotation_declares_is_not_dropped() {
    let c = Cluster::new("talos");
    let out = c.refused(&["--plan", "w-1", "durable"]);
    assert!(
        out.contains("dev-build") && out.contains("default-node-tags"),
        "{out}"
    );
    let (plan, _) = c.plan("w-1", "dev-build,durable");
    assert!(plan.contains("talos declares: [dev-build]"), "{plan}");
    assert!(plan.contains("tags after: [dev-build, durable]"), "{plan}");
}

#[test]
fn a_replica_whose_volume_would_no_longer_select_the_node_is_refused() {
    let c = Cluster::new("stranded");
    c.lh("w-3", lh_node("w-3", json!(["durable"])));
    c.items(
        "volumes.json",
        json!([volume("pvc-pgdata", json!(["durable"]))]),
    );
    c.items(
        "replicas.json",
        json!([replica("pvc-pgdata-r-d1d689a5", "pvc-pgdata", "w-3")]),
    );
    let out = c.refused(&["--plan", "w-3", "none"]);
    assert!(
        out.contains("pvc-pgdata-r-d1d689a5") && out.contains("strand"),
        "{out}"
    );
    // A replica naming a volume the list does not hold cannot be judged.
    c.items(
        "replicas.json",
        json!([replica("pvc-gone-r-1", "pvc-gone", "w-3")]),
    );
    let o = c.run(&["--plan", "w-3", "none"], &[]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(text(&o).contains("CANNOT ANSWER"), "{}", text(&o));
}

#[test]
fn an_unselected_replica_strands_only_when_longhorn_says_so() {
    let c = Cluster::new("empty-sel");
    c.items("volumes.json", json!([volume("pvc-pgdata", json!([]))]));
    c.items(
        "replicas.json",
        json!([replica("pvc-pgdata-r-d1d689a5", "pvc-pgdata", "w-3")]),
    );
    // Read true (the live value 2026-12-07): a volume with no
    // nodeSelector places on a tagged node, so nothing strands.
    let (plan, true_hash) = c.plan("w-3", "durable");
    assert!(
        plan.contains("volume pvc-pgdata: nodeSelector []"),
        "{plan}"
    );
    // Read false: it places only on untagged nodes, so tagging strands it.
    c.state(EMPTY_SEL, "false");
    let out = c.refused(&["--plan", "w-3", "durable"]);
    assert!(out.contains("allow-empty-node-selector-volume"), "{out}");
    // The approved plan bound the value it read.
    let out = c.refused(&["w-3", "durable", &true_hash]);
    assert!(out.contains("allow-empty-node-selector-volume"), "{out}");
    // Unread, never assumed.
    std::fs::remove_file(c.dir.join("state").join(EMPTY_SEL)).unwrap();
    let out = c.refused(&["--plan", "w-3", "durable"]);
    assert!(out.contains("allow-empty-node-selector-volume"), "{out}");
}

#[test]
fn a_read_that_could_not_look_cannot_answer() {
    let c = Cluster::new("dark");
    let o = c.run(&["--plan", "w-3", "durable"], &[("STUB_FORBIDDEN", "1")]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(out.contains("CANNOT ANSWER"), "{out}");
    assert!(!out.contains("plan-sha256"), "{out}");
}

// ------------------------------------------------------------------ write

#[test]
fn the_write_runs_only_the_signed_plan_and_reads_the_tags_back() {
    let c = Cluster::new("write");
    let before = c.lh_now("w-3")["spec"].clone();
    let (plan, hash) = c.plan("w-3", "durable");
    let o = c.run(&["w-3", "durable", &hash], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains(&plan),
        "the approved plan is printed first: {out}"
    );
    let patches = c.patches();
    assert_eq!(patches.len(), 1, "one patch: {patches:?}");
    assert!(
        patches[0].contains(r#""path":"/spec""#),
        "a compare-and-set: {}",
        patches[0]
    );
    let now = c.lh_now("w-3");
    assert_eq!(now["spec"]["tags"], json!(["durable"]));
    let mut was = before.clone();
    was["tags"] = json!(["durable"]);
    assert_eq!(now["spec"], was, "nothing else written");
    let hits = effect_lines(&out);
    assert_eq!(hits.len(), 1, "one effect line: {out}");
    assert!(
        hits[0].contains("w-3") && hits[0].contains("durable"),
        "{hits:?}"
    );
}

#[test]
fn a_node_with_no_tags_key_is_given_one() {
    let c = Cluster::new("no-key");
    let mut v = lh_node("w-3", json!([]));
    v["spec"].as_object_mut().unwrap().remove("tags");
    c.lh("w-3", v);
    let (_, hash) = c.plan("w-3", "durable");
    let o = c.run(&["w-3", "durable", &hash], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert_eq!(c.lh_now("w-3")["spec"]["tags"], json!(["durable"]));
    assert_eq!(effect_lines(&out).len(), 1, "{out}");
}

#[test]
fn the_write_refuses_a_hash_that_is_not_todays_plan_and_a_second_run() {
    let c = Cluster::new("drift");
    let (_, hash) = c.plan("w-3", "durable");
    let mut v = lh_node("w-3", json!([]));
    v["spec"]["evictionRequested"] = json!(true);
    c.lh("w-3", v);
    let out = c.refused(&["w-3", "durable", &hash]);
    assert!(
        out.contains(&hash) && out.contains("not the approved plan"),
        "{out}"
    );
    c.lh("w-3", lh_node("w-3", json!([])));
    let o = c.run(&["w-3", "durable", &hash], &[]);
    assert!(o.status.success(), "{}", text(&o));
    let o = c.run(&["w-3", "durable", &hash], &[]);
    assert_eq!(o.status.code(), Some(78), "spent: {}", text(&o));
}

#[test]
fn a_patch_longhorn_refuses_is_not_an_effect() {
    let c = Cluster::new("patch-refused");
    let (_, hash) = c.plan("w-3", "durable");
    let o = c.run(&["w-3", "durable", &hash], &[("STUB_PATCH_FAIL", "1")]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(effect_lines(&out).is_empty(), "{out}");
    assert_eq!(c.lh_now("w-3")["spec"]["tags"], json!([]));
}

fn read_back_refuses(mode: &str, says: &str) {
    let c = Cluster::new(&format!("readback-{mode}"));
    let (_, hash) = c.plan("w-3", "durable");
    let o = c.run(&["w-3", "durable", &hash], &[("STUB_NODE", mode)]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{mode}: {out}");
    assert!(
        out.contains("NOT proven") && out.contains(says),
        "{mode}: {out}"
    );
    assert!(effect_lines(&out).is_empty(), "{mode}: {out}");
}

#[test]
fn tags_that_are_not_the_planned_ones_are_not_an_effect() {
    read_back_refuses("wrongtags", "spec.tags reads [scratch]");
}

#[test]
fn another_spec_field_that_changed_is_not_an_effect() {
    read_back_refuses("otherchanged", "another field");
}

#[test]
fn a_node_longhorn_no_longer_reads_ready_is_not_an_effect() {
    read_back_refuses("notready", "Ready=False");
}

// ------------------------------------------------------------------ verbs

#[test]
fn the_verb_files_bound_what_a_packet_can_ask() {
    let w = verb("set-longhorn-node-tags");
    let p = verb("plan-a-longhorn-node-tags");
    assert_eq!(
        p["argv"],
        json!(["infra/forge/tag-longhorn-node.sh", "--plan", "{1}", "{2}"])
    );
    assert_eq!(
        w["argv"],
        json!(["infra/forge/tag-longhorn-node.sh", "{1}", "{2}", "{3}"])
    );
    assert_ne!(p["requires_approval"], true, "the plan is read-only");
    assert!(
        w["about"]
            .as_str()
            .unwrap_or_default()
            .starts_with("MUTATING"),
        "{w}"
    );
    assert_eq!(
        w["requires_approval"], true,
        "the write stops for the passkey"
    );
    assert_eq!(w["plan_verb"], "plan-a-longhorn-node-tags");
    assert_eq!(w["approvers"], json!(["emp-david"]));
    assert_eq!(w["hosts"], json!(["forge"]));
    assert_eq!(
        p["params"],
        Value::Array(w["params"].as_array().unwrap()[..2].to_vec())
    );
    assert_eq!(w["params"][2]["name"], "plan_sha256");
}
