//! `node-converge` and its plan `plan-a-node-converge`
//! (`infra/forge/node-converge.sh`, backlog 9d56c616): the ONE bounded
//! Talos act design 1bc4b4ed decided — a node's declared patch
//! (`infra/cluster/talos/patches/<node>.yaml`, read out of git at a
//! named commit) applied through `talosctl patch machineconfig
//! --mode=no-reboot`, after a `--dry-run` whose diff and sha256 a
//! passkey signed.
//!
//! WHY. On 2026-09-30 David ran `talosctl patch` by hand for w-1's second
//! NVMe (disk car 52ea56ac) and asked why the agent could not: there was
//! no door. This is the door, and every refusal below is a property the
//! trust boundary depends on — a free path or patch is impossible (the
//! file comes from git at a commit on the converged history, and must be
//! the declaration HEAD carries), a reboot is refused, a declaration the
//! read-back cannot read is refused, a patch that would append a second
//! copy of a live entry is refused, the act refuses a plan that moved,
//! and a credential in Talos's diff is never rendered.
//!
//! THE EFFECT IS READ BACK: after the apply, the live machine config is
//! piped through `infra/cluster/talos/check-declared.sh` until every
//! declared entry reads MATCH, and only then is the verb's `effect` line
//! printed — judged here with the runner's own engine (jq `test`).
//!
//! HOW THIS IS MEASURED. The script runs for real against a git fixture
//! (`BOSS_NODE_CONVERGE_TREE`), with `sudo` stubbed on PATH as a small
//! stateful node behind both doors and the estate registry served from a
//! file. Nothing here reaches a cluster.

use boss_testing::{repo_root, scratch_dir, write_exec, write_file};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;

const SCRIPT: &str = "infra/forge/node-converge.sh";

#[test]
fn saved_install_disk_observation_refuses_an_unproved_match() {
    let result = Command::new("python3")
        .arg(repo_root().join("infra/forge/tests/install-disk-observation-test.py"))
        .output()
        .expect("the install disk observation fixture runs");
    assert!(
        result.status.success(),
        "install disk observation fixture: {}",
        text(&result)
    );
}

/// The stand-in behind both doors. State under $STUB_STATE: `ip-<node>`
/// its InternalIP, `cp-<node>` a control-plane label, `mc-<ip>.yaml` the
/// live machine config `get machineconfig` answers, `dry1-<ip>` /
/// `dry2-<ip>` what a dry run with one / two `--patch` flags prints
/// (two falls back to one: an idempotent patch), `after-<ip>.yaml` the
/// config an apply makes live, `dry-after-<ip>` the dry run once applied.
/// `for-<ip>-<name>.patch` names one exact patch: its dry run prints
/// `for-<ip>-<name>.dry<n>`, or, when `for-<ip>-<name>.refuse` exists,
/// Talos REFUSES it saying that file (as w-1's whole declaration was
/// refused live, ops-request fa6fd412). Every dry run's patch is appended
/// to `dry-patches`, each followed by a `=====` line.
/// Every `--patch=` value lands in `patch-arg`; an apply touches
/// `applied-<ip>`. `ready-<node>` sets the Node's Ready status (default
/// True), `renew-<node>` freezes its kubelet lease's renewTime (default:
/// now). Switches: STUB_NEEDS_REBOOT=1 (Talos refuses the change in
/// no-reboot mode), STUB_APPLY_NOOP=1 (the apply answers and changes
/// nothing), STUB_APPLY_FAIL=<words> (the apply, not a dry run, fails
/// saying them). STAGED (backlog 61934727): `get machineconfig
/// persistent` answers `persist-<ip>.yaml`; else, with `persist-same-<ip>`,
/// the running config under that id (a node something was applied to
/// since it booted); else Talos's NotFound, as w-4 answered it with
/// nothing stored since its boot (ops-request 200c89b8, backlog
/// e956d303). STUB_PERSIST_ERROR=<words> makes that read fail saying
/// them instead; a `--mode=staged` dry run of a `for-` patch prints its
/// `.staged<n>`; a staged apply writes `after-<ip>.yaml` as the stored
/// config only (touching `staged-<ip>`), and STUB_STAGED_LIVE=1 makes it
/// move the running config too.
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
if [ "$tool" = kubectl ]; then
    if [ "$1 $2" = "get node" ]; then
        n="$3"
        [ -f "$S/ip-$n" ] || { echo "Error from server (NotFound): nodes \"$n\" not found" >&2; exit 1; }
        labels='"kubernetes.io/hostname":"'"$n"'"'
        [ -f "$S/cp-$n" ] && labels="$labels"',"node-role.kubernetes.io/control-plane":""'
        ready=True
        [ -f "$S/ready-$n" ] && ready=$(cat "$S/ready-$n")
        # STUB_READY_AFTER_APPLY_READS=<k>: after an apply, the Node reads
        # Ready for its first k reads and NotReady after (a runtime that
        # goes bad a status update after the kubelet came back).
        if [ -n "${STUB_READY_AFTER_APPLY_READS:-}" ] && [ -f "$S/applied-$(cat "$S/ip-$n")" ]; then
            c=$(cat "$S/postreads-$n" 2>/dev/null || echo 0)
            c=$((c + 1))
            echo "$c" > "$S/postreads-$n"
            [ "$c" -gt "$STUB_READY_AFTER_APPLY_READS" ] && ready=False
        fi
        printf '{"kind":"Node","metadata":{"name":"%s","uid":"uid-%s","labels":{%s}},"spec":{},"status":{"addresses":[{"type":"InternalIP","address":"%s"}],"conditions":[{"type":"Ready","status":"%s"}]}}\n' "$n" "$n" "$labels" "$(cat "$S/ip-$n")" "$ready"
        exit 0
    fi
    if [ "$1 $2" = "get lease" ]; then
        # The kubelet's lease: renewed now, unless the test froze it.
        renew=$(date -u +%Y-%m-%dT%H:%M:%S.000000Z)
        [ -f "$S/renew-$3" ] && renew=$(cat "$S/renew-$3")
        printf '{"kind":"Lease","metadata":{"name":"%s","namespace":"kube-node-lease"},"spec":{"holderIdentity":"%s","renewTime":"%s"}}\n' "$3" "$3" "$renew"
        exit 0
    fi
    echo "stub: unexpected kubectl call: $*" >&2
    exit 2
fi
if [ "$tool" = talosctl ]; then
    [ "$1" = -n ] || { echo "stub: talosctl without -n: $*" >&2; exit 2; }
    ip="$2"; shift 2
    case "$1 $2" in
    "get machineconfig")
        shift 2
        id=""
        case "$1" in -o) ;; *) id="$1"; shift ;; esac
        [ "$1 $2" = "-o yaml" ] || { echo "stub: get machineconfig without -o yaml" >&2; exit 2; }
        case "$id" in
        "" | v1alpha1) cat "$S/mc-$ip.yaml" ;;
        # The config stored for the next boot: what a staged apply wrote;
        # the running config's, under its own id, when something was
        # applied since boot; else none at all — Talos creates the
        # resource only when it stores a config (backlog e956d303).
        persistent)
            if [ -n "${STUB_PERSIST_ERROR:-}" ]; then echo "$STUB_PERSIST_ERROR" >&2; exit 1
            elif [ -f "$S/persist-$ip.yaml" ]; then cat "$S/persist-$ip.yaml"
            elif [ -f "$S/persist-same-$ip" ]; then sed 's/^    id: v1alpha1$/    id: persistent/' "$S/mc-$ip.yaml"
            else echo "error getting resource: rpc error: code = NotFound desc = resource MachineConfigs.config.talos.dev(config/persistent@undefined) doesn't exist" >&2; exit 1; fi ;;
        *) echo "stub: get machineconfig $id" >&2; exit 2 ;;
        esac
        exit 0 ;;
    "get systemdisk"|"get disks")
        [ "$#:$3:$4" = "4:-o:json" ] || { echo "stub: expected full JSON observation" >&2; exit 2; }
        cat "$S/$2-$ip.json"
        exit $? ;;
    "patch machineconfig")
        shift 2
        mode=""; dry=""; n=0; patch=""
        for a in "$@"; do
            case "$a" in
            --mode=*) mode="${a#--mode=}" ;;
            --dry-run) dry=1 ;;
            --patch=*) n=$((n + 1)); patch="${a#--patch=}"; printf '%s' "$patch" > "$S/patch-arg" ;;
            *) echo "stub: unexpected patch argument: $a" >&2; exit 2 ;;
            esac
        done
        case "$mode" in
        no-reboot | staged) ;;
        *) echo "stub: a patch in neither --mode=no-reboot nor --mode=staged" >&2; exit 2 ;;
        esac
        if [ -n "${STUB_NEEDS_REBOOT:-}" ] && [ "$mode" = no-reboot ]; then
            echo "error applying new configuration: rpc error: code = InvalidArgument desc = apply configuration without a reboot is not possible: this change requires a reboot" >&2
            exit 1
        fi
        if [ -n "$dry" ]; then
            printf '%s\n=====\n' "$patch" >> "$S/dry-patches"
            f="$S/dry$n-$ip"
            [ -f "$f" ] || f="$S/dry1-$ip"
            # A dry run of ONE particular patch (the narrowed one):
            # for-<ip>-<name>.patch holds its exact text, and
            # for-<ip>-<name>.dry<n> what Talos prints for it.
            for p in "$S"/for-"$ip"-*.patch; do
                [ -f "$p" ] || continue
                printf '%s' "$patch" | cmp -s - "$p" || continue
                # In staged mode Talos does not ask whether the change
                # applies live: for-<ip>-<name>.staged<n> is its answer.
                if [ "$mode" = staged ]; then
                    f="${p%.patch}.staged$n"
                    [ -f "$f" ] || f="${p%.patch}.staged1"
                    continue
                fi
                if [ -f "${p%.patch}.refuse" ]; then
                    cat "${p%.patch}.refuse" >&2
                    exit 1
                fi
                f="${p%.patch}.dry$n"
                [ -f "$f" ] || f="${p%.patch}.dry1"
            done
            cat "$f" >&2
            exit 0
        fi
        if [ -n "${STUB_APPLY_FAIL:-}" ]; then
            echo "$STUB_APPLY_FAIL" >&2
            exit 1
        fi
        touch "$S/applied-$ip"
        if [ "$mode" = staged ]; then
            # A staged apply writes the config stored for the next boot
            # and leaves the running one alone — unless STUB_STAGED_LIVE
            # says the running config moved too.
            touch "$S/staged-$ip"
            if [ -z "${STUB_APPLY_NOOP:-}" ]; then
                sed 's/^    id: v1alpha1$/    id: persistent/' "$S/after-$ip.yaml" > "$S/persist-$ip.yaml"
                [ -n "${STUB_STAGED_LIVE:-}" ] && cp "$S/after-$ip.yaml" "$S/mc-$ip.yaml"
            fi
            printf 'patched MachineConfigs.config.talos.dev/v1alpha1 at the node %s\n' "$ip"
            echo "Staged configuration to be applied after the next reboot" >&2
            exit 0
        fi
        if [ -z "${STUB_APPLY_NOOP:-}" ]; then
            cp "$S/after-$ip.yaml" "$S/mc-$ip.yaml"
            [ -f "$S/dry-after-$ip" ] && cp "$S/dry-after-$ip" "$S/dry1-$ip" && rm -f "$S/dry2-$ip"
        fi
        printf 'patched MachineConfigs.config.talos.dev/v1alpha1 at the node %s\n' "$ip"
        echo "Applied configuration without a reboot" >&2
        exit 0 ;;
    esac
fi
echo "stub: unexpected call: $*" >&2
exit 2
"#;

/// w-1's test declaration: two kubelet image-GC thresholds. A mapping of
/// scalars, so applying it twice changes nothing more than once.
const DECL: &str = "# w-1 (test) — the declared image-GC pair\n\
machine:\n  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: 50\n      imageGCLowThresholdPercent: 40\n";

/// A live machine config as `talosctl get machineconfig -o yaml` prints
/// it, carrying a token and a CA key that must never be rendered.
fn live_config(host: &str, extra: &str) -> String {
    format!(
        "node: 10.20.0.14\nmetadata:\n    namespace: config\n    type: MachineConfigs.config.talos.dev\n    id: v1alpha1\nspec: |\n    version: v1alpha1\n    machine:\n        type: worker\n        token: SECRETTOKENaaaa.bbbbCCCC1234\n        ca:\n            crt: LS0tLS1CRUdJTiBDRVJUSUZJQ0FURS0tLS0tCk1JSUJQekNC\n            key: \"\"\n        kubelet:\n            image: ghcr.io/siderolabs/kubelet:v1.33.0\n{extra}            defaultRuntimeSeccompProfileEnabled: true\n        network:\n            hostname: {host}\n"
    )
}

const GC_LIVE: &str = "            extraConfig:\n                imageGCHighThresholdPercent: 50\n                imageGCLowThresholdPercent: 40\n";

/// What Talos prints for a dry run of DECL on a node without it — on
/// stderr, as talosctl's PrintApplyResults does — context lines carrying
/// the node's token.
fn dry_run(summary: &str, diff: &str) -> String {
    format!("Dry run summary:\n{summary}\n\nConfig diff:\n\n{diff}")
}

const NO_REBOOT: &str = "Applied configuration without a reboot (skipped in dry-run).";

const GC_DIFF: &str = "--- a\n+++ b\n@@ -2,6 +2,9 @@\n     type: worker\n     token: SECRETTOKENaaaa.bbbbCCCC1234\n     kubelet:\n         image: ghcr.io/siderolabs/kubelet:v1.33.0\n+        extraConfig:\n+            imageGCHighThresholdPercent: 50\n+            imageGCLowThresholdPercent: 40\n         defaultRuntimeSeccompProfileEnabled: true\n";

struct Node {
    dir: PathBuf,
    tree: PathBuf,
}

fn needs_tools() {
    for tool in ["jq", "curl", "sha256sum", "git", "python3"] {
        let ok = Command::new(tool)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
        assert!(
            ok,
            "node_converge_sh: no {tool} on this box — the gate image has it, and a \
             trust-boundary test that cannot run must fail, never pass by returning early"
        );
    }
}

fn git(tree: &Path, args: &[&str]) -> String {
    let o = Command::new("git")
        .arg("-C")
        .arg(tree)
        .args([
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .expect("git runs");
    assert!(o.status.success(), "git {args:?}: {}", text(&o));
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

impl Node {
    /// w-1, a worker the registry and the cluster agree on, with DECL
    /// committed in the fixture tree and absent live.
    fn new(name: &str) -> Self {
        needs_tools();
        let dir = scratch_dir(&format!("node-converge-{name}"));
        std::fs::create_dir_all(dir.join("bin")).expect("bin");
        std::fs::create_dir_all(dir.join("state")).expect("state");
        write_exec(&dir.join("bin/sudo"), STUB);
        let tree = dir.join("tree");
        std::fs::create_dir_all(tree.join("infra/cluster/talos/patches")).expect("tree");
        git(&tree, &["init", "-q", "-b", "main"]);
        let n = Node { dir, tree };
        n.registry(json!([
            node("forge", "10.20.0.15", "forge"),
            node("cp-1", "10.20.0.11", "talos-control-plane"),
            node("w-1", "10.20.0.14", "talos-worker"),
            node("w-2", "10.20.0.16", "talos-worker"),
        ]));
        n.state("ip-cp-1", "10.20.0.11");
        n.state("cp-cp-1", "");
        n.state("ip-w-1", "10.20.0.14");
        n.state("ip-w-2", "10.20.0.16");
        n.declare("w-1", DECL);
        n.state("mc-10.20.0.14.yaml", &live_config("w-1", ""));
        n.state("after-10.20.0.14.yaml", &live_config("w-1", GC_LIVE));
        n.state("dry1-10.20.0.14", &dry_run(NO_REBOOT, GC_DIFF));
        n.state("dry-after-10.20.0.14", &dry_run(NO_REBOOT, ""));
        n.install_disk("nvme0n1", "Samsung SSD 980 PRO 1TB");
        n
    }

    fn install_disk(&self, id: &str, model: &str) {
        self.state(
            "systemdisk-10.20.0.14.json",
            &json!({
                "node": "10.20.0.14",
                "metadata": {"id": "system-disk", "type": "SystemDisks.block.talos.dev"},
                "spec": {"diskID": id}
            })
            .to_string(),
        );
        self.state(
            "disks-10.20.0.14.json",
            &format!(
                "{}\n{}\n",
                disk_observation(id, model),
                disk_observation("nvme2n1", "Kingston Test Disk"),
            ),
        );
    }

    /// Commit `body` as <node>'s declaration; returns the commit sha.
    fn declare(&self, node: &str, body: &str) -> String {
        write_file(
            &self
                .tree
                .join(format!("infra/cluster/talos/patches/{node}.yaml")),
            body,
        );
        self.commit(&format!("declare {node}"))
    }

    fn commit(&self, msg: &str) -> String {
        git(&self.tree, &["add", "-A"]);
        git(&self.tree, &["commit", "-q", "--allow-empty", "-m", msg]);
        git(&self.tree, &["rev-parse", "HEAD"])
    }

    fn head(&self) -> String {
        git(&self.tree, &["rev-parse", "HEAD"])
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

    fn has(&self, file: &str) -> bool {
        self.dir.join("state").join(file).exists()
    }

    fn read_state(&self, file: &str) -> String {
        std::fs::read_to_string(self.dir.join("state").join(file)).unwrap_or_default()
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
            .env("BOSS_NODE_CONVERGE_TREE", &self.tree)
            .env("BOSS_FORGE_REGISTRY_HOST", "reg.test")
            .env("BOSS_OPS_DIR", self.dir.join("boss-ops"))
            .env("BOSS_TALOSCTL", self.dir.join("talosctl"))
            .env("BOSS_NODE_CONVERGE_WAIT_S", "2")
            .env("BOSS_NODE_CONVERGE_POLL_S", "1")
            .env("BOSS_NODE_CONVERGE_SETTLE_S", "0")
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

    /// The plan for <node> at <sha>: (stdout, the hash on stderr).
    fn plan(&self, node: &str, sha: &str) -> (String, String) {
        let o = self.run(&["--plan", node, sha], &[]);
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

fn disk_observation(id: &str, model: &str) -> Value {
    json!({
        "node": "10.20.0.14",
        "metadata": {"id": id, "type": "Disks.block.talos.dev"},
        "spec": {"model": model}
    })
}

fn node(id: &str, address: &str, role: &str) -> Value {
    json!({
        "id": id, "label": id, "address": address, "role": role, "roles": [],
        "cpu": 4, "memory_gb": 15, "disk_gb": 100, "notes": null, "retired": false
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

/// The lines of `out` the verb's declared `effect` matches, judged by the
/// runner's own engine (jq's `test`).
fn effect_lines(out: &str) -> Vec<String> {
    let re = verb("node-converge")["effect"]
        .as_str()
        .expect("node-converge declares an `effect`")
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

/// No byte of the node's credentials reaches anything the verb prints.
fn no_credential(out: &str) {
    for secret in ["SECRETTOKEN", "LS0tLS1CRUdJTi", "bbbbCCCC1234"] {
        assert!(
            !out.contains(secret),
            "a credential of the live config was printed ({secret}):\n{out}"
        );
    }
}

// ------------------------------------------------------------------ plan

#[test]
fn the_plan_names_the_node_the_commit_the_declaration_and_talos_own_diff() {
    let n = Node::new("plan");
    let sha = n.head();
    let (plan, hash) = n.plan("w-1", &sha);
    for want in [
        "plan: node-converge",
        "node: w-1",
        "address: 10.20.0.14",
        "estate role: talos-worker",
        &format!("at commit {sha}"),
        "patch machineconfig --mode=no-reboot",
        "imageGCHighThresholdPercent: 50",
        "ABSENT",
        "Applied configuration without a reboot (skipped in dry-run).",
        "+        extraConfig:",
        "+            imageGCLowThresholdPercent: 40",
        "@@ -2,6 +2,9 @@",
    ] {
        assert!(plan.contains(want), "the plan says {want:?}:\n{plan}");
    }
    // A context line shows its key, never its value: the token's line is
    // in Talos's diff and its value is not in the plan.
    assert!(plan.contains("     token: …"), "{plan}");
    no_credential(&plan);
    assert_eq!(hash.len(), 64, "{hash}");
    assert!(!n.has("applied-10.20.0.14"), "the plan applies nothing");
    // Deterministic: a second render of one true state is byte-identical.
    assert_eq!(n.plan("w-1", &sha), (plan, hash));
    assert!(
        !n.argv().lines().any(|l| l.contains("patch machineconfig")
            && !l.contains("--dry-run")
            && l.contains("--talosconfig")),
        "only dry runs: {}",
        n.argv()
    );
}

#[test]
fn the_declaration_comes_from_git_at_a_commit_the_checkout_converged_to() {
    let n = Node::new("tree-sha");
    let first = n.head();
    // A later commit that does not touch the declaration: the named
    // commit still carries the declaration HEAD carries.
    write_file(&n.tree.join("README"), "unrelated\n");
    n.commit("unrelated");
    let (plan, _) = n.plan("w-1", &first);
    assert!(plan.contains(&first), "{plan}");
    // Every refusal below is judged on the door calls it makes alone.
    std::fs::remove_file(n.dir.join("argv")).expect("the plan above called the doors");

    // A short sha, or anything that is not 40 hex, is refused unread.
    for bad in [&first[..12], "HEAD", "not-a-sha"] {
        let o = n.run(&["--plan", "w-1", bad], &[]);
        assert_eq!(o.status.code(), Some(78), "{bad}: {}", text(&o));
    }
    // A commit this checkout does not hold.
    let o = n.run(&["--plan", "w-1", &"a".repeat(40)], &[]);
    assert_eq!(o.status.code(), Some(78), "{}", text(&o));

    // A commit off the converged history: a branch nobody merged.
    git(&n.tree, &["checkout", "-q", "-b", "side"]);
    let side = n.declare("w-1", &DECL.replace("50", "90"));
    git(&n.tree, &["checkout", "-q", "main"]);
    let o = n.run(&["--plan", "w-1", &side], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains("not on the history"), "{out}");

    // The declaration changed after the named commit: the older file is
    // not what HEAD declares, and applying it would regress the node.
    let newer = n.declare("w-1", &DECL.replace("40", "35"));
    let o = n.run(&["--plan", "w-1", &first], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains(&newer[..12]) || out.contains("HEAD"), "{out}");

    // A node with no declaration at that commit.
    let o = n.run(&["--plan", "w-2", &newer], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains("patches/w-2.yaml"), "{out}");
    assert!(
        !n.argv().contains("patch machineconfig"),
        "a refused declaration reaches no dry run: {}",
        n.argv()
    );
}

#[test]
fn a_declaration_the_read_back_cannot_read_is_refused_before_any_door() {
    let n = Node::new("unread-class");
    let sha = n.declare(
        "w-1",
        "machine:\n  install:\n    disk: /dev/nvme1n1\n  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: 50\n",
    );
    let o = n.run(&["--plan", "w-1", &sha], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains("machine.install"), "names the entry: {out}");
    assert!(n.argv().is_empty(), "no door opened for it: {}", n.argv());
}

#[test]
fn a_patch_that_would_reboot_the_node_is_refused() {
    let n = Node::new("reboot");
    let sha = n.head();
    // Talos, asked in no-reboot mode, refuses the change itself.
    let o = n.run(&["--plan", "w-1", &sha], &[("STUB_NEEDS_REBOOT", "1")]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains("REBOOT"), "{out}");
    // And a dry run that says anything but "without a reboot" is refused.
    n.state(
        "dry1-10.20.0.14",
        &dry_run(
            "Applied configuration with a reboot (skipped in dry-run).",
            GC_DIFF,
        ),
    );
    let o = n.run(&["--plan", "w-1", &sha], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains("with a reboot"), "{out}");
    // No evidence is not a pass: a dry run with no summary at all.
    n.state("dry1-10.20.0.14", "something else entirely\n");
    let o = n.run(&["--plan", "w-1", &sha], &[]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(!n.has("applied-10.20.0.14"));
}

#[test]
fn a_changed_credential_in_the_diff_is_refused_and_never_printed() {
    let n = Node::new("secret");
    let sha = n.head();
    n.state(
        "dry1-10.20.0.14",
        &dry_run(
            NO_REBOOT,
            "--- a\n+++ b\n@@ -2,3 +2,3 @@\n     type: worker\n-    token: SECRETTOKENaaaa.bbbbCCCC1234\n+    token: NEWSECRETvalue.zzzz\n",
        ),
    );
    let o = n.run(&["--plan", "w-1", &sha], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains("token"), "names the key: {out}");
    assert!(!out.contains("NEWSECRET"), "{out}");
    no_credential(&out);

    // A credential-shaped value under an innocent key: a long base64 run.
    n.state(
        "dry1-10.20.0.14",
        &dry_run(
            NO_REBOOT,
            "--- a\n+++ b\n@@ -2,3 +2,3 @@\n+    note: QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVphYmNkZWZnaGlqa2xtbm9w\n",
        ),
    );
    let o = n.run(&["--plan", "w-1", &sha], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(!out.contains("QUJDREVGR0hJSktMTU5PUFFS"), "{out}");
}

#[test]
fn a_node_that_already_carries_the_declaration_has_nothing_to_converge() {
    let n = Node::new("noop");
    let sha = n.head();
    n.state("dry1-10.20.0.14", &dry_run(NO_REBOOT, ""));
    let o = n.run(&["--plan", "w-1", &sha], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains("already carries"), "{out}");
}

#[test]
fn a_patch_that_would_append_a_second_copy_of_a_live_entry_is_refused() {
    // README: Talos's merge appends list entries it cannot key — how
    // w-1's seed file entry came to be doubled. Two --patch flags show it:
    // applying twice changes more than applying once.
    let n = Node::new("append");
    let decl = "machine:\n  files:\n    - content: |\n        x\n      permissions: 0o644\n      path: /var/local/gate-seed/.declared-by-talos\n      op: create\n";
    let sha = n.declare("w-1", decl);
    let one = "--- a\n+++ b\n@@ -9,3 +9,8 @@\n         hostname: w-1\n+    files:\n+        - content: |\n+            x\n+          permissions: 0o644\n+          path: /var/local/gate-seed/.declared-by-talos\n+          op: create\n";
    let two = format!(
        "{one}+        - content: |\n+            x\n+          permissions: 0o644\n+          path: /var/local/gate-seed/.declared-by-talos\n+          op: create\n"
    );
    n.state("dry1-10.20.0.14", &dry_run(NO_REBOOT, one));
    n.state("dry2-10.20.0.14", &dry_run(NO_REBOOT, &two));
    // Absent live: the one application adds it once, and the plan says
    // the patch is not idempotent.
    let (plan, _) = n.plan("w-1", &sha);
    assert!(plan.contains("idempotent: no"), "{plan}");
    // Present live: a second copy is refused, naming the entry.
    let live = live_config("w-1", "").replace(
        "        network:\n",
        "        files:\n            - content: |\n                x\n              permissions: 0o644\n              path: /var/local/gate-seed/.declared-by-talos\n              op: create\n        network:\n",
    );
    n.state("mc-10.20.0.14.yaml", &live);
    let o = n.run(&["--plan", "w-1", &sha], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(
        out.contains("machine.files[/var/local/gate-seed/.declared-by-talos]"),
        "{out}"
    );
    assert!(out.contains("second copy"), "{out}");
}

#[test]
fn the_plan_refuses_a_node_the_registry_or_the_cluster_does_not_vouch_for() {
    let n = Node::new("bounds");
    let sha = n.head();
    // Not a Talos node: refused before any door opens.
    let o = n.run(&["--plan", "forge", &sha], &[]);
    assert_eq!(o.status.code(), Some(78), "{}", text(&o));
    assert!(n.argv().is_empty(), "{}", n.argv());
    // Not in the registry at all.
    let o = n.run(&["--plan", "w-9", &sha], &[]);
    assert_eq!(o.status.code(), Some(78), "{}", text(&o));
    // The cluster calls the worker a control plane.
    n.state("cp-w-1", "");
    let o = n.run(&["--plan", "w-1", &sha], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains("control plane"), "{out}");
    std::fs::remove_file(n.dir.join("state/cp-w-1")).expect("unlabel");
    // The registry and the cluster disagree on the address.
    n.state("ip-w-1", "10.20.0.99");
    let o = n.run(&["--plan", "w-1", &sha], &[]);
    assert_eq!(o.status.code(), Some(78), "{}", text(&o));
    n.state("ip-w-1", "10.20.0.14");
    // The live config names another host: a wrong target answers.
    n.state("mc-10.20.0.14.yaml", &live_config("w-2", ""));
    let o = n.run(&["--plan", "w-1", &sha], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains("hostname"), "{out}");
    no_credential(&out);
    assert!(!n.argv().contains("--dry-run"), "{}", n.argv());
}

#[test]
fn a_control_plane_is_converged_only_when_the_cluster_agrees_it_is_one() {
    // Design 1bc4b4ed: every node with a declaration is converged; the
    // bound is no reboot and a signed diff, not the node's kind.
    let n = Node::new("control-plane");
    let sha = n.declare("cp-1", DECL);
    n.state(
        "mc-10.20.0.11.yaml",
        &live_config("cp-1", "").replace("type: worker", "type: controlplane"),
    );
    n.state("dry1-10.20.0.11", &dry_run(NO_REBOOT, GC_DIFF));
    let (plan, _) = n.plan("cp-1", &sha);
    assert!(plan.contains("estate role: talos-control-plane"), "{plan}");
    // A registry row that says control plane for a node the cluster does
    // not label as one acts on nothing.
    std::fs::remove_file(n.dir.join("state/cp-cp-1")).expect("unlabel");
    let o = n.run(&["--plan", "cp-1", &sha], &[]);
    assert_eq!(o.status.code(), Some(78), "{}", text(&o));
}

// ------------------------------------------------------------------- act

#[test]
fn node_converge_applies_only_the_signed_plan_and_reads_the_declaration_back() {
    let n = Node::new("act");
    let sha = n.head();
    let (plan, hash) = n.plan("w-1", &sha);
    let o = n.run(&["w-1", &sha, &hash], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(n.has("applied-10.20.0.14"), "{out}");
    assert!(
        String::from_utf8_lossy(&o.stdout).starts_with(&plan),
        "the approved plan is printed first, the capture before the act: {out}"
    );
    assert_eq!(
        n.read_state("patch-arg").trim_end(),
        DECL.trim_end(),
        "the patch applied is the declaration at the named commit, byte for byte"
    );
    let hits = effect_lines(&out);
    assert_eq!(hits.len(), 1, "one effect line: {out}");
    assert!(
        hits[0].contains("w-1") && hits[0].contains(&sha),
        "{hits:?}"
    );
    no_credential(&out);

    // At most once: the applied plan re-renders to a refusal.
    let o = n.run(&["w-1", &sha, &hash], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(effect_lines(&out).is_empty(), "{out}");
}

#[test]
fn node_converge_refuses_a_plan_that_moved_since_it_was_signed() {
    let n = Node::new("drift");
    let sha = n.head();
    let (_, hash) = n.plan("w-1", &sha);
    // The node changed under the signature: Talos's diff is not the one
    // the passkey saw.
    n.state(
        "dry1-10.20.0.14",
        &dry_run(NO_REBOOT, &GC_DIFF.replace("50", "55")),
    );
    let o = n.run(&["w-1", &sha, &hash], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains(&hash), "names the approved hash: {out}");
    assert!(!n.has("applied-10.20.0.14"), "{out}");

    for bad in ["0".repeat(64), "not-a-hash".to_string()] {
        let o = n.run(&["w-1", &sha, &bad], &[]);
        assert_eq!(o.status.code(), Some(78), "{}", text(&o));
    }
    // The write takes exactly the node, the commit and the hash.
    let o = n.run(&["w-1", &sha], &[]);
    assert_eq!(o.status.code(), Some(78), "{}", text(&o));
    assert!(!n.has("applied-10.20.0.14"));
}

#[test]
fn an_apply_the_node_never_took_is_not_an_effect() {
    let n = Node::new("noop-apply");
    let sha = n.head();
    let (_, hash) = n.plan("w-1", &sha);
    let o = n.run(&["w-1", &sha, &hash], &[("STUB_APPLY_NOOP", "1")]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(effect_lines(&out).is_empty(), "{out}");
    assert!(out.contains("NOT proven"), "{out}");
    assert!(
        out.contains("ABSENT"),
        "says what the read-back found: {out}"
    );
    no_credential(&out);
}

// ------------------------- the narrowed patch (9cf1673d, for 67e98635)

/// w-1 as it stood on 2026-10-19: its declaration is the image-GC pair
/// plus the gate-seed files entry, the files entry is live TWICE (the
/// 2026-09-12 hand patches) and the GC pair is absent. Talos appends the
/// files entry, so the whole declaration cannot be applied; its GC pair
/// can. Returns the commit.
fn w1_as_on_2026_10_19(n: &Node) -> String {
    let sha = appending_declaration(n);
    n.state("mc-10.20.0.14.yaml", &live_with_seed("", 2));
    n.state("after-10.20.0.14.yaml", &live_with_seed(GC_LIVE, 2));
    dry_for(n, "gc", GC_ONLY, &dry_run(NO_REBOOT, GC_DIFF), None);
    sha
}

#[test]
fn a_declaration_whose_list_entries_are_live_applies_only_its_entries_absent_live() {
    // backlog 67e98635: w-1's Longhorn disk sat under its scheduling floor
    // because the kubelet's image GC (default 85%) fires after Longhorn
    // stops placing replicas (75% used). The pair that fixes it is two
    // scalars, but w-1's declaration also carries list entries already
    // live, so the whole file would add a third copy of the seed entry
    // and the verb refused it (9cf1673d). It now applies the pair alone.
    let n = Node::new("narrow-w1");
    let sha = w1_as_on_2026_10_19(&n);
    let (plan, hash) = n.plan("w-1", &sha);
    for want in [
        "narrowed",
        "the 2 entries ABSENT live",
        "machine.kubelet.extraConfig.imageGCHighThresholdPercent",
        "DOUBLED    machine.files[/var/local/gate-seed/.declared-by-talos]",
        GC_ONLY,
        "+        extraConfig:",
        "idempotent: yes",
    ] {
        assert!(plan.contains(want), "the plan says {want:?}:\n{plan}");
    }
    assert!(
        !plan.contains("+    files:"),
        "the files entry is not applied:\n{plan}"
    );
    no_credential(&plan);

    let o = n.run(&["w-1", &sha, &hash], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert_eq!(
        n.read_state("patch-arg"),
        GC_ONLY,
        "the patch applied is the narrowed one, byte for byte"
    );
    let hits = effect_lines(&out);
    assert_eq!(hits.len(), 1, "one effect line: {out}");
    assert!(
        hits[0].contains("w-1")
            && hits[0].contains(&sha)
            && hits[0].contains("the 2 entries it applied")
            && hits[0].contains("as it did before"),
        "{hits:?}"
    );
    no_credential(&out);
}

#[test]
fn a_narrowed_apply_that_moved_an_entry_it_did_not_apply_is_not_an_effect() {
    // The GC pair landed, and the seed entry went from two copies to
    // three: the narrowed patch touched something it did not declare.
    let n = Node::new("narrow-disturbed");
    let sha = w1_as_on_2026_10_19(&n);
    n.state("after-10.20.0.14.yaml", &live_with_seed(GC_LIVE, 3));
    let (_, hash) = n.plan("w-1", &sha);
    let o = n.run(&["w-1", &sha, &hash], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(effect_lines(&out).is_empty(), "{out}");
    assert!(out.contains("NOT proven"), "{out}");
    assert!(
        out.contains("machine.files[/var/local/gate-seed/.declared-by-talos]"),
        "names the entry that moved: {out}"
    );
}

#[test]
fn a_drifted_entry_under_an_appending_patch_is_refused_not_narrowed_past() {
    // A live GC pair with other values is DRIFT. Narrowing to the absent
    // entries would leave it drifted and call the node converged, so the
    // plan refuses, naming it, and applies nothing.
    let n = Node::new("narrow-drift");
    let sha = w1_as_on_2026_10_19(&n);
    n.state(
        "mc-10.20.0.14.yaml",
        &live_with_seed(&GC_LIVE.replace("50", "85").replace("40", "80"), 1),
    );
    // Talos refuses the whole declaration, as it did live (fa6fd412): the
    // drift is judged off the read, before any dry run is asked for.
    whole_declaration_refused(&n);
    let o = n.run(&["--plan", "w-1", &sha], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains("DRIFT"), "{out}");
    assert!(
        out.contains("machine.kubelet.extraConfig.imageGCHighThresholdPercent"),
        "{out}"
    );
    assert!(
        n.read_state("dry-patches").is_empty(),
        "a DRIFT refuses before any dry run: {}",
        n.read_state("dry-patches")
    );
    assert!(!n.has("applied-10.20.0.14"));
}

// -------------- narrow FIRST on a partly-live node (backlog a3b1084f)

/// What talosctl printed on 2026-10-19 for a dry run of w-1's WHOLE
/// declaration, in full: ops-request fa6fd412's recorded output, with the
/// line breaks its one-line FAILED message folded into spaces restored.
/// Talos's merge appends the live files entry a second time, and a files
/// change is not one it applies live — so it refuses in immediate mode
/// (Talos's own name for --mode=no-reboot) and attaches the diff it would
/// not apply. The FIRST line is talosctl's own, on stdout.
const IMMEDIATE_MODE_REFUSAL: &str = "patched MachineConfigs.config.talos.dev/v1alpha1 at the node 10.20.0.14\n1 error occurred:\n\t* 10.20.0.14: rpc error: code = InvalidArgument desc = this config change can't be applied in immediate mode\ndiff: --- a\n+++ b\n@@ -56,6 +56,11 @@\n           permissions: 0o644\n           path: /var/local/gate-seed/.declared-by-talos\n           op: create\n+        - content: |\n+            local PV gate-seed-w-1 (infra/cluster/manifests/gate-seed-local.yaml) mounts this directory\n+          permissions: 0o644\n+          path: /var/local/gate-seed/.declared-by-talos\n+          op: create\n     registries:\n         mirrors:\n             10.20.0.15:3000:\n\n";

/// The entry IMMEDIATE_MODE_REFUSAL's diff adds, as the refusal names it:
/// a changed line of Talos's diff, its indentation folded.
const IMMEDIATE_MODE_ENTRY: &str = "+ path: /var/local/gate-seed/.declared-by-talos";

#[test]
fn talos_own_immediate_mode_refusal_is_refused_as_a_reboot_naming_the_entry() {
    // backlog 164d6ffe: Talos refuses a change it cannot apply live with
    // "this config change can't be applied in immediate mode", which the
    // matcher did not read as a no-reboot refusal (it knew only "without
    // (a) reboot"), so fa6fd412's plan said the dry run "did not answer"
    // and exited 1 — a verdict that did not name what failed. A fresh
    // node dry-runs the whole declaration; Talos refuses it in those
    // words, and the plan is REFUSED, naming the entry Talos's diff adds
    // and none of its context.
    let n = Node::new("immediate-mode");
    let sha = appending_declaration(&n);
    whole_declaration_refused(&n);
    let o = n.run(&["--plan", "w-1", &sha], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(!out.contains("did not answer"), "{out}");
    assert!(out.contains("REBOOT"), "{out}");
    assert!(
        out.contains("can't be applied in immediate mode"),
        "Talos's own words: {out}"
    );
    assert!(out.contains(IMMEDIATE_MODE_ENTRY), "names the entry: {out}");
    assert!(
        !out.contains("registries:"),
        "a context line of Talos's diff is not the entry: {out}"
    );
    assert!(!n.has("applied-10.20.0.14"));
    // Only a NARROWED patch may be staged (backlog 61934727): a whole
    // declaration Talos refuses live stays refused.
    assert!(!n.argv().contains("--mode=staged"), "{}", n.argv());
    no_credential(&out);
}

#[test]
fn an_apply_talos_refuses_in_immediate_mode_is_refused_naming_the_entry() {
    // The apply judges Talos's words with the same matcher: a live state
    // that moved between the plan and the act can still meet this refusal.
    let n = Node::new("immediate-mode-apply");
    let sha = n.head();
    let (_, hash) = n.plan("w-1", &sha);
    let o = n.run(
        &["w-1", &sha, &hash],
        &[("STUB_APPLY_FAIL", IMMEDIATE_MODE_REFUSAL)],
    );
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains("nothing was applied"), "{out}");
    assert!(!out.contains("cannot say"), "{out}");
    assert!(out.contains(IMMEDIATE_MODE_ENTRY), "names the entry: {out}");
}

/// Three credential shapes the 40-character mask does not catch, each a
/// line of a `files:` entry's `content: |` body, where no key names them:
/// a 37-character token run, a bootstrap token and a PEM header.
const SHORT_SECRETS: [&str; 3] = [
    "Zq8vR2mW7xK4pN9tB3yH6jL1cF5dS0aG8eU4w",
    "abcdef.0123456789abcdef",
    "-----BEGIN PRIVATE KEY-----",
];

/// IMMEDIATE_MODE_REFUSAL with SHORT_SECRETS in place of the entry's
/// one line of content.
fn refusal_carrying_short_secrets() -> String {
    assert_eq!(SHORT_SECRETS[0].len(), 37, "the review's 37-character run");
    IMMEDIATE_MODE_REFUSAL.replace(
        "local PV gate-seed-w-1 (infra/cluster/manifests/gate-seed-local.yaml) mounts this directory",
        &SHORT_SECRETS.join("\n+            "),
    )
}

/// None of SHORT_SECRETS reaches what the verb printed, and each line
/// that carried one is said to be withheld.
fn no_short_secret(out: &str) {
    for secret in SHORT_SECRETS {
        assert!(
            !out.contains(secret),
            "a credential-shaped value was printed ({secret}):\n{out}"
        );
    }
    assert!(
        !out.contains("0123456789abcdef"),
        "the bootstrap token's secret half:\n{out}"
    );
    assert!(!out.contains("BEGIN PRIVATE KEY"), "a PEM header:\n{out}");
    assert_eq!(
        out.matches("<withheld: a credential-shaped value>").count(),
        3,
        "each of the three lines is said to be withheld:\n{out}"
    );
}

#[test]
fn a_credential_shaped_value_in_a_refused_diff_is_withheld_whatever_its_length() {
    // backlog 34354fdb, from review 2471602a: reboot_entries withheld a
    // changed line only by its KEY and then ran mask, which catches only
    // runs of 40+ characters, while render_diff also withholds by the
    // value's shape — so a 37-character secret inside a files entry's
    // content body printed in the REFUSED message. Both refusals, the
    // plan's dry run and the apply's, withhold it now, and still name the
    // entry Talos would not apply live.
    let refusal = refusal_carrying_short_secrets();

    let n = Node::new("short-secret-plan");
    let sha = appending_declaration(&n);
    n.state("for-10.20.0.14-whole.patch", &whole_declaration(&n));
    n.state("for-10.20.0.14-whole.refuse", &refusal);
    let o = n.run(&["--plan", "w-1", &sha], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains(IMMEDIATE_MODE_ENTRY), "names the entry: {out}");
    no_short_secret(&out);

    let n = Node::new("short-secret-apply");
    let sha = n.head();
    let (_, hash) = n.plan("w-1", &sha);
    let o = n.run(&["w-1", &sha, &hash], &[("STUB_APPLY_FAIL", &refusal)]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains("nothing was applied"), "{out}");
    assert!(out.contains(IMMEDIATE_MODE_ENTRY), "names the entry: {out}");
    assert!(
        out.contains("can't be applied in immediate mode"),
        "Talos's own words: {out}"
    );
    no_short_secret(&out);
}

/// What review 504ecbe6 measured printing in the REFUSED message at car
/// 537c4d8f's head f8753031, each a line of a `files:` entry's content
/// body, with the part of it that must never be printed: standard base64
/// under 40 characters with a slash, with a plus, and padded; a URL's
/// userinfo; hex under 32; the short last line of a PEM body; and the key
/// forms a YAML `key:` reader does not see (TOML, JSON, an env line, an
/// HTTP header, a registry's `auth`). Then what review 60dc7b7c measured
/// printing at head 4cf3bab9: base64url of 22 and 27 characters split by
/// a - or an _ (22 is secrets.token_urlsafe(16), a 128-bit secret), which
/// the mixed-case rule never saw whole and the token-run rule floored at 32.
const SLIPPING: [(&str, &str); 14] = [
    (
        "q8Zr0xKp3mW7vT2b/N9cL4hY6sJ1dF5gA0eR",
        "q8Zr0xKp3mW7vT2b/N9cL4hY6sJ1dF5gA0eR",
    ),
    (
        "Zq8vR2mW7xK4pN9t+B3yH6jL1cF5dS0a",
        "Zq8vR2mW7xK4pN9t+B3yH6jL1cF5dS0a",
    ),
    ("c2VjcmV0LWtleS0xMjM0NQ==", "c2VjcmV0LWtleS0xMjM0NQ"),
    (
        "proxy: https://admin:Sup3rS3cret@proxy.lan:3128",
        "Sup3rS3cret",
    ),
    ("9f86d081884c7d659a2feaa0", "9f86d081884c7d659a2feaa0"),
    (
        "9f86d081884c7d659a2feaa0c55ad01",
        "9f86d081884c7d659a2feaa0c55ad01",
    ),
    ("AbCdEf/12345+xyzQ==", "AbCdEf/12345+xyzQ"),
    ("password = \"TOMLpw-hunter2\"", "TOMLpw-hunter2"),
    ("\"password\": \"JSONpw-hunter2\"", "JSONpw-hunter2"),
    ("DB_PASSWORD=ENVpw-hunter2", "ENVpw-hunter2"),
    ("Authorization: Bearer HDRpw-hunter2", "HDRpw-hunter2"),
    ("auth: dXNlcjpSRUdwd2h1bnRlcjI=", "dXNlcjpSRUdwd2h1bnRlcjI"),
    ("q8Zr0xKp3m-7vT2bN9cL4h", "q8Zr0xKp3m-7vT2bN9cL4h"),
    ("Zq8vR2mW7xK4_pN9tB3yH6jL1cF", "Zq8vR2mW7xK4_pN9tB3yH6jL1cF"),
];

/// Values no per-line judge can see, because the line they sit on says
/// nothing: the body of a YAML block scalar under a credential key (how
/// yaml.v3, which Talos marshals with, writes any string ending in a
/// newline), and a PEM body line no shape catches.
const UNDER_A_CREDENTIAL: [&str; 2] = ["BLOCKpw-hunter2", "qrst0987"];

/// IMMEDIATE_MODE_REFUSAL with every SLIPPING value on a changed line of
/// the entry's content body, once added and once removed (a removed line
/// is a LIVE value Talos would replace), then a block scalar under a
/// credential key and a PEM block, all indented as content.
fn refusal_carrying_slipping_values() -> String {
    let mut lines: Vec<String> = Vec::new();
    for sign in ["+", "-"] {
        for (value, _) in SLIPPING {
            lines.push(format!("{sign}            {value}"));
        }
        lines.push(format!("{sign}            password: |"));
        lines.push(format!("{sign}                {}", UNDER_A_CREDENTIAL[0]));
        lines.push(format!("{sign}            -----BEGIN PRIVATE KEY-----"));
        lines.push(format!("{sign}            {}", UNDER_A_CREDENTIAL[1]));
        lines.push(format!("{sign}            -----END PRIVATE KEY-----"));
    }
    IMMEDIATE_MODE_REFUSAL.replace(
        "+            local PV gate-seed-w-1 (infra/cluster/manifests/gate-seed-local.yaml) mounts this directory",
        &lines.join("\n"),
    )
}

/// What the plan's dry run and the apply each print when Talos refuses in
/// immediate mode with `refusal`: both legs, stdout and stderr together.
fn refused_both_ways(name: &str, refusal: &str) -> [String; 2] {
    let n = Node::new(&format!("{name}-plan"));
    let sha = appending_declaration(&n);
    n.state("for-10.20.0.14-whole.patch", &whole_declaration(&n));
    n.state("for-10.20.0.14-whole.refuse", refusal);
    let o = n.run(&["--plan", "w-1", &sha], &[]);
    let plan = text(&o);
    assert_eq!(o.status.code(), Some(78), "{plan}");

    let n = Node::new(&format!("{name}-apply"));
    let sha = n.head();
    let (_, hash) = n.plan("w-1", &sha);
    let o = n.run(&["w-1", &sha, &hash], &[("STUB_APPLY_FAIL", refusal)]);
    let apply = text(&o);
    assert_eq!(o.status.code(), Some(78), "{apply}");
    assert!(apply.contains("nothing was applied"), "{apply}");
    [plan, apply]
}

/// None of SLIPPING's or UNDER_A_CREDENTIAL's secrets reaches `out`.
fn no_slipping_value(out: &str) {
    for (_, secret) in SLIPPING {
        assert!(
            !out.contains(secret),
            "a credential-shaped value was printed ({secret}):\n{out}"
        );
    }
    for secret in UNDER_A_CREDENTIAL {
        assert!(
            !out.contains(secret),
            "a line under a credential was printed ({secret}):\n{out}"
        );
    }
}

#[test]
fn review_504ecbe6_a_short_or_keyless_credential_in_a_refused_diff_is_withheld() {
    // Review 504ecbe6 of car 537c4d8f, BLOCKING 1 and 2: the value judge
    // had a 40-character floor on standard base64 and knew no URL
    // userinfo, padding or short hex, and every changed line was judged
    // alone, so a block scalar's body under `password: |` printed. Each is
    // withheld now, on both legs and on added and removed lines alike,
    // and the entry Talos would not apply live is still named.
    let refusal = refusal_carrying_slipping_values();
    for out in refused_both_ways("slipping", &refusal) {
        no_slipping_value(&out);
        assert!(out.contains(IMMEDIATE_MODE_ENTRY), "names the entry: {out}");
        assert!(out.contains("<withheld: "), "says it withheld: {out}");
    }
}

#[test]
fn review_504ecbe6_a_diff_not_opening_its_line_prints_less_never_more() {
    // BLOCKING 3: talos_words quoted every line until one STARTED with
    // "diff:", so a refusal whose diff opens mid-line printed the whole
    // diff through mask alone, live context lines included. Talos's words
    // are quoted only up to its refusal and never past "diff:", so an
    // unknown shape names less: the verdict is REFUSED and nothing of the
    // diff is printed.
    let refusal = refusal_carrying_slipping_values()
        .replace("immediate mode\ndiff: --- a", "immediate mode diff: --- a");
    assert!(refusal.contains("immediate mode diff: --- a"), "{refusal}");
    for out in refused_both_ways("one-line-diff", &refusal) {
        no_slipping_value(&out);
        assert!(
            out.contains("can't be applied in immediate mode"),
            "Talos's own words: {out}"
        );
        assert!(!out.contains("registries:"), "a context line: {out}");
        assert!(!out.contains("mirrors:"), "a context line: {out}");
        // The apply re-renders its plan first, which shows a diff of its
        // own; the refusal is the line that must not quote Talos's.
        let refused = out
            .lines()
            .find(|l| l.contains("REFUSED"))
            .unwrap_or_else(|| panic!("no REFUSED line: {out}"));
        assert!(!refused.contains("--- a"), "the diff itself: {refused}");
        assert!(!refused.contains("+++ b"), "the diff itself: {refused}");
    }
}

#[test]
fn a_refusal_does_not_quote_talosctl_saying_it_patched_the_node() {
    // review 2471602a: talosctl opens an immediate-mode refusal with
    // "patched MachineConfigs… at the node", and the REFUSED message
    // quoted it beside "nothing was applied". It is talosctl's progress
    // line, not Talos's answer, and it says the opposite of the verdict.
    let n = Node::new("patched-line");
    let sha = appending_declaration(&n);
    whole_declaration_refused(&n);
    let o = n.run(&["--plan", "w-1", &sha], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains("nothing was applied"), "{out}");
    assert!(!out.contains("patched MachineConfigs"), "{out}");
}

/// w-1's committed declaration, as the script hands it to `--patch`.
fn whole_declaration(n: &Node) -> String {
    std::fs::read_to_string(n.tree.join("infra/cluster/talos/patches/w-1.yaml"))
        .expect("w-1 is declared")
        .trim_end_matches('\n')
        .to_string()
}

/// Talos refuses any dry run of w-1's whole declaration, as it did live.
fn whole_declaration_refused(n: &Node) {
    n.state("for-10.20.0.14-whole.patch", &whole_declaration(n));
    n.state("for-10.20.0.14-whole.refuse", IMMEDIATE_MODE_REFUSAL);
}

#[test]
fn a_partly_live_node_narrows_before_any_dry_run_of_the_whole_declaration() {
    // backlog a3b1084f: the first live plan after 67e98635 landed
    // (fa6fd412) dry-ran w-1's WHOLE declaration before narrowing, Talos
    // refused it — its merge appends the live seed files entry, and a
    // files change is not a no-reboot change — and the plan failed before
    // the narrowed patch was built. With a declared entry live, the whole
    // declaration is never dry-run: the plan narrows first.
    let n = Node::new("narrow-first");
    let sha = appending_declaration(&n);
    n.state("mc-10.20.0.14.yaml", &live_with_seed("", 1));
    n.state("after-10.20.0.14.yaml", &live_with_seed(GC_LIVE, 1));
    dry_for(&n, "gc", GC_ONLY, &dry_run(NO_REBOOT, GC_DIFF), None);
    whole_declaration_refused(&n);
    let (plan, hash) = n.plan("w-1", &sha);
    for want in [
        "MATCH      machine.files[/var/local/gate-seed/.declared-by-talos]",
        "ABSENT     machine.kubelet.extraConfig.imageGCHighThresholdPercent",
        "ABSENT     machine.kubelet.extraConfig.imageGCLowThresholdPercent",
        "narrowed",
        "the 2 entries ABSENT live",
        GC_ONLY,
        NO_REBOOT,
        "idempotent: yes",
        "+        extraConfig:",
        "+            imageGCLowThresholdPercent: 40",
    ] {
        assert!(plan.contains(want), "the plan says {want:?}:\n{plan}");
    }
    assert!(
        !plan.contains("+    files:"),
        "the files entry is not applied:\n{plan}"
    );
    let dried = n.read_state("dry-patches");
    assert!(
        !dried.contains("/var/local/gate-seed"),
        "the whole declaration was dry-run:\n{dried}"
    );
    assert_eq!(
        dried,
        format!("{GC_ONLY}\n=====\n{GC_ONLY}\n=====\n"),
        "exactly the narrowed patch's two dry runs (once, then twice)"
    );
    no_credential(&plan);

    let o = n.run(&["w-1", &sha, &hash], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert_eq!(n.read_state("patch-arg"), GC_ONLY, "{out}");
    let hits = effect_lines(&out);
    assert_eq!(hits.len(), 1, "one effect line: {out}");
    assert!(hits[0].contains("the 2 entries it applied"), "{hits:?}");
}

/// A NULL INSTALL SELECTOR NEVER REACHES THE WHOLE-DECLARATION DRY RUN
/// (review 5948916a). On a fresh node every declared entry reads ABSENT,
/// so the plan dry-runs the WHOLE canonical declaration, null selector
/// and all. The class door is what keeps a declared `diskSelector:` null
/// out of that patch, beside an admitted image-GC pair or not: it names
/// the selector and opens no door. Control on the same node: the exact
/// model beside the same pair passes the door and its whole declaration
/// is dry-run, so the refusal is the null's, not the fixture's.
#[test]
fn review_5948916a_a_null_install_selector_is_refused_before_the_whole_declaration_dry_run() {
    let n = Node::new("rv5948916a-null-selector");
    // DECL's image-GC pair, beside the selector under one `machine:`.
    let gc = "  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: 50\n      imageGCLowThresholdPercent: 40\n";
    let sha = n.declare(
        "w-1",
        &format!(
            "machine:\n  install:\n    diskSelector:\n      model: Samsung SSD 980 PRO 1TB\n{gc}"
        ),
    );
    let (plan, _) = n.plan("w-1", &sha);
    assert!(
        !plan.contains("narrowed")
            && plan.contains("ABSENT     machine.install.diskSelector.model"),
        "control: the exact model rides the whole declaration:\n{plan}"
    );
    let whole = whole_declaration(&n);
    assert_eq!(
        n.read_state("dry-patches"),
        format!("{whole}\n=====\n{whole}\n=====\n"),
        "control: the whole declaration's two dry runs"
    );

    let n = Node::new("rv5948916a-null-selector-refused");
    let sha = n.declare(
        "w-1",
        &format!("machine:\n  install:\n    diskSelector:\n{gc}"),
    );
    let o = n.run(&["--plan", "w-1", &sha], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(
        out.contains("machine.install.diskSelector"),
        "names the null selector: {out}"
    );
    assert!(n.argv().is_empty(), "no door opened for it: {}", n.argv());
    assert!(
        n.read_state("dry-patches").is_empty(),
        "nothing was dry-run: {}",
        n.read_state("dry-patches")
    );
}

/// A RETAINED LIVE SELECTOR FIELD BLOCKS THE PLAN (review d97c162a,
/// finding 1). Talos selects the install disk by every field its
/// diskSelector carries, so with a live `size: 2TB` the declared model
/// alone is not what an install would select by. Narrowing to the
/// entries ABSENT live would add the model BESIDE the size, or apply the
/// image-GC pair past it, and the read-back would have called the node
/// converged. The extra field reads DRIFT, so the plan refuses before
/// any dry run, naming it, and the live selector is left as found for
/// an explicit repair. Control on the same declaration: the exact live
/// model narrows to the GC pair and the plan renders.
#[test]
fn review_d97c162a_an_extra_live_install_selector_field_refuses_the_plan() {
    let gc = "  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: 50\n      imageGCLowThresholdPercent: 40\n";
    let decl = format!(
        "machine:\n  install:\n    diskSelector:\n      model: Samsung SSD 980 PRO 1TB\n{gc}"
    );
    // w-1 live with an install section whose selector holds `fields`.
    let live = |fields: &str| -> String {
        let base = live_config("w-1", "");
        assert_eq!(base.matches("        network:\n").count(), 1, "{base}");
        base.replace(
            "        network:\n",
            &format!(
                "        install:\n            disk: /dev/nvme0n1\n            diskSelector:\n{fields}        network:\n"
            ),
        )
    };
    let model = "                model: Samsung SSD 980 PRO 1TB\n";

    let n = Node::new("rvd97c162a-exact-selector");
    let sha = n.declare("w-1", &decl);
    n.state("mc-10.20.0.14.yaml", &live(model));
    dry_for(&n, "gc", GC_ONLY, &dry_run(NO_REBOOT, GC_DIFF), None);
    whole_declaration_refused(&n);
    let (plan, _) = n.plan("w-1", &sha);
    assert!(
        plan.contains("MATCH      machine.install.diskSelector.model") && plan.contains("narrowed"),
        "control: the exact model narrows to the GC pair:\n{plan}"
    );

    for (case, fields) in [
        (
            "model-and-size",
            format!("{model}                size: 2TB\n"),
        ),
        ("size-only", "                size: 2TB\n".to_string()),
    ] {
        let n = Node::new(&format!("rvd97c162a-{case}"));
        let sha = n.declare("w-1", &decl);
        n.state("mc-10.20.0.14.yaml", &live(&fields));
        dry_for(&n, "gc", GC_ONLY, &dry_run(NO_REBOOT, GC_DIFF), None);
        let o = n.run(&["--plan", "w-1", &sha], &[]);
        let out = text(&o);
        assert_eq!(o.status.code(), Some(78), "{case}: {out}");
        assert!(
            out.contains("DRIFT machine.install.diskSelector.size"),
            "{case}: names the extra live field: {out}"
        );
        assert!(
            n.read_state("dry-patches").is_empty(),
            "{case}: nothing was dry-run: {}",
            n.read_state("dry-patches")
        );
        assert!(!n.has("applied-10.20.0.14"), "{case}: nothing applied");
    }
}

// --------------------- the installed disk (backlog 665d807b)

/// w-1's install model beside DECL's image-GC pair.
fn install_declaration() -> String {
    DECL.replace(
        "machine:\n",
        "machine:\n  install:\n    diskSelector:\n      model: Samsung SSD 980 PRO 1TB\n",
    )
}

/// `cfg` with w-1's install selector live.
fn with_live_selector(cfg: &str) -> String {
    cfg.replace(
        "        network:\n",
        "        install:\n            diskSelector:\n                model: Samsung SSD 980 PRO 1TB\n        network:\n",
    )
}

/// The plan is refused (78) saying `why`, before any dry run or apply.
fn refused_before_any_dry_run(n: &Node, sha: &str, case: &str, why: &str) {
    let dry_runs = n.read_state("dry-patches");
    let o = n.run(&["--plan", "w-1", sha], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{case}: {out}");
    assert!(out.contains(why), "{case}: {out}");
    assert!(!out.contains("plan-sha256:"), "{case}: {out}");
    assert_eq!(n.read_state("dry-patches"), dry_runs, "{case}: a dry run");
    assert!(!n.has("applied-10.20.0.14"), "{case}: applied");
}

/// The disk the selector was proven against is in the signed bytes, so
/// an apply that finds Talos on another disk is not the approved plan.
#[test]
fn an_install_selector_goes_in_the_signed_plan_only_after_a_unique_match() {
    let n = Node::new("install-observed");
    let sha = n.declare("w-1", &install_declaration());
    n.state("mc-10.20.0.14.yaml", &live_config("w-1", GC_LIVE));
    let (plan, hash) = n.plan("w-1", &sha);
    assert!(
        plan.contains(
            r#"install disk observation: {"disk_id": "nvme0n1", "model": "Samsung SSD 980 PRO 1TB"}"#
        ) && plan.contains("narrowed patch documents: the machine fragment"),
        "{plan}"
    );
    assert!(!n.has("applied-10.20.0.14"));

    n.install_disk("nvme1n1", "Samsung SSD 980 PRO 1TB");
    let o = n.run(&["w-1", &sha, &hash], &[]);
    assert_eq!(o.status.code(), Some(78), "{}", text(&o));
    assert!(text(&o).contains("not the approved plan"), "{}", text(&o));
    assert!(!n.has("applied-10.20.0.14"));

    n.install_disk("nvme0n1", "Samsung SSD 980 PRO 1TB");
    n.state(
        "after-10.20.0.14.yaml",
        &with_live_selector(&live_config("w-1", GC_LIVE)),
    );
    let o = n.run(&["w-1", &sha, &hash], &[]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(n.has("applied-10.20.0.14"));
}

/// The finding's own case — the declaration names the node's OTHER drive
/// — and every observation that proves nothing: each is refused before a
/// dry run, and an approved plan refuses the same way at its apply.
#[test]
fn an_install_selector_with_unproved_observations_refuses_before_apply() {
    const DECLARED: &str = "Samsung SSD 980 PRO 1TB";
    const DISKS: &str = "disks-10.20.0.14.json";
    const SYSTEM: &str = "systemdisk-10.20.0.14.json";
    let n = Node::new("install-unproved");
    let sha = n.declare("w-1", &install_declaration());
    let (_, hash) = n.plan("w-1", &sha);
    let inventory = |rows: &[(&str, &str)]| -> String {
        rows.iter()
            .map(|(id, model)| format!("{}\n", disk_observation(id, model)))
            .collect()
    };

    n.install_disk("nvme0n1", "Other Installed Disk");
    n.state(
        DISKS,
        &inventory(&[("nvme0n1", "Other Installed Disk"), ("nvme2n1", DECLARED)]),
    );
    // Both disks are named: the one Talos is on, and the one the
    // declaration would have wiped (review 27b038e4, F2).
    let other = "declared model differs from the installed disk: Talos is installed on \
                 nvme0n1 ('Other Installed Disk'), and the declared model is on nvme2n1";
    refused_before_any_dry_run(&n, &sha, "the other drive", other);
    let o = n.run(&["w-1", &sha, &hash], &[]);
    assert_eq!(o.status.code(), Some(78), "{}", text(&o));
    assert!(text(&o).contains(other), "{}", text(&o));
    assert!(!n.has("applied-10.20.0.14"));

    let unproved = "cannot establish a complete disk observation";
    for (case, rows, why) in [
        (
            "a model two drives share",
            inventory(&[("nvme0n1", DECLARED), ("nvme2n1", DECLARED)]),
            "declared model does not identify exactly one disk: Talos is installed on \
             nvme0n1, and the declared model is also on nvme2n1",
        ),
        ("a truncated inventory", "{truncated".to_string(), unproved),
        ("an empty inventory", String::new(), unproved),
        (
            "an inventory without the system disk",
            inventory(&[("nvme2n1", DECLARED)]),
            unproved,
        ),
    ] {
        n.install_disk("nvme0n1", DECLARED);
        n.state(DISKS, &rows);
        refused_before_any_dry_run(&n, &sha, case, why);
    }

    n.install_disk("nvme0n1", DECLARED);
    n.state(SYSTEM, "");
    refused_before_any_dry_run(&n, &sha, "no system disk", unproved);
    for (file, what) in [
        (SYSTEM, "could not read systemdisk on w-1"),
        (DISKS, "could not read disks on w-1"),
    ] {
        n.install_disk("nvme0n1", DECLARED);
        std::fs::remove_file(n.dir.join("state").join(file)).expect("drop the observation");
        refused_before_any_dry_run(&n, &sha, file, what);
    }
}

/// A WRONG SELECTOR THAT IS ALREADY LIVE is the one the next install or
/// upgrade obeys, and it reads MATCH, so narrowing leaves it out of the
/// patch. The declaration is judged, not the patch: the same node whose
/// installed disk is the declared one narrows to the GC pair and plans.
#[test]
fn a_live_install_selector_naming_another_drive_refuses_the_plan() {
    let n = Node::new("install-live-wrong");
    let sha = n.declare("w-1", &install_declaration());
    n.state(
        "mc-10.20.0.14.yaml",
        &with_live_selector(&live_config("w-1", "")),
    );
    dry_for(&n, "gc", GC_ONLY, &dry_run(NO_REBOOT, GC_DIFF), None);
    let (plan, _) = n.plan("w-1", &sha);
    assert!(
        plan.contains("MATCH      machine.install.diskSelector.model") && plan.contains("narrowed"),
        "control: {plan}"
    );

    n.install_disk("nvme0n1", "Other Installed Disk");
    refused_before_any_dry_run(
        &n,
        &sha,
        "live and wrong",
        "declared model differs from the installed disk",
    );
}

/// A declaration naming no install disk has nothing to compare: no disk
/// is read, and a node whose disks cannot be read still converges.
#[test]
fn a_declaration_without_an_install_selector_reads_no_disk() {
    let n = Node::new("install-undeclared");
    let sha = n.declare("w-1", DECL);
    std::fs::remove_file(n.dir.join("state/disks-10.20.0.14.json")).expect("drop the inventory");
    let (plan, _) = n.plan("w-1", &sha);
    assert!(!plan.contains("install disk observation"), "{plan}");
    let argv = n.argv();
    assert!(
        !argv.contains("get systemdisk") && !argv.contains("get disks"),
        "{argv}"
    );
}

// --------------------- what the lint lets this script hand talosctl

/// The bounded-verbs lint over a tree that is this one in every file but
/// node-converge.sh, which is `script`: its exit code and its words. The
/// script is read, never run. The verbs are the tree's own, assembled
/// once and handed to every run: assembling them takes 8 s and no case
/// changes them.
fn bounded_verbs_lint(script: &str) -> (i32, String) {
    const LINT: &str = "infra/lint/the-controls-are-bounded-verbs.sh";
    const ASSEMBLE: &str = "infra/ops/verbs-allowlist.sh";
    const KEPT: [&str; 7] = [
        "infra",
        "infra/forge",
        "infra/lint",
        "infra/ops",
        SCRIPT,
        LINT,
        ASSEMBLE,
    ];
    static ALLOWLIST: OnceLock<String> = OnceLock::new();
    let allowlist = ALLOWLIST.get_or_init(|| {
        let o = Command::new("sh")
            .arg(repo_root().join(ASSEMBLE))
            .output()
            .expect("the allowlist assembles");
        assert!(o.status.success(), "{}", text(&o));
        String::from_utf8(o.stdout).expect("UTF-8 verbs")
    });
    let real = repo_root();
    let tree = scratch_dir("node-converge-lint");
    // Each directory on the way to a replaced file is real, and every
    // other entry is a link to this tree's.
    for dir in ["", "infra", "infra/forge", "infra/lint", "infra/ops"] {
        std::fs::create_dir_all(tree.join(dir)).expect("a fixture directory");
        for entry in std::fs::read_dir(real.join(dir)).expect("read the tree") {
            let name = entry.expect("a tree entry").file_name();
            let rel = Path::new(dir).join(&name);
            if KEPT.iter().all(|kept| Path::new(kept) != rel) {
                std::os::unix::fs::symlink(real.join(&rel), tree.join(&rel)).expect("link");
            }
        }
    }
    write_exec(
        &tree.join(LINT),
        &std::fs::read_to_string(real.join(LINT)).expect("the lint"),
    );
    write_exec(&tree.join(SCRIPT), script);
    write_file(&tree.join("infra/ops/assembled.json"), allowlist);
    write_exec(
        &tree.join(ASSEMBLE),
        "#!/bin/sh\ncat \"$(dirname \"$0\")/assembled.json\"\n",
    );
    let o = Command::new("bash")
        .arg(tree.join(LINT))
        .output()
        .expect("the lint runs");
    let _ = std::fs::remove_dir_all(&tree);
    (o.status.code().unwrap_or(-1), text(&o))
}

/// node-converge.sh with `from`, which it holds exactly once, as `to`.
fn script_with(from: &str, to: &str) -> String {
    let script = std::fs::read_to_string(repo_root().join(SCRIPT)).expect("the script");
    assert_eq!(script.matches(from).count(), 1, "{from}");
    script.replacen(from, to, 1)
}

const DISKS_READ: &str =
    r#"$T -n "$NODE_ADDRESS" get disks -o json < /dev/null > "$WORK/disks.json""#;
const CONFIG_READ: &str =
    r#"$T -n "$NODE_ADDRESS" get machineconfig -o yaml < /dev/null 2> "$WORK/narrow.get""#;

/// A CALL IS BOUNDED WHEREVER IT IS WRITTEN (review 27b038e4, F1): the
/// scan that admitted the two disk reads took the rest of their line with
/// it, so a reset after a `;` on that line passed. Each separator is
/// tried after an admitted disk read and after an admitted config read.
#[test]
fn review_27b038e4_the_lint_reads_every_talosctl_call_on_a_line() {
    let reset = r#"$TA -n "$NODE_ADDRESS" reset --graceful=false"#;
    for admitted in [DISKS_READ, CONFIG_READ] {
        for (case, line) in [
            ("a semicolon", format!("{admitted}; {reset}")),
            ("an unspaced semicolon", format!("{admitted};{reset}")),
            ("an and-list", format!("{admitted} && {reset}")),
            ("an or-list", format!("{admitted} || {reset}")),
            ("a pipe", format!("{admitted} | {reset}")),
            ("a background", format!("{admitted} & {reset}")),
            ("a group", format!("{admitted}; {{ {reset}; }}")),
            ("a subshell", format!("{admitted}; ({reset} )")),
            ("a substitution", format!("{admitted} $({reset} )")),
            (
                "a quoted substitution",
                format!("{admitted} \"$({reset} )\""),
            ),
            ("backticks", format!("{admitted} `{reset} `")),
            ("a continued line", format!("{admitted} && \\\n    {reset}")),
            (
                "a call continued inside itself",
                format!("{admitted}; $TA \\\n    -n \"$NODE_ADDRESS\" reset --graceful=false"),
            ),
        ] {
            let (code, out) = bounded_verbs_lint(&script_with(admitted, &line));
            assert!(
                code == 1 && out.contains("unbounded call: reset"),
                "{case} after {admitted}: exit {code}: {out}"
            );
        }
    }
    let upgrade = format!(r#"{DISKS_READ} && $TA -n "$NODE_ADDRESS" upgrade --image x"#);
    let (code, out) = bounded_verbs_lint(&script_with(DISKS_READ, &upgrade));
    assert!(
        code == 1 && out.contains("unbounded call: upgrade"),
        "an upgrade: exit {code}: {out}"
    );
}

/// The other half: the admitted calls pass wherever they are written,
/// a disk read continued over two lines and two config reads on one, and
/// a disk read of any other shape, or a second one, does not. (The gate
/// runs the lint on the script as shipped.)
#[test]
fn the_lint_admits_the_two_json_disk_reads_and_no_other() {
    let continued = DISKS_READ.replace("get disks", "get \\\n        disks");
    let twice = format!("{CONFIG_READ}; {CONFIG_READ}");
    let script = script_with(DISKS_READ, &continued).replacen(CONFIG_READ, &twice, 1);
    assert!(script.contains(&continued) && script.contains(&twice));
    let (code, out) = bounded_verbs_lint(&script);
    assert_eq!(code, 0, "{out}");
    for (case, line, why) in [
        (
            "a read that is not JSON",
            DISKS_READ.replace("-o json", "-o yaml"),
            "unbounded call: get disks -o yaml",
        ),
        (
            "a second read",
            format!("{DISKS_READ}; {DISKS_READ}"),
            "once each as JSON",
        ),
    ] {
        let (code, out) = bounded_verbs_lint(&script_with(DISKS_READ, &line));
        assert_eq!(code, 1, "{case}: {out}");
        assert!(out.contains(why), "{case}: {out}");
    }
}

#[test]
fn a_fresh_node_still_dry_runs_the_whole_declaration() {
    // Every entry ABSENT: there is no live entry for Talos to append a
    // second copy of, so the whole declaration is dry-run and applied.
    let n = Node::new("fresh-whole");
    let sha = appending_declaration(&n);
    let (plan, _) = n.plan("w-1", &sha);
    assert!(!plan.contains("narrowed"), "{plan}");
    assert!(
        plan.contains("every entry it declares reads ABSENT live"),
        "{plan}"
    );
    let whole = whole_declaration(&n);
    assert_eq!(
        n.read_state("dry-patches"),
        format!("{whole}\n=====\n{whole}\n=====\n"),
        "the whole declaration's two dry runs"
    );
}

// --------------------- a volume-only narrowing (a93010a1, live 797b0d0d)

/// The gate volume's selector as the move's selector car declares it.
const GATE_SEL: &str = r#"!system_disk && disk.transport == "nvme" && disk.size > 500u * GB"#;

/// The gate volume as --absent re-emits it from the declaration below: the
/// whole narrowed patch when every machine entry is live. No trailing
/// newline: the script reads it with `$(cat …)`.
fn volume_only() -> String {
    format!(
        "apiVersion: v1alpha1\nkind: UserVolumeConfig\nname: gate\nprovisioning:\n  diskSelector:\n    match: '{GATE_SEL}'\n  minSize: 500GB\nfilesystem:\n  type: xfs"
    )
}

/// A live config (live_config's resource form) with the gate volume as a
/// second document of its multi-document spec.
fn with_gate_volume(cfg: &str) -> String {
    format!(
        "{cfg}    ---\n    apiVersion: v1alpha1\n    kind: UserVolumeConfig\n    name: gate\n    provisioning:\n        diskSelector:\n            match: '{GATE_SEL}'\n        minSize: 500GB\n    filesystem:\n        type: xfs\n"
    )
}

/// Step 3 of the gate-volume move, as it stood live on 2026-11-07 18:45Z
/// (ops-request 797b0d0d): retire-a-user-volume had removed w-1's
/// UserVolumeConfig gate, every machine entry of the declaration was live,
/// and the plan narrowed the declaration to the volume ALONE — then
/// refused its own patch as "not one machine-config fragment", so David
/// applied the document by hand. The plan now renders that volume-only
/// patch, says which documents it carries, and the apply hands talosctl
/// exactly that one document.
#[test]
fn a_declaration_whose_machine_entries_are_live_applies_its_volume_alone() {
    let n = Node::new("volume-only");
    let sha = n.declare("w-1", &format!("{DECL}---\n{}\n", volume_only()));
    n.state("mc-10.20.0.14.yaml", &live_config("w-1", GC_LIVE));
    n.state(
        "after-10.20.0.14.yaml",
        &with_gate_volume(&live_config("w-1", GC_LIVE)),
    );
    let diff = format!(
        "--- a\n+++ b\n@@ -14,0 +15,10 @@\n+---\n+apiVersion: v1alpha1\n+kind: UserVolumeConfig\n+name: gate\n+provisioning:\n+    diskSelector:\n+        match: '{GATE_SEL}'\n+    minSize: 500GB\n+filesystem:\n+    type: xfs\n"
    );
    dry_for(&n, "vol", &volume_only(), &dry_run(NO_REBOOT, &diff), None);
    whole_declaration_refused(&n);
    let (plan, hash) = n.plan("w-1", &sha);
    for want in [
        "MATCH      machine.kubelet.extraConfig.imageGCHighThresholdPercent",
        "ABSENT     UserVolumeConfig[gate]",
        "narrowed",
        "the 1 entry ABSENT live",
        "narrowed patch documents: UserVolumeConfig gate (no machine fragment)",
        "idempotent: yes",
        "+kind: UserVolumeConfig",
    ] {
        assert!(plan.contains(want), "the plan says {want:?}:\n{plan}");
    }
    assert!(
        plan.contains(&volume_only()),
        "the patch, verbatim:\n{plan}"
    );
    let dried = n.read_state("dry-patches");
    assert_eq!(
        dried,
        format!("{v}\n=====\n{v}\n=====\n", v = volume_only()),
        "only the volume document was dry-run"
    );
    no_credential(&plan);

    let o = n.run(&["w-1", &sha, &hash], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert_eq!(
        n.read_state("patch-arg"),
        volume_only(),
        "the apply hands talosctl exactly the volume document"
    );
    let hits = effect_lines(&out);
    assert_eq!(hits.len(), 1, "one effect line: {out}");
    assert!(hits[0].contains("the 1 entry it applied"), "{hits:?}");
    no_credential(&out);
}

// ------------------------------------------- review 9cb9af67 (CHANGES)

/// A declaration of the image-GC pair plus one files entry, and a patch
/// Talos's two-application dry run shows appending.
fn appending_declaration(n: &Node) -> String {
    let sha = n.declare(
        "w-1",
        &format!(
            "{DECL}  files:\n    - content: |\n        x\n      permissions: 0o644\n      path: /var/local/gate-seed/.declared-by-talos\n      op: create\n"
        ),
    );
    let one = "--- a\n+++ b\n@@ -9,3 +9,5 @@\n         hostname: w-1\n+    files:\n+        - path: /var/local/gate-seed/.declared-by-talos\n";
    let two = format!("{one}+        - path: /var/local/gate-seed/.declared-by-talos\n");
    n.state("dry1-10.20.0.14", &dry_run(NO_REBOOT, one));
    n.state("dry2-10.20.0.14", &dry_run(NO_REBOOT, &two));
    sha
}

/// The appending declaration's files entry alone, as check-declared.sh
/// --absent re-emits it — what a narrowed plan applies when the image-GC
/// pair is live and the file is not. No trailing newline: the script
/// reads the fragment with `$(cat …)`, as it reads the declaration.
const FILES_ONLY: &str = "machine:\n  files:\n    - content: |\n        x\n      permissions: 0o644\n      path: /var/local/gate-seed/.declared-by-talos\n      op: create";

/// The image-GC pair alone, as --absent re-emits it from DECL.
const GC_ONLY: &str = "machine:\n  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: 50\n      imageGCLowThresholdPercent: 40";

/// The gate-seed files entry as a live config carries it, `copies` times.
fn live_seed(copies: usize) -> String {
    let one = "            - content: |\n                x\n              permissions: 0o644\n              path: /var/local/gate-seed/.declared-by-talos\n              op: create\n";
    format!("        files:\n{}", one.repeat(copies))
}

/// A live config carrying `extra` under the kubelet and the seed files
/// entry `copies` times.
fn live_with_seed(extra: &str, copies: usize) -> String {
    live_config("w-1", extra).replace(
        "        network:\n",
        &format!("{}        network:\n", live_seed(copies)),
    )
}

/// Tell the stub what Talos's dry run prints for one exact patch.
fn dry_for(n: &Node, name: &str, patch: &str, once: &str, twice: Option<&str>) {
    n.state(&format!("for-10.20.0.14-{name}.patch"), patch);
    n.state(&format!("for-10.20.0.14-{name}.dry1"), once);
    if let Some(twice) = twice {
        n.state(&format!("for-10.20.0.14-{name}.dry2"), twice);
    }
}

#[test]
fn review_1_an_appending_patch_with_a_live_entry_applies_only_the_absent_ones() {
    // The image-GC pair is live (MATCH); only the files entry is ABSENT.
    // The patch appends, so the plan may not say every entry is ABSENT —
    // and since 9cf1673d it does not refuse either: it narrows to the
    // files entry, the one entry it can add once.
    let n = Node::new("rv1-any-class");
    let sha = appending_declaration(&n);
    n.state("mc-10.20.0.14.yaml", &live_config("w-1", GC_LIVE));
    let files_once = "--- a\n+++ b\n@@ -9,3 +9,5 @@\n         hostname: w-1\n+    files:\n+        - path: /var/local/gate-seed/.declared-by-talos\n";
    let files_twice =
        format!("{files_once}+        - path: /var/local/gate-seed/.declared-by-talos\n");
    dry_for(
        &n,
        "files",
        FILES_ONLY,
        &dry_run(NO_REBOOT, files_once),
        Some(&dry_run(NO_REBOOT, &files_twice)),
    );
    let (plan, _) = n.plan("w-1", &sha);
    assert!(plan.contains("narrowed"), "{plan}");
    assert!(
        plan.contains("machine.kubelet.extraConfig.imageGCHighThresholdPercent"),
        "names the live entry it keeps: {plan}"
    );
    assert!(
        plan.contains(FILES_ONLY),
        "the patch applied is printed: {plan}"
    );
    assert!(
        !plan.contains("every entry it declares reads ABSENT live"),
        "the whole declaration is not called absent: {plan}"
    );
    assert!(
        plan.contains("every entry it applies reads ABSENT live"),
        "the narrowed patch is, and it says so: {plan}"
    );
    // With nothing live, the plan renders and says so truthfully.
    n.state("mc-10.20.0.14.yaml", &live_config("w-1", ""));
    let (plan, _) = n.plan("w-1", &sha);
    assert!(
        plan.contains("idempotent: no")
            && plan.contains("every entry it declares reads ABSENT live"),
        "{plan}"
    );
}

#[test]
fn review_2_the_refusal_never_tells_anyone_to_remove_a_working_live_entry() {
    let n = Node::new("rv2-remedy");
    let sha = appending_declaration(&n);
    n.state("mc-10.20.0.14.yaml", &live_config("w-1", GC_LIVE));
    let out = text(&n.run(&["--plan", "w-1", &sha], &[]));
    assert!(out.contains("narrow"), "names the remedy: {out}");
    for bad in ["emove the live", "edit machineconfig", "emove a"] {
        assert!(
            !out.contains(bad),
            "prescribes removing live config ({bad}): {out}"
        );
    }
    let readme =
        std::fs::read_to_string(repo_root().join("infra/cluster/talos/README.md")).expect("README");
    let door = readme
        .split("## The door: `node-converge`")
        .nth(1)
        .expect("the README's node-converge section");
    assert!(
        door.contains("Never remove a working live entry"),
        "the README says it plainly:\n{door}"
    );
    assert!(!door.contains("removed live by hand"), "{door}");
}

#[test]
fn review_3_the_effect_is_the_node_ready_not_only_its_config() {
    // The config reads MATCH and the Node goes NotReady: not an effect.
    let n = Node::new("rv3-not-ready");
    let sha = n.head();
    let (_, hash) = n.plan("w-1", &sha);
    n.state("ready-w-1", "False");
    let o = n.run(&["w-1", &sha, &hash], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(effect_lines(&out).is_empty(), "{out}");
    assert!(out.contains("NOT proven") && out.contains("Ready"), "{out}");

    // Ready, but the kubelet's lease has not renewed since the apply: a
    // stale Ready is not a kubelet that came back.
    let n = Node::new("rv3-stale-lease");
    let sha = n.head();
    let (_, hash) = n.plan("w-1", &sha);
    n.state("renew-w-1", "2026-01-01T00:00:00.000000Z");
    let o = n.run(
        &["w-1", &sha, &hash],
        &[("BOSS_NODE_CONVERGE_SETTLE_S", "1")],
    );
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(effect_lines(&out).is_empty(), "{out}");
    assert!(out.contains("lease"), "{out}");

    // Ready with a fresh lease: the effect names Ready.
    let n = Node::new("rv3-ready");
    let sha = n.head();
    let (_, hash) = n.plan("w-1", &sha);
    let out = text(&n.run(&["w-1", &sha, &hash], &[]));
    let hits = effect_lines(&out);
    assert_eq!(hits.len(), 1, "{out}");
    assert!(hits[0].contains("Ready=True"), "{hits:?}");
}

#[test]
fn review_4_the_plan_embeds_verdicts_and_keys_never_live_values() {
    let n = Node::new("rv4-findings");
    let sha = n.head();
    // A live file's content shaped like a credential: base64 of the
    // alphabet, a fixture, never a secret.
    let planted = "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVphYmNkZWZnaGlqa2xtbm9wcXJzdHV2";
    let live = live_config("w-1", "").replace(
        "        network:\n",
        &format!(
            "        files:\n            - content: {planted}\n              permissions: 0o600\n              path: /var/local/creds/registry-token\n              op: create\n        network:\n"
        ),
    );
    n.state("mc-10.20.0.14.yaml", &live);
    let (plan, _) = n.plan("w-1", &sha);
    assert!(
        plan.contains("UNDECLARED")
            && plan.contains("machine.files[/var/local/creds/registry-token]"),
        "the finding and its key are in the plan: {plan}"
    );
    assert!(
        !plan.contains(planted),
        "a live value reached the signed plan:\n{plan}"
    );
    assert!(!plan.contains("declared, not live: 50"), "{plan}");
}

#[test]
fn review_5_credential_shapes_on_a_changed_line_refuse_the_plan_unprinted() {
    let n = Node::new("rv5-shapes");
    let sha = n.head();
    for (line, secret) in [
        ("+    - abcdef.0123456789abcdef", "0123456789abcdef"),
        (
            "+    x: 0123456789abcdef0123456789abcdef0123456789abcdef",
            "0123456789abcdef0123456789abcdef",
        ),
        (
            "+    x: eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ4In0.c2ln-abc_def",
            "eyJhbGciOiJIUzI1NiJ9",
        ),
        ("+    presharedKey: short", "short"),
        // Review 60dc7b7c, BLOCKING 1: base64url under 32 with a - or _
        // printed in the plan instead of refusing it.
        ("+    x: q8Zr0xKp3m-7vT2bN9cL4h", "q8Zr0xKp3m-7vT2bN9cL4h"),
        (
            "+    x: Zq8vR2mW7xK4_pN9tB3yH6jL1cF",
            "Zq8vR2mW7xK4_pN9tB3yH6jL1cF",
        ),
    ] {
        n.state(
            "dry1-10.20.0.14",
            &dry_run(
                NO_REBOOT,
                &format!("--- a\n+++ b\n@@ -2,3 +2,3 @@\n{line}\n"),
            ),
        );
        let o = n.run(&["--plan", "w-1", &sha], &[]);
        let out = text(&o);
        assert_eq!(o.status.code(), Some(78), "{line}: {out}");
        assert!(!out.contains(secret), "{line} was printed: {out}");
    }
}

#[test]
fn review_6_a_summary_prefixed_with_the_node_reads_and_anything_else_fails_closed() {
    let n = Node::new("rv6-prefix");
    let sha = n.head();
    for prefix in ["10.20.0.14: ", "w-1: "] {
        n.state(
            "dry1-10.20.0.14",
            &format!("{prefix}{}", dry_run(NO_REBOOT, GC_DIFF)),
        );
        let (plan, _) = n.plan("w-1", &sha);
        assert!(plan.contains("+        extraConfig:"), "{prefix}: {plan}");
    }
    n.state(
        "dry1-10.20.0.14",
        &format!("10.20.0.99: {}", dry_run(NO_REBOOT, GC_DIFF)),
    );
    let o = n.run(&["--plan", "w-1", &sha], &[]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
}

#[test]
fn review_7_nothing_was_applied_is_said_only_of_talos_own_no_reboot_refusal() {
    let n = Node::new("rv7-apply-fail");
    let sha = n.head();
    let (_, hash) = n.plan("w-1", &sha);
    let o = n.run(
        &["w-1", &sha, &hash],
        &[(
            "STUB_APPLY_FAIL",
            "error: rpc error: code = Unavailable desc = connection closed while the node was rebooting",
        )],
    );
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(!out.contains("nothing was applied"), "{out}");
    assert!(out.contains("cannot say"), "{out}");

    let o = n.run(
        &["w-1", &sha, &hash],
        &[(
            "STUB_APPLY_FAIL",
            "error applying new configuration: rpc error: code = InvalidArgument desc = apply configuration without a reboot is not possible: kubelet image changed",
        )],
    );
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains("nothing was applied"), "{out}");
}

#[test]
fn review_8_extra_config_admits_only_the_kubelet_keys_declared_today() {
    let n = Node::new("rv8-extra-config");
    for (key, value) in [
        (
            "authentication",
            "\n        anonymous:\n          enabled: true",
        ),
        ("authorization", "\n        mode: AlwaysAllow"),
        ("allowedUnsafeSysctls", "\n        - net.core.somaxconn"),
    ] {
        let sha = n.declare(
            "w-1",
            &format!("machine:\n  kubelet:\n    extraConfig:\n      {key}:{value}\n"),
        );
        let o = n.run(&["--plan", "w-1", &sha], &[]);
        let out = text(&o);
        assert_eq!(o.status.code(), Some(78), "{key}: {out}");
        assert!(out.contains(key), "{key}: {out}");
    }
    assert!(!n.argv().contains("--dry-run"), "{}", n.argv());
}

#[test]
fn a_user_volume_is_applied_only_with_a_selector_that_excludes_the_system_disk() {
    // Disk car 1 (52ea56ac) made check-declared read UserVolumeConfig
    // documents back by name. node-converge may apply one only when its
    // diskSelector provably excludes the system disk; a volume Talos
    // provisions on the install disk would take w-1's EPHEMERAL with it.
    let n = Node::new("user-volume");
    let volume = |selector: &str| {
        format!(
            "{DECL}---\napiVersion: v1alpha1\nkind: UserVolumeConfig\nname: gate\nprovisioning:\n  diskSelector:\n    match: '{selector}'\n  minSize: 500GB\nfilesystem:\n  type: xfs\n"
        )
    };
    let sha = n.declare("w-1", &volume("!system_disk && disk.transport == \"nvme\""));
    let (plan, _) = n.plan("w-1", &sha);
    assert!(plan.contains("kind: UserVolumeConfig"), "{plan}");
    assert!(
        plan.contains("ABSENT") && plan.contains("UserVolumeConfig[gate]"),
        "the volume is read back by name: {plan}"
    );

    std::fs::remove_file(n.dir.join("argv")).expect("the plan above called the doors");
    let sha = n.declare("w-1", &volume("disk.transport == \"nvme\""));
    let o = n.run(&["--plan", "w-1", &sha], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(
        out.contains("UserVolumeConfig[gate]") && out.contains("system disk"),
        "{out}"
    );
    assert!(n.argv().is_empty(), "no door opened for it: {}", n.argv());
}

#[test]
fn review_be5ba8f7_a_live_config_the_check_cannot_decode_renders_no_plan() {
    // Finding 2: a YAML-only escape crashed check-declared with exit 1,
    // which render read as "findings" — and, with an appending patch,
    // signed "every entry it declares reads ABSENT live" over a config
    // nobody read. The check now says UNREADABLE (exit 2), and render
    // trusts exit 0 or 1 only beside the check's own summary line.
    let n = Node::new("rvb-undecodable");
    let sha = appending_declaration(&n);
    n.state(
        "mc-10.20.0.14.yaml",
        &live_config("w-1", &format!("{GC_LIVE}            note: \"\\x41\"\n")),
    );
    let o = n.run(&["--plan", "w-1", &sha], &[]);
    let out = text(&o);
    assert!(!o.status.success(), "{out}");
    assert!(o.stdout.is_empty(), "no plan is rendered: {out}");
    assert!(!out.contains("reads ABSENT live"), "{out}");
    assert!(out.contains("UNREADABLE"), "{out}");
}

#[test]
fn review_be5ba8f7_ready_is_read_again_at_the_end_of_the_bound() {
    // Finding 5: a change that restarts containerd but not the kubelet
    // can report NotReady a status update later than the first fresh
    // lease. The effect is printed only on a read at the end of the bound.
    let n = Node::new("rvb-ready-end");
    let sha = n.head();
    let (_, hash) = n.plan("w-1", &sha);
    let o = n.run(
        &["w-1", &sha, &hash],
        &[("STUB_READY_AFTER_APPLY_READS", "1")],
    );
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(effect_lines(&out).is_empty(), "{out}");
    assert!(
        out.contains("NOT proven") && out.contains("Ready=False"),
        "{out}"
    );
}

#[test]
fn review_5ed37182_a_unicode_line_break_cannot_hide_a_document_or_a_key() {
    // Talos's yaml.v3 breaks lines at NEL, LS and PS; the check read
    // them as part of a comment, so a UserVolumeConfig or a `cluster`
    // key hid behind one and --only-read-classes passed. The check now
    // refuses them before any parse, so the verb refuses before any door.
    let n = Node::new("rv5ed-breaks");
    for sep in ['\u{0085}', '\u{2028}', '\u{2029}'] {
        for (shape, body) in [
            (
                "doc",
                format!(
                    "machine:\n  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: 50 # note{sep}---{sep}apiVersion: v1alpha1{sep}kind: UserVolumeConfig{sep}name: evil{sep}provisioning:{sep}  diskSelector:{sep}    match: \"true\"\n"
                ),
            ),
            (
                "key",
                format!(
                    "machine:\n  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: 50 # note{sep}cluster:{sep}  apiServer:{sep}    extraArgs:{sep}      anonymous-auth: \"true\"\n"
                ),
            ),
        ] {
            let sha = n.declare("w-1", &body);
            let o = n.run(&["--plan", "w-1", &sha], &[]);
            let out = text(&o);
            let cp = format!("U+{:04X}", sep as u32);
            assert_eq!(o.status.code(), Some(78), "{cp} hiding a {shape}: {out}");
            assert!(out.contains(&cp), "{cp} {shape}: {out}");
        }
    }
    assert!(n.argv().is_empty(), "no door opened: {}", n.argv());
}

#[test]
fn review_a7fa61ec_a_declaration_not_in_canonical_form_is_refused_before_any_door() {
    // A `--- {…}` flow document was dropped by the reader and read whole
    // by Talos. Declarations must now equal the reader's own canonical
    // re-emission, so every such shape is refused before any door opens.
    let n = Node::new("rva7-canonical");
    for body in [
        format!(
            "{DECL}--- {{apiVersion: v1alpha1, kind: UserVolumeConfig, name: evil, provisioning: {{diskSelector: {{match: \"true\"}}}}}}\n"
        ),
        format!(
            "{DECL}--- {{cluster: {{apiServer: {{extraArgs: {{anonymous-auth: \"true\"}}}}}}}}\n"
        ),
        DECL.replace(
            "imageGCHighThresholdPercent: 50",
            "imageGCHighThresholdPercent: \"50\"",
        ),
    ] {
        let sha = n.declare("w-1", &body);
        let o = n.run(&["--plan", "w-1", &sha], &[]);
        assert_eq!(o.status.code(), Some(78), "{body:?}: {}", text(&o));
    }
    assert!(n.argv().is_empty(), "no door opened: {}", n.argv());
}

#[test]
fn review_9_an_annotated_tag_is_not_a_commit() {
    let n = Node::new("rv9-tag");
    git(&n.tree, &["tag", "-a", "v1", "-m", "a tag"]);
    let tag = git(&n.tree, &["rev-parse", "v1"]);
    assert_ne!(tag, n.head());
    let o = n.run(&["--plan", "w-1", &tag], &[]);
    assert_eq!(o.status.code(), Some(78), "{}", text(&o));
}

// ------------------------- the staged apply (backlog 61934727)

const STAGED: &str =
    "Staged configuration to be applied after the next reboot (skipped in dry-run).";

/// The files entry added once, as a staged dry run of FILES_ONLY shows it.
const FILES_ONCE: &str = "--- a\n+++ b\n@@ -9,3 +9,8 @@\n         hostname: w-1\n+    files:\n+        - content: |\n+            x\n+          permissions: 0o644\n+          path: /var/local/gate-seed/.declared-by-talos\n";

/// w-4 as on 2026-12-10 (ops-request 52d0e9f9), in w-1's fixture: every
/// declared entry live but one new machine.files entry, so the plan
/// narrows to that entry alone — and Talos v1.13.8 will not create a
/// files entry in immediate mode, so it refuses the narrowed patch's
/// no-reboot dry run. Its staged dry run answers. Returns the commit.
fn files_need_a_reboot(n: &Node) -> String {
    let sha = appending_declaration(n);
    n.state("mc-10.20.0.14.yaml", &live_config("w-1", GC_LIVE));
    n.state("after-10.20.0.14.yaml", &live_with_seed(GC_LIVE, 1));
    n.state("for-10.20.0.14-files.patch", FILES_ONLY);
    n.state("for-10.20.0.14-files.refuse", IMMEDIATE_MODE_REFUSAL);
    n.state("for-10.20.0.14-files.staged1", &dry_run(STAGED, FILES_ONCE));
    sha
}

#[test]
fn a_narrowed_patch_talos_will_not_apply_live_is_staged_for_the_next_reboot() {
    // ops-request 52d0e9f9: w-4's narrowed patch (its gate marker file
    // and bind) was refused in --mode=no-reboot, and the verb could only
    // refuse. David chose option A on approval 26da759c: the plan renders
    // the same narrowed patch STAGED, saying in the signed bytes that it
    // takes effect at the next reboot and that the live read-back waits
    // for it; the write stages it and never reboots.
    let n = Node::new("staged");
    let sha = files_need_a_reboot(&n);
    let (plan, hash) = n.plan("w-1", &sha);
    for want in [
        "narrowed",
        "the 1 entry ABSENT live",
        FILES_ONLY,
        "patch machineconfig --mode=staged",
        "takes effect at w-1's NEXT REBOOT",
        "This verb never reboots",
        "DEFERRED",
        "reboot-node w-1",
        "can't be applied in immediate mode",
        IMMEDIATE_MODE_ENTRY,
        "== Talos's dry run (--mode=staged) ==",
        STAGED,
        "+          path: /var/local/gate-seed/.declared-by-talos",
    ] {
        assert!(plan.contains(want), "the plan says {want:?}:\n{plan}");
    }
    no_credential(&plan);
    assert_eq!(
        n.read_state("dry-patches"),
        format!("{p}\n=====\n{p}\n=====\n{p}\n=====\n", p = FILES_ONLY),
        "the narrowed patch alone: refused once in no-reboot mode, then dry-run staged once and twice"
    );
    assert!(!n.has("applied-10.20.0.14"), "the plan applies nothing");
    assert_eq!(
        n.plan("w-1", &sha),
        (plan.clone(), hash.clone()),
        "deterministic"
    );

    let o = n.run(&["w-1", &sha, &hash], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(n.has("staged-10.20.0.14"), "{out}");
    assert_eq!(n.read_state("patch-arg"), FILES_ONLY, "{out}");
    let applies: Vec<String> = n
        .argv()
        .lines()
        .filter(|l| l.contains("patch machineconfig") && !l.contains("--dry-run"))
        .map(str::to_string)
        .collect();
    assert!(
        applies.len() == 1 && applies[0].contains("--mode=staged"),
        "one apply, staged: {applies:?}"
    );
    assert!(
        !n.argv().lines().any(|l| l.contains(" reboot")),
        "never a reboot: {}",
        n.argv()
    );
    assert_eq!(
        n.read_state("mc-10.20.0.14.yaml"),
        live_config("w-1", GC_LIVE),
        "the running config did not change"
    );
    let hits = effect_lines(&out);
    assert_eq!(hits.len(), 1, "one effect line: {out}");
    assert!(
        hits[0].contains("has staged the 1 entry it applied")
            && hits[0].contains(&sha)
            && hits[0].contains("next reboot")
            && hits[0].contains("deferred to after reboot-node w-1"),
        "{hits:?}"
    );
    no_credential(&out);

    // At most once: the staged plan re-renders to a refusal naming the
    // reboot it waits for, and the signed hash applies nothing again.
    let o = n.run(&["--plan", "w-1", &sha], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(
        out.contains("already staged") && out.contains("reboot-node w-1"),
        "{out}"
    );
    let o = n.run(&["w-1", &sha, &hash], &[]);
    assert_eq!(o.status.code(), Some(78), "{}", text(&o));
}

#[test]
fn a_stored_config_talos_never_created_is_nothing_staged_and_an_unreadable_one_is_not() {
    // ops-request 200c89b8: w-4, booted from its STATE partition with
    // nothing applied since, has no MachineConfig `persistent` — Talos
    // v1.13.8 creates it only when it stores a config for the next boot
    // (backlog e956d303) — and the plan failed reading it. Its NotFound
    // is nothing staged: the plan stages (the default stub shape, which
    // the staged test above also plans on). A stored config equal to the
    // running one plans the same. Any other failure to read it is not
    // "nothing staged": the plan fails before any staged dry run.
    let n = Node::new("staged-same");
    let sha = files_need_a_reboot(&n);
    let (absent, _) = n.plan("w-1", &sha);
    n.state("persist-same-10.20.0.14", "");
    let (same, _) = n.plan("w-1", &sha);
    assert_eq!(same, absent, "a stored config equal to the running one");
    assert!(same.contains("patch machineconfig --mode=staged"), "{same}");

    let n = Node::new("staged-unreadable");
    let sha = files_need_a_reboot(&n);
    for words in [
        "error getting resource: rpc error: code = Unavailable desc = connection error",
        "error getting resource: rpc error: code = NotFound desc = resource MachineConfigs.config.talos.dev(config/v1alpha1@undefined) doesn't exist",
    ] {
        let o = n.run(&["--plan", "w-1", &sha], &[("STUB_PERSIST_ERROR", words)]);
        let out = text(&o);
        assert_eq!(o.status.code(), Some(1), "{out}");
        assert!(
            out.contains("could not read w-1's machine config persistent")
                && out.contains("nothing was applied"),
            "{out}"
        );
        assert!(!out.contains("reboot-node"), "{out}");
        assert!(
            !n.argv().contains("--mode=staged"),
            "no staged dry run: {}",
            n.argv()
        );
        assert!(!n.has("applied-10.20.0.14"), "{out}");
        no_credential(&out);
    }
}

#[test]
fn a_staged_plan_never_overwrites_an_unreadable_stored_config() {
    // The stored config repeats the seccomp key. Staging over a config
    // the checker cannot read could silently drop a pending change.
    let n = Node::new("staged-other");
    let sha = files_need_a_reboot(&n);
    n.state(
        "persist-10.20.0.14.yaml",
        &live_config(
            "w-1",
            "            defaultRuntimeSeccompProfileEnabled: false\n",
        ),
    );
    let o = n.run(&["--plan", "w-1", &sha], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains("could not verify the stored config"), "{out}");
    assert!(!out.contains("reboot-node"), "{out}");
    assert!(
        !n.argv().contains("--mode=staged"),
        "no staged dry run: {}",
        n.argv()
    );
    no_credential(&out);
}

#[test]
fn a_staged_plan_refuses_to_confirm_a_patch_with_other_stored_changes() {
    let n = Node::new("staged-drift");
    let sha = files_need_a_reboot(&n);
    let stored = live_with_seed(&GC_LIVE.replace("Percent: 50", "Percent: 90"), 1)
        .replace("id: v1alpha1", "id: persistent");
    n.state("persist-10.20.0.14.yaml", &stored);

    let o = n.run(&["--plan", "w-1", &sha], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains("stored differently"), "{out}");
    assert!(out.contains("imageGCHighThresholdPercent"), "{out}");
    assert!(!out.contains("already staged"), "{out}");
    assert!(!out.contains("reboot-node"), "{out}");
    assert!(!n.argv().contains("--mode=staged"), "{}", n.argv());
    no_credential(&out);
}

#[test]
fn a_staged_dry_run_must_only_add() {
    let n = Node::new("staged-minus");
    let sha = files_need_a_reboot(&n);
    n.state(
        "for-10.20.0.14-files.staged1",
        &dry_run(
            STAGED,
            &FILES_ONCE.replace("         hostname: w-1\n", "-        hostname: w-1\n"),
        ),
    );
    let o = n.run(&["--plan", "w-1", &sha], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains("additions only"), "{out}");
    // And a staged dry run must say it stages.
    n.state(
        "for-10.20.0.14-files.staged1",
        &dry_run(NO_REBOOT, FILES_ONCE),
    );
    let o = n.run(&["--plan", "w-1", &sha], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains("not 'Staged configuration"), "{out}");
}

#[test]
fn a_staged_apply_is_an_effect_only_when_stored_and_not_live() {
    // Stored nothing: not an effect.
    let n = Node::new("staged-noop");
    let sha = files_need_a_reboot(&n);
    let (_, hash) = n.plan("w-1", &sha);
    let o = n.run(&["w-1", &sha, &hash], &[("STUB_APPLY_NOOP", "1")]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(effect_lines(&out).is_empty(), "{out}");
    assert!(out.contains("NOT proven staged"), "{out}");
    // The running config moved too: a staged apply changes nothing live,
    // so this is not the act the passkey signed.
    let n = Node::new("staged-live");
    let sha = files_need_a_reboot(&n);
    let (_, hash) = n.plan("w-1", &sha);
    let o = n.run(&["w-1", &sha, &hash], &[("STUB_STAGED_LIVE", "1")]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(effect_lines(&out).is_empty(), "{out}");
    assert!(out.contains("the running config"), "{out}");
    no_credential(&out);
}

// ----------------------------------------------------------------- verbs

#[test]
fn the_verb_files_bound_what_a_packet_can_ask() {
    let w = verb("node-converge");
    let p = verb("plan-a-node-converge");
    for (name, v) in [("node-converge", &w), ("plan-a-node-converge", &p)] {
        assert_eq!(v["hosts"], json!(["forge"]), "{name} serves the forge only");
        assert_eq!(v["argv"][0], SCRIPT, "{name}");
        assert!(
            v["timeout"].as_u64().is_some(),
            "{name} declares its timeout"
        );
        assert_eq!(v["params"][0]["name"], "node", "{name}");
        assert_eq!(v["params"][1]["name"], "tree_sha", "{name}");
        assert_eq!(
            v["params"][1]["pattern"], "^[0-9a-f]{40}$",
            "{name}: a full commit, never an abbreviation"
        );
    }
    assert!(w["about"].as_str().unwrap_or_default().contains("MUTATING"));
    assert!(w["effect"].is_string(), "node-converge declares its effect");
    assert_eq!(w["requires_approval"], true);
    assert_eq!(w["plan_verb"], "plan-a-node-converge");
    assert_eq!(w["approvers"], json!(["emp-david"]));
    assert_eq!(w["argv"], json!([SCRIPT, "{1}", "{2}", "{3}"]));
    assert!(!p["about"].as_str().unwrap_or_default().contains("MUTATING"));
    assert_eq!(p["argv"], json!([SCRIPT, "--plan", "{1}", "{2}"]));
}
