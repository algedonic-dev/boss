//! The ops verb `prove-gate-volume` (`infra/forge/prove-gate-volume.sh`,
//! backlog ae59464b) and the Job it applies,
//! `infra/gate-runner/gate-volume-proof.yaml`.
//!
//! WHY. `infra/gate-runner/run.sh`'s gate-disk guard refuses every gate
//! whose runs directory carries no `/gate-runs/.gate-volume` — the marker
//! a proof Job writes once it has shown the claim `gate` is the gate disk
//! and not the install disk's EPHEMERAL. The only proof ever run (backlog
//! 52ea56ac, 2026-09-30, Job gate-volume-proof-4dss4 on w-1) was made by
//! hand from a run and is not in the tree, so a fresh gate volume — the
//! move of w-1's gate volume onto a Micron 7400 PRO David ordered on
//! 2026-11-07 — would stop every gate with no door to start them again.
//! This is that door, as data plus one script:
//!
//! - the Job is a FILE, and these tests hold it to what run.sh reads: the
//!   claim and its two mounts, the identity, the image, and the three
//!   paths the guard compares (the runs directory, the seed, the file on
//!   EPHEMERAL) — each read out of run.sh and gate-runner.yaml, never
//!   typed here, so the proof cannot prove a layout the gate does not use;
//! - the Job's own script refuses, writing no marker, when the seed and
//!   the runs directory are two filesystems or the runs directory is
//!   EPHEMERAL's — run here for real against scratch directories;
//! - the verb's script, against a stub cluster behind ops_kubectl, bounds
//!   the node the way every node verb does, refuses an unbound claim, a
//!   gate in flight and a proof still running, removes a FINISHED previous
//!   proof only after printing its whole log and only by its uid, prints
//!   the new Job's whole log, and prints its effect line only when the Job
//!   completed AND its log reads the marker back naming the node and the
//!   gate disk. (The removal exists because every Job here keeps its
//!   finished history an hour — every_job_bounds_its_finished_history.rs
//!   — and a retry must not wait that long with every gate stopped.)
//! - the node's claim and disk kind are its `[[station.gate_hosts]]` row
//!   in gates.toml (design f0a10a23 D1, backlog 739d417d), read by the
//!   verb and never a parameter: a `dedicated` host (w-1's own gate
//!   drive) is proven OFF the node's EPHEMERAL, a `shared-scratch` host
//!   (w-4's directory on its build scratch, David's option A of
//!   2026-12-09) is proven ON it, and the marker names the kind it
//!   proved — the input run.sh's shared-scratch guard needs (review
//!   04c0bcca F2). A node with no row is refused before any door opens.
//!
//! Nothing here reaches a cluster.

use boss_testing::path_stub::PathStub;
use boss_testing::{repo_root, scratch_dir, write_exec, write_file};
use serde::Deserialize;
use serde_json::{Value, json};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const SCRIPT: &str = "infra/forge/prove-gate-volume.sh";
const MANIFEST: &str = "infra/gate-runner/gate-volume-proof.yaml";
const RUNNER: &str = "infra/gate-runner/gate-runner.yaml";
const RUN_SH: &str = "infra/gate-runner/run.sh";
const GATES: &str = "infra/platform/stations/gates.toml";
const VERB: &str = "prove-gate-volume";

/// One `[[station.gate_hosts]]` row: (node, claim, disk), read out of
/// gates.toml as the seed loader reads it, never typed here.
fn gate_hosts() -> Vec<(String, String, String)> {
    let text = std::fs::read_to_string(repo_root().join(GATES)).expect("gates.toml");
    let doc: toml::Value = toml::from_str(&text).expect("gates.toml parses");
    doc.get("station")
        .and_then(toml::Value::as_array)
        .cloned()
        .unwrap_or_default()
        .iter()
        .flat_map(|s| {
            s.get("gate_hosts")
                .and_then(toml::Value::as_array)
                .cloned()
                .unwrap_or_default()
        })
        .map(|h| {
            let field = |k: &str| {
                h.get(k)
                    .and_then(toml::Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            };
            (field("node"), field("claim"), field("disk"))
        })
        .collect()
}

/// The gate host row of `node`, which the tree declares.
fn gate_host(node: &str) -> (String, String) {
    gate_hosts()
        .into_iter()
        .find(|(n, _, _)| n == node)
        .map(|(_, claim, disk)| (claim, disk))
        .unwrap_or_else(|| panic!("{GATES} declares a gate host row for {node}"))
}

// ------------------------------------------------------------ the manifest

fn documents(rel: &str) -> Vec<Value> {
    let text = std::fs::read_to_string(repo_root().join(rel))
        .unwrap_or_else(|e| panic!("read {rel}: {e}"));
    yaml_serde::Deserializer::from_str(&text)
        .map(|d| Value::deserialize(d).unwrap_or_else(|e| panic!("{rel} parses as YAML: {e}")))
        .collect()
}

fn the_job() -> Value {
    let docs = documents(MANIFEST);
    assert_eq!(docs.len(), 1, "{MANIFEST} declares exactly one object");
    docs.into_iter().next().expect("one document")
}

/// The gate runner's `gate` container (an init container since the
/// judged-init layout, a container before it) and its pod spec.
fn the_gate() -> (Value, Value) {
    let job = documents(RUNNER)
        .into_iter()
        .find(|d| d["kind"] == "Job")
        .unwrap_or_else(|| panic!("{RUNNER} declares the gate Job"));
    let pod = job["spec"]["template"]["spec"].clone();
    let gate = ["initContainers", "containers"]
        .iter()
        .flat_map(|k| pod[*k].as_array().cloned().unwrap_or_default())
        .find(|c| c["name"] == "gate")
        .unwrap_or_else(|| panic!("{RUNNER} has a container named gate"));
    (pod, gate)
}

/// The claim a pod spec mounts under the volume `name`.
fn claim_of(pod: &Value, name: &str) -> Value {
    pod["volumes"]
        .as_array()
        .and_then(|v| v.iter().find(|v| v["name"] == name))
        .map(|v| v["persistentVolumeClaim"]["claimName"].clone())
        .unwrap_or(Value::Null)
}

/// The mount of `path` in a container, as (volume, subPath).
fn mount_of(container: &Value, path: &str) -> Option<(String, String)> {
    container["volumeMounts"].as_array().and_then(|ms| {
        ms.iter().find(|m| m["mountPath"] == path).map(|m| {
            (
                m["name"].as_str().unwrap_or_default().to_string(),
                m["subPath"].as_str().unwrap_or_default().to_string(),
            )
        })
    })
}

/// run.sh's own call of the guard: the words after `gate_disk_guard`
/// on the line that runs it — `<GATE_DISK> <runs dir> <seed> <workspace>
/// <a file on EPHEMERAL> <POD_NAME>`.
fn the_guard_call() -> Vec<String> {
    let text = std::fs::read_to_string(repo_root().join(RUN_SH)).expect("run.sh");
    let line = text
        .lines()
        .find(|l| l.contains("GATE_DISK_REFUSAL=$(gate_disk_guard "))
        .expect("run.sh calls gate_disk_guard into GATE_DISK_REFUSAL");
    let args = line
        .split("gate_disk_guard ")
        .nth(1)
        .and_then(|r| r.split(')').next())
        .expect("the call's arguments");
    args.split_whitespace().map(str::to_string).collect()
}

fn the_proof_container() -> Value {
    let job = the_job();
    let cs = job["spec"]["template"]["spec"]["containers"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(cs.len(), 1, "the proof Job runs one container: {cs:?}");
    assert!(
        job["spec"]["template"]["spec"]["initContainers"].is_null(),
        "and no init container"
    );
    cs[0].clone()
}

/// The proof's own script, as the pod runs it: `bash -c <args[0]>`.
fn the_proof_script() -> String {
    let c = the_proof_container();
    assert_eq!(c["command"], json!(["/bin/bash", "-c"]), "{c}");
    let args = c["args"].as_array().cloned().unwrap_or_default();
    assert_eq!(args.len(), 1, "one script argument");
    args[0].as_str().expect("the script is text").to_string()
}

#[test]
fn the_proof_job_is_one_named_job_that_cleans_up_after_itself() {
    let job = the_job();
    assert_eq!(job["apiVersion"], "batch/v1");
    assert_eq!(job["kind"], "Job");
    // A FIXED name, so the API server itself refuses a second proof while
    // one stands (AlreadyExists) — the verb's in-flight check is not the
    // only thing between two proofs writing one marker.
    assert_eq!(job["metadata"]["name"], "gate-volume-proof");
    assert!(job["metadata"]["generateName"].is_null());
    assert_eq!(job["metadata"]["namespace"], "boss-dev");
    assert_eq!(job["spec"]["backoffLimit"], 0, "one attempt, never retried");
    assert!(
        job["spec"]["activeDeadlineSeconds"]
            .as_u64()
            .is_some_and(|s| s > 0 && s <= 600),
        "a bounded deadline: {}",
        job["spec"]["activeDeadlineSeconds"]
    );
    // A finished proof removes itself, an hour on (the tree's floor for a
    // Job's finished history); the verb removes it sooner, after capture.
    assert!(
        job["spec"]["ttlSecondsAfterFinished"]
            .as_u64()
            .is_some_and(|s| s == 3600),
        "a finished proof removes itself in an hour: {}",
        job["spec"]["ttlSecondsAfterFinished"]
    );
    let pod = &job["spec"]["template"]["spec"];
    assert_eq!(pod["restartPolicy"], "Never");
    assert_eq!(pod["automountServiceAccountToken"], false);
}

#[test]
fn the_proof_mounts_the_gate_claim_the_way_the_gate_does() {
    let (gate_pod, gate) = the_gate();
    let job = the_job();
    let pod = &job["spec"]["template"]["spec"];
    let proof = the_proof_container();
    let call = the_guard_call();
    let (runs, seed) = (call[1].clone(), call[2].clone());
    assert_eq!(runs, "/gate-runs", "run.sh's guard reads {call:?}");
    for path in [&seed, &runs] {
        let want =
            mount_of(&gate, path).unwrap_or_else(|| panic!("the gate container mounts {path}"));
        let have = mount_of(&proof, path)
            .unwrap_or_else(|| panic!("the proof mounts {path}, which run.sh's guard reads"));
        assert_eq!(have, want, "{path}: the proof mounts what the gate mounts");
        // The claim is the NODE's (design f0a10a23 D1): the verb fills it
        // from the node's gate host row, so the proof mounts the claim a
        // gate on that node mounts — and the claim gate-runner.yaml names
        // is a gate host's.
        assert_eq!(
            claim_of(pod, &have.0),
            json!("$GATE_PROOF_CLAIM"),
            "{path}: the node's claim, substituted at apply"
        );
        let gate_claim = claim_of(&gate_pod, &want.0);
        assert!(
            gate_hosts()
                .iter()
                .any(|(_, claim, _)| json!(claim) == gate_claim),
            "{path}: the gate's claim {gate_claim} is a gate host's in {GATES}: {:?}",
            gate_hosts()
        );
    }
    // ONLY those two: no workspace, no other volume to write.
    let mounts = proof["volumeMounts"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(mounts.len(), 2, "{mounts:?}");
    assert_eq!(pod["volumes"].as_array().map(Vec::len), Some(1), "{pod}");
}

#[test]
fn the_proof_runs_as_the_gate_runs() {
    let (gate_pod, gate) = the_gate();
    let job = the_job();
    let pod = &job["spec"]["template"]["spec"];
    let proof = the_proof_container();
    for key in ["runAsUser", "runAsGroup"] {
        assert_eq!(
            proof["securityContext"][key], gate["securityContext"][key],
            "{key}: the proof writes as the gate writes"
        );
    }
    assert_eq!(proof["securityContext"]["runAsUser"], 65534);
    assert_eq!(proof["securityContext"]["runAsGroup"], 1500);
    assert_eq!(
        pod["securityContext"]["fsGroup"],
        gate_pod["securityContext"]["fsGroup"]
    );
    assert_eq!(pod["securityContext"]["fsGroup"], 1500);
    // The restricted profile, met as the gate meets it.
    assert_eq!(pod["securityContext"]["runAsNonRoot"], true);
    assert_eq!(
        pod["securityContext"]["seccompProfile"]["type"],
        "RuntimeDefault"
    );
    assert_eq!(proof["securityContext"]["allowPrivilegeEscalation"], false);
    assert_eq!(
        proof["securityContext"]["capabilities"]["drop"],
        json!(["ALL"])
    );
    // The gate's own image: resident on the build node, GNU cp with
    // --reflink, and it moves when the gate's does (CLAUDE.md §9a). It is
    // NOT written here a second time: the verb fills $GATE_PROOF_IMAGE
    // from the gate container's line at apply, so the digest lives once
    // (backlog dafb35b4 moved that line from a tag to a digest, and the
    // copy that stood here was left behind — gate-run a3ecb22d, red).
    // prove_gate_volume_applies_the_tree_s_job_… holds what the verb
    // sends to the gate's image as this file's YAML parse reads it.
    assert_eq!(
        proof["image"], "$GATE_PROOF_IMAGE",
        "the proof's image is the gate's, substituted at apply — never a copy"
    );
    assert!(
        gate["image"].as_str().is_some_and(|i| !i.is_empty()),
        "{RUNNER}: the gate container names an image: {gate}"
    );
    assert_eq!(pod["imagePullSecrets"], gate_pod["imagePullSecrets"]);
}

#[test]
fn the_proof_is_pinned_to_the_node_the_verb_names_and_never_a_control_plane() {
    let job = the_job();
    let terms = job["spec"]["template"]["spec"]["affinity"]["nodeAffinity"]
        ["requiredDuringSchedulingIgnoredDuringExecution"]["nodeSelectorTerms"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(terms.len(), 1, "one term, so both expressions must hold");
    let exprs = terms[0]["matchExpressions"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        exprs.contains(&json!({"key": "kubernetes.io/hostname", "operator": "In", "values": ["$GATE_PROOF_NODE"]})),
        "the node is the verb's, substituted at apply: {exprs:?}"
    );
    assert!(
        exprs.contains(
            &json!({"key": "node-role.kubernetes.io/control-plane", "operator": "DoesNotExist"})
        ),
        "never a control plane: {exprs:?}"
    );
    let text = std::fs::read_to_string(repo_root().join(MANIFEST)).expect("manifest");
    let code: Vec<&str> = text
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .collect();
    assert_eq!(
        code.iter()
            .filter(|l| l.contains("$GATE_PROOF_NODE"))
            .count(),
        1,
        "the node placeholder is the verb's one substitution from a caller"
    );
    assert_eq!(
        code.iter()
            .filter(|l| l.contains("$GATE_PROOF_IMAGE"))
            .count(),
        1,
        "the image placeholder is the other, filled from the gate's line"
    );
    // And the node's claim and disk kind, filled from its gate host row
    // in gates.toml — the kind's one home (CLAUDE.md §9a), never a
    // parameter a packet could set.
    for placeholder in ["$GATE_PROOF_CLAIM", "$GATE_PROOF_DISK"] {
        assert_eq!(
            code.iter().filter(|l| l.contains(placeholder)).count(),
            1,
            "{placeholder}: one code line, filled from the node's gate host row"
        );
    }
}

#[test]
fn the_proof_takes_its_disk_kind_from_the_job_and_writes_it_into_the_marker() {
    let proof = the_proof_container();
    let env = proof["env"].as_array().cloned().unwrap_or_default();
    assert!(
        env.contains(&json!({"name": "GATE_HOST_DISK", "value": "$GATE_PROOF_DISK"})),
        "the disk kind reaches the pod as GATE_HOST_DISK, filled at apply: {env:?}"
    );
    let script = the_proof_script();
    assert!(
        script
            .lines()
            .any(|l| l.trim() == "DISK=\"${GATE_HOST_DISK:-}\""),
        "the proof reads its disk kind with no default — an unset kind is refused"
    );
    let marker = script
        .lines()
        .find(|l| l.trim().starts_with("line=\"proven "))
        .expect("the marker line");
    assert!(
        marker.contains(" node=$NODE disk=$DISK device=$d_r "),
        "the marker names the disk kind it proved: {marker}"
    );
}

#[test]
fn the_proof_writes_the_marker_run_sh_reads_and_compares_what_it_compares() {
    let call = the_guard_call();
    let runsh = std::fs::read_to_string(repo_root().join(RUN_SH)).expect("run.sh");
    assert!(
        runsh.contains("[ ! -f \"$2/.gate-volume\" ]"),
        "run.sh's guard reads the marker as <runs dir>/.gate-volume"
    );
    let script = the_proof_script();
    for (var, want) in [
        ("SEED", &call[2]),
        ("RUNS", &call[1]),
        ("EPHEMERAL", &call[4]),
    ] {
        let line = format!("{var}=\"${{PROOF_{var}:-{want}}}\"");
        assert!(
            script.lines().any(|l| l.trim() == line),
            "the proof's {var} defaults to run.sh's {want}: wanted the line {line:?}"
        );
    }
    assert!(
        script
            .lines()
            .any(|l| l.trim() == "MARKER=\"$RUNS/.gate-volume\""),
        "the marker is <runs dir>/.gate-volume, as run.sh reads it"
    );
    // The order is the proof: devices, then the write, the reflink and the
    // compare, and the marker only after all three.
    let at = |needle: &str| {
        script
            .find(needle)
            .unwrap_or_else(|| panic!("the proof script carries {needle:?}"))
    };
    let devices = at("stat -c %d \"$EPHEMERAL\"");
    let reflink = at("cp --reflink=always");
    let compare = at("cmp ");
    let marker = at("mv -f \"$MARKER.$POD\" \"$MARKER\"");
    assert!(devices < reflink && reflink < compare && compare < marker);
    assert!(script.contains("65534:1500"), "the identity is checked");
    assert!(script.contains("df "), "the df is printed");
}

/// Run the proof's own script with its three paths moved to `seed`,
/// `runs` and `eph` (its PROOF_* seams), as a host of disk kind `disk`
/// (GATE_HOST_DISK, which the Job sets; None leaves it unset). Returns
/// the output.
fn run_proof(seed: &Path, runs: &Path, eph: &Path, disk: Option<&str>) -> Output {
    proof_command(seed, runs, eph, disk)
        .output()
        .expect("bash runs")
}

/// What [`run_proof`] runs, before it runs.
fn proof_command(seed: &Path, runs: &Path, eph: &Path, disk: Option<&str>) -> Command {
    let mut c = Command::new("bash");
    c.arg("-c")
        .arg(the_proof_script())
        .env("PROOF_SEED", seed)
        .env("PROOF_RUNS", runs)
        .env("PROOF_EPHEMERAL", eph)
        .env("NODE_NAME", "w-1")
        .env("POD_NAME", "gate-volume-proof-x7k2p")
        .env_remove("GATE_HOST_DISK");
    if let Some(d) = disk {
        c.env("GATE_HOST_DISK", d);
    }
    c
}

/// The identity the proof writes as, `uid:gid`, read off the Job — which
/// `the_proof_runs_as_the_gate_runs` holds to the gate's.
fn the_gate_identity() -> String {
    let c = the_proof_container();
    let id = |k: &str| c["securityContext"][k].as_u64().expect(k);
    format!("{}:{}", id("runAsUser"), id("runAsGroup"))
}

/// Who owns a file THIS process writes in `dir`, as `uid:gid` — the fact
/// the proof judges, measured rather than assumed. The tests run as the
/// gate's uid on the cluster and as the runner's own account on the
/// public mirror's gate, where assuming the former kept every publish
/// red (backlog 5490e211, 2026-12-16).
fn owner_written_in(dir: &Path) -> String {
    let probe = dir.join("who-owns-what-i-write");
    write_file(&probe, "");
    let m = std::fs::metadata(&probe).expect("the file just written");
    format!("{}:{}", m.uid(), m.gid())
}

/// The refusals the proof printed.
fn refusals(out: &str) -> Vec<&str> {
    out.lines().filter(|l| l.contains("REFUSED — ")).collect()
}

/// A shared-scratch proof whose devices and owner both passed: what
/// follows is the reflink, which this box's scratch filesystem may or
/// may not do — so this holds whichever it answers to its own words, and
/// never a refusal on the devices or the owner.
fn assert_judged_by_the_reflink(o: &Output, runs: &Path) {
    let out = text(o);
    if o.status.success() {
        assert!(out.contains("PROOF-OK"), "{out}");
        let marker = std::fs::read_to_string(runs.join(".gate-volume")).expect("the marker");
        assert!(
            marker.contains(" node=w-1 disk=shared-scratch device="),
            "the marker names the kind it proved: {marker}"
        );
    } else {
        let refusals = refusals(&out);
        assert!(
            refusals.len() == 1 && refusals[0].contains("cp --reflink=always from"),
            "the devices and the owner passed, and the only refusal left is the reflink's: {out}"
        );
        assert!(!runs.join(".gate-volume").exists(), "no marker: {out}");
    }
}

/// A proof whose file came out owned by `owner`, not the gate: refused,
/// in those words and no others, before the reflink, leaving nothing.
fn assert_refused_for_its_owner(o: &Output, seed: &Path, runs: &Path, owner: &str) {
    let out = text(o);
    let want = format!("was written as {owner}, not {}", the_gate_identity());
    let refusals = refusals(&out);
    assert!(!o.status.success(), "{owner}: {out}");
    assert!(
        refusals.len() == 1 && refusals[0].contains(&want),
        "the one refusal is the owner's ({want:?}): {out}"
    );
    assert!(!out.contains("PROOF-OK"), "{owner}: {out}");
    assert_eq!(
        entries(seed) + entries(runs),
        0,
        "{owner}: no marker, and the file it wrote is gone: {out}"
    );
}

/// Entries in `dir`, so a test can say nothing was written there.
fn entries(dir: &Path) -> usize {
    std::fs::read_dir(dir).expect("read dir").count()
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

#[test]
fn the_proof_refuses_the_install_disk_and_writes_no_marker() {
    // Seed, runs and the "EPHEMERAL" file all on one filesystem: what a
    // node without its gate disk looks like, the empty mountpoint on
    // EPHEMERAL bound in by the local PV.
    let dir = scratch_dir("proof-on-ephemeral");
    let (seed, runs) = (dir.join("seed"), dir.join("runs"));
    std::fs::create_dir_all(&seed).expect("seed");
    std::fs::create_dir_all(&runs).expect("runs");
    write_file(&dir.join("hosts"), "127.0.0.1 localhost\n");
    let o = run_proof(&seed, &runs, &dir.join("hosts"), Some("dedicated"));
    let out = text(&o);
    assert!(!o.status.success(), "{out}");
    assert!(out.contains("gate-volume-proof: REFUSED"), "{out}");
    assert!(out.contains("EPHEMERAL"), "{out}");
    assert!(!out.contains("PROOF-OK"), "{out}");
    assert!(!runs.join(".gate-volume").exists(), "no marker: {out}");
    assert_eq!(
        std::fs::read_dir(&seed).expect("seed").count()
            + std::fs::read_dir(&runs).expect("runs").count(),
        0,
        "nothing written before the devices were compared: {out}"
    );
}

#[test]
fn the_proof_refuses_a_seed_and_runs_on_two_filesystems() {
    // /proc is another device than any scratch directory.
    let dir = scratch_dir("proof-two-filesystems");
    let runs = dir.join("runs");
    std::fs::create_dir_all(&runs).expect("runs");
    for disk in ["dedicated", "shared-scratch"] {
        let o = run_proof(
            Path::new("/proc/self"),
            &runs,
            Path::new("/proc/version"),
            Some(disk),
        );
        let out = text(&o);
        assert!(!o.status.success(), "{disk}: {out}");
        assert!(out.contains("gate-volume-proof: REFUSED"), "{disk}: {out}");
        assert!(out.contains("different filesystems"), "{disk}: {out}");
        assert!(
            !runs.join(".gate-volume").exists(),
            "{disk}: no marker: {out}"
        );
    }
}

#[test]
fn a_proof_with_no_disk_kind_or_an_unknown_one_refuses_before_writing() {
    // The kind is the node's gate host row's, filled in by the verb; a
    // pod that reached its script without one, or with a kind this proof
    // does not know how to judge, proves nothing and writes nothing.
    for disk in [None, Some(""), Some("spinning")] {
        let dir = scratch_dir("proof-no-disk-kind");
        let (seed, runs) = (dir.join("seed"), dir.join("runs"));
        std::fs::create_dir_all(&seed).expect("seed");
        std::fs::create_dir_all(&runs).expect("runs");
        let o = run_proof(&seed, &runs, Path::new("/proc/version"), disk);
        let out = text(&o);
        assert!(!o.status.success(), "{disk:?}: {out}");
        assert!(
            out.contains("gate-volume-proof: REFUSED"),
            "{disk:?}: {out}"
        );
        assert!(out.contains("GATE_HOST_DISK"), "{disk:?}: names it: {out}");
        assert_eq!(
            entries(&seed) + entries(&runs),
            0,
            "{disk:?}: nothing written: {out}"
        );
    }
}

#[test]
fn a_shared_scratch_proof_refuses_a_runs_directory_off_the_node_s_scratch() {
    // A shared-scratch host's gate directory lives ON the node's scratch
    // filesystem (w-4's EPHEMERAL, David's option A of 2026-12-09), so the
    // dedicated host's refusal inverts: a runs directory on ANOTHER
    // device than EPHEMERAL is some other disk, and is refused, writing
    // nothing. /proc/version stands in for an EPHEMERAL elsewhere.
    let dir = scratch_dir("proof-scratch-off-scratch");
    let (seed, runs) = (dir.join("seed"), dir.join("runs"));
    std::fs::create_dir_all(&seed).expect("seed");
    std::fs::create_dir_all(&runs).expect("runs");
    let o = run_proof(
        &seed,
        &runs,
        Path::new("/proc/version"),
        Some("shared-scratch"),
    );
    let out = text(&o);
    assert!(!o.status.success(), "{out}");
    assert!(out.contains("gate-volume-proof: REFUSED"), "{out}");
    assert!(
        out.contains("not on the node's scratch filesystem"),
        "it says where a shared-scratch directory belongs: {out}"
    );
    assert!(!out.contains("PROOF-OK"), "{out}");
    assert_eq!(
        entries(&seed) + entries(&runs),
        0,
        "nothing written before the devices were compared: {out}"
    );
}

#[test]
fn a_shared_scratch_proof_takes_the_node_s_scratch_and_names_its_kind() {
    // Seed, runs and EPHEMERAL on one filesystem: refused for a dedicated
    // host (the_proof_refuses_the_install_disk_and_writes_no_marker), and
    // exactly what a shared-scratch host's directory is. The device
    // judgement passes; what follows depends on who runs this test. The
    // gate's identity reaches the reflink; anyone else must be refused
    // for the owner, and that refusal is taken ONLY when this process
    // really does not write as the gate.
    let dir = scratch_dir("proof-on-scratch");
    let (seed, runs) = (dir.join("seed"), dir.join("runs"));
    std::fs::create_dir_all(&seed).expect("seed");
    std::fs::create_dir_all(&runs).expect("runs");
    write_file(&dir.join("hosts"), "127.0.0.1 localhost\n");
    let owner = owner_written_in(&dir);
    let o = run_proof(&seed, &runs, &dir.join("hosts"), Some("shared-scratch"));
    if owner == the_gate_identity() {
        assert_judged_by_the_reflink(&o, &runs);
    } else {
        assert_refused_for_its_owner(&o, &seed, &runs, &owner);
    }
}

#[test]
fn the_proof_refuses_every_owner_but_the_gate_s_whoever_runs_this_test() {
    // The test above takes one side of the owner check, whichever its own
    // uid is, so on our gate nothing refused a wrong owner and on the
    // mirror's nothing passed a right one. Here the script's one owner
    // read is answered by a stub and every other `stat` is the real one:
    // the gate's identity goes on to the reflink, and an owner wrong in
    // the uid, the gid or both is refused — on any host.
    let gate = the_gate_identity();
    let (uid, gid) = gate.split_once(':').expect("uid:gid");
    for owner in [
        gate.clone(),
        format!("{uid}:127"),
        format!("1001:{gid}"),
        "0:0".to_string(),
    ] {
        let dir = scratch_dir("proof-owner");
        let (seed, runs) = (dir.join("seed"), dir.join("runs"));
        std::fs::create_dir_all(&seed).expect("seed");
        std::fs::create_dir_all(&runs).expect("runs");
        write_file(&dir.join("hosts"), "127.0.0.1 localhost\n");
        let stubs = PathStub::new(&dir);
        stubs.stub(
            "stat",
            "if [ \"$1 $2\" = '-c %u:%g' ]; then stub_log \"$@\"; printf '%s\\n' \"$PROOF_TEST_OWNER\"; exit 0; fi\n\
             exec \"$(stub_real stat)\" \"$@\"\n",
        );
        let mut c = proof_command(&seed, &runs, &dir.join("hosts"), Some("shared-scratch"));
        let o = stubs
            .wire(&mut c)
            .env("PROOF_TEST_OWNER", &owner)
            .output()
            .expect("bash runs");
        assert_eq!(
            stubs.calls().lines().count(),
            1,
            "{owner}: the script read the owner once, from the stub: {}{}",
            stubs.calls(),
            text(&o)
        );
        if owner == gate {
            assert_judged_by_the_reflink(&o, &runs);
        } else {
            assert_refused_for_its_owner(&o, &seed, &runs, &owner);
        }
    }
}

// ------------------------------------------------------------- the verb

/// The stand-in behind ops_kubectl's `sudo docker run … kubectl
/// --kubeconfig=/kc`. State under $STUB_STATE: `ip-<node>` its
/// InternalIP, `cp-<node>` a control-plane label, `unsched-<node>`
/// cordoned, `pvc.json` the claim (absent answers nothing, as
/// --ignore-not-found does), `pv.json` its volume, `pods.json` the
/// namespace's pods, `gatejobs.json` its gate-runner Jobs, `job.json` the
/// proof Job (made by the create, or planted), `sent.yaml` what the create
/// was handed on stdin, `polls` how often the made Job was read.
/// STUB_SCENARIO is the proof's life: ok | refused | deadline | othernode |
/// ephemeral | offscratch | nomarker. STUB_RAN_ON: the node its pod ran on
/// (w-1). STUB_NODE and STUB_DISK: the node and disk kind the log proves
/// (w-1, dedicated; a shared-scratch log reads its runs directory on
/// EPHEMERAL's device), STUB_MARKER_DISK the kind its marker names (the
/// log's). The claim answered is whichever `pvc.json` names.
/// STUB_DELETE is the delete of a planted previous proof (uid ...aa, whose
/// one pod is gate-volume-proof-old11): ok | refuse (a precondition
/// failure) | noop (answers success, removes nothing); any delete whose
/// body's preconditions.uid is not the standing Job's is refused too.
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
log_ok() {
    dev_runs=66310; node="${STUB_NODE:-w-1}"; disk="${STUB_DISK:-dedicated}"
    [ "$disk" = shared-scratch ] && dev_runs=66308
    [ "$scenario" = ephemeral ] && dev_runs=66308
    [ "$scenario" = offscratch ] && dev_runs=66310
    printf 'gate-volume-proof: running as uid 65534 gid 1500 on node %s, pod gate-volume-proof-x7k2p\n' "$node"
    [ "$scenario" = othernode ] && node=w-2
    printf 'gate-volume-proof: devices gate-seed=%s gate-runs=%s etc-hosts(EPHEMERAL)=66308\n' "$dev_runs" "$dev_runs"
    printf 'gate-volume-proof: filesystem xfs on /dev/nvme2n1\n'
    printf 'gate-volume-proof: df: Filesystem      Size  Used Avail Use%% Mounted on\n'
    printf 'gate-volume-proof: df: /dev/nvme2n1    3.5T   25G  3.5T   1%% /gate-seed\n'
    printf 'gate-volume-proof: df: /dev/nvme2n1    3.5T   25G  3.5T   1%% /gate-runs\n'
    printf 'gate-volume-proof: PROOF-OK: wrote as 65534:1500, cp --reflink=always seed to runs succeeded, cmp equal, marker written\n'
    [ "$scenario" = nomarker ] && return 0
    printf 'gate-volume-proof: marker /gate-runs/.gate-volume reads: proven 2026-11-07T03:00:00Z node=%s disk=%s device=%s fstype=xfs source=/dev/nvme2n1 pod=gate-volume-proof-x7k2p\n' "$node" "${STUB_MARKER_DISK:-$disk}" "$dev_runs"
}
log_refused() {
    printf 'gate-volume-proof: running as uid 65534 gid 1500 on node w-1, pod gate-volume-proof-x7k2p\n'
    printf 'gate-volume-proof: devices gate-seed=66308 gate-runs=66308 etc-hosts(EPHEMERAL)=66308\n'
    printf 'gate-volume-proof: REFUSED — /gate-runs is on the same filesystem as /etc/hosts (device 66308)\n'
    printf 'gate-volume-proof: no marker was written\n'
}
node_json() {
    n="$1"
    [ -f "$S/ip-$n" ] || { echo "Error from server (NotFound): nodes \"$n\" not found" >&2; exit 1; }
    labels='"kubernetes.io/hostname":"'"$n"'"'
    [ -f "$S/cp-$n" ] && labels="$labels"',"node-role.kubernetes.io/control-plane":""'
    spec='{}'
    [ -f "$S/unsched-$n" ] && spec='{"unschedulable":true}'
    printf '{"kind":"Node","metadata":{"name":"%s","labels":{%s}},"spec":%s,"status":{"addresses":[{"type":"InternalIP","address":"%s"}]}}\n' "$n" "$labels" "$spec" "$(cat "$S/ip-$n")"
}
finished() { [ "$polls" -gt 1 ]; }
case "$1" in
get)
    case "$2" in
    node) node_json "$3"; exit 0 ;;
    pvc)
        [ -f "$S/pvc.json" ] && [ "$(jq -r .metadata.name "$S/pvc.json")" = "$3" ] && cat "$S/pvc.json"; exit 0 ;;
    pv)
        [ -f "$S/pv.json" ] && [ "$(jq -r .metadata.name "$S/pv.json")" = "$3" ] && cat "$S/pv.json"; exit 0 ;;
    jobs)
        case "$*" in *"-l app=gate-runner"*) ;; *) echo "stub: jobs by another selector: $*" >&2; exit 2 ;; esac
        printf '{"kind":"List","items":%s}\n' "$(cat "$S/gatejobs.json" 2>/dev/null || echo '[]')"; exit 0 ;;
    job)
        [ "$3" = gate-volume-proof ] || { echo "stub: get job $3" >&2; exit 2; }
        [ -f "$S/job.json" ] || exit 0
        if [ -f "$S/made" ]; then
            polls=$((polls + 1)); echo "$polls" > "$S/polls"
            cond='[]'
            if finished; then
                case "$scenario" in
                refused) cond='[{"type":"Failed","status":"True","reason":"BackoffLimitExceeded","message":"Job has reached the specified backoff limit"}]' ;;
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
        *"-l batch.kubernetes.io/controller-uid=6f1e9b99-0000-4000-8000-0000000000aa "*)
            # The planted previous proof's one pod, finished.
            printf '{"kind":"List","items":[{"metadata":{"name":"gate-volume-proof-old11","creationTimestamp":"2026-11-07T02:40:00Z"},"spec":{"nodeName":"w-1"},"status":{"phase":"Failed","containerStatuses":[{"name":"proof","state":{"terminated":{"exitCode":1}}}]}}]}\n'
            exit 0 ;;
        *"-l batch.kubernetes.io/controller-uid=6f1e9b99-0000-4000-8000-0000000000ae "*)
            on="${STUB_RAN_ON:-w-1}"
            if [ "$scenario" = deadline ]; then items='[]'
            elif ! finished; then items='[{"metadata":{"name":"gate-volume-proof-x7k2p"},"spec":{"nodeName":"'"$on"'"},"status":{"phase":"Running"}}]'
            else
                ec=0; ph=Succeeded
                [ "$scenario" = refused ] && { ec=1; ph=Failed; }
                items='[{"metadata":{"name":"gate-volume-proof-x7k2p","creationTimestamp":"2026-11-07T03:00:00Z"},"spec":{"nodeName":"'"$on"'"},"status":{"phase":"'"$ph"'","containerStatuses":[{"name":"proof","state":{"terminated":{"exitCode":'"$ec"'}}}]}}]'
            fi
            printf '{"kind":"List","items":%s}\n' "$items"; exit 0 ;;
        *" -l "*) echo "stub: pods by another selector: $*" >&2; exit 2 ;;
        *) printf '{"kind":"List","items":%s}\n' "$(cat "$S/pods.json" 2>/dev/null || echo '[]')"; exit 0 ;;
        esac ;;
    esac ;;
create)
    case "$*" in
    "create -f - -n boss-dev -o json "*) ;;
    *) echo "stub: a create that is not the manifest on stdin into boss-dev: $*" >&2; exit 2 ;;
    esac
    cat > "$S/sent.yaml"
    if [ -f "$S/job.json" ]; then
        echo 'Error from server (AlreadyExists): error when creating "STDIN": jobs.batch "gate-volume-proof" already exists' >&2
        exit 1
    fi
    printf '{"kind":"Job","metadata":{"name":"gate-volume-proof","namespace":"boss-dev","uid":"6f1e9b99-0000-4000-8000-0000000000ae"},"status":{}}\n' > "$S/job.json"
    touch "$S/made"
    cat "$S/job.json"; exit 0 ;;
logs)
    if [ "$2" = gate-volume-proof-old11 ]; then
        printf 'gate-volume-proof: REFUSED — an earlier attempt, before the volume was provisioned\n'
        exit 0
    fi
    [ "$2" = gate-volume-proof-x7k2p ] || { echo "stub: logs of $2" >&2; exit 2; }
    case "$scenario" in
    refused) log_refused ;;
    *) log_ok ;;
    esac
    exit 0 ;;
delete)
    # Only the one Job, by its API path, with the uid precondition read
    # from the body on stdin. STUB_DELETE: ok | refuse | noop.
    case "$*" in
    "delete --raw /apis/batch/v1/namespaces/boss-dev/jobs/gate-volume-proof -f - "*) ;;
    *) echo "stub: a delete that is not the proof Job by its path: $*" >&2; exit 2 ;;
    esac
    cat > "$S/delete-body.json"
    want=$(jq -r .metadata.uid "$S/job.json")
    have=$(jq -r .preconditions.uid "$S/delete-body.json")
    if [ "${STUB_DELETE:-ok}" = refuse ] || [ "$have" != "$want" ]; then
        echo "Error from server (Conflict): Operation cannot be fulfilled on jobs.batch \"gate-volume-proof\": Precondition failed: UID in precondition: $have, UID in object meta: $want" >&2
        exit 1
    fi
    [ "${STUB_DELETE:-ok}" = noop ] || rm -f "$S/job.json"
    echo '{"kind":"Status","status":"Success"}'
    exit 0 ;;
esac
echo "stub: unexpected kubectl call: $*" >&2
exit 2
"#;

struct Cluster {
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
            "prove_gate_volume_sh: no {tool} on this box — the gate image has it, and a \
             trust-boundary test that cannot run must fail, never pass by returning early"
        );
    }
}

impl Cluster {
    /// The estate of 2026-11-07: two control planes and two workers; the
    /// claim `gate` Bound to the local PV gate-w-1 on w-1; nothing
    /// running in boss-dev but the dev pod.
    fn new(name: &str) -> Self {
        needs_tools();
        let dir = scratch_dir(name);
        std::fs::create_dir_all(dir.join("bin")).expect("bin");
        std::fs::create_dir_all(dir.join("state")).expect("state");
        write_exec(&dir.join("bin/sudo"), STUB);
        // The script's wait sleeps between polls; here it returns at once.
        write_exec(&dir.join("bin/sleep"), "#!/bin/sh\nexit 0\n");
        let c = Cluster { dir };
        write_file(
            &c.dir.join("nodes.json"),
            &json!({"data": [
                node("forge", "10.20.0.15", "forge"),
                node("cp-1", "10.20.0.11", "talos-control-plane"),
                node("w-1", "10.20.0.14", "talos-worker"),
                node("w-2", "10.20.0.16", "talos-worker"),
                node("w-4", "10.20.0.18", "talos-worker"),
            ]})
            .to_string(),
        );
        for (n, ip) in [
            ("cp-1", "10.20.0.11"),
            ("w-1", "10.20.0.14"),
            ("w-2", "10.20.0.16"),
            ("w-4", "10.20.0.18"),
        ] {
            c.state(&format!("ip-{n}"), ip);
        }
        c.state("cp-cp-1", "");
        c.state(
            "pvc.json",
            &json!({"kind": "PersistentVolumeClaim",
                "metadata": {"name": "gate", "namespace": "boss-dev"},
                "spec": {"volumeName": "gate-w-1", "storageClassName": "gate-local"},
                "status": {"phase": "Bound"}})
            .to_string(),
        );
        c.state("pv.json", &pv_on("w-1").to_string());
        c.state(
            "pods.json",
            &json!([pod("boss-dev-858b849c4c-mz6gq", "Running", "work")]).to_string(),
        );
        c
    }

    fn state(&self, file: &str, body: &str) {
        write_file(&self.dir.join("state").join(file), body);
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.dir.join("state").join(file)).unwrap_or_default()
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        self.run_script(&repo_root().join(SCRIPT), args, env)
    }

    /// The verb from another checkout (a copy whose files a test changes).
    fn run_script(&self, script: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
        let path = format!(
            "{}:{}",
            self.dir.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut c = Command::new("bash");
        c.arg(script)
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

    fn created(&self) -> bool {
        self.calls().iter().any(|c| c.starts_with("create "))
    }
}

fn node(id: &str, address: &str, role: &str) -> Value {
    json!({
        "id": id, "label": id, "address": address, "role": role, "roles": [],
        "cpu": 4, "memory_gb": 15, "disk_gb": 100, "notes": null, "retired": false
    })
}

fn pv_on(node: &str) -> Value {
    local_pv("gate-w-1", "gate", "/var/mnt/gate", node)
}

/// A local PersistentVolume `name` at `path` on `node`, pre-bound to
/// boss-dev/`claim`.
fn local_pv(name: &str, claim: &str, path: &str, node: &str) -> Value {
    json!({"kind": "PersistentVolume",
        "metadata": {"name": name},
        "spec": {"local": {"path": path},
            "claimRef": {"namespace": "boss-dev", "name": claim},
            "nodeAffinity": {"required": {"nodeSelectorTerms": [{"matchExpressions": [
                {"key": "kubernetes.io/hostname", "operator": "In", "values": [node]}]}]}}},
        "status": {"phase": "Bound"}})
}

/// A pod of boss-dev in `phase`, mounting the claim `claim`.
fn pod(name: &str, phase: &str, claim: &str) -> Value {
    json!({"metadata": {"name": name, "namespace": "boss-dev"},
        "spec": {"nodeName": "w-1", "volumes": [{"name": "v", "persistentVolumeClaim": {"claimName": claim}}]},
        "status": {"phase": phase}})
}

/// A gate-runner Job of boss-dev whose pod template mounts the claim
/// `claim` (as gate-runner.yaml's does, beside its scratch volumes), with
/// `active` pods (0: admitted, no pod yet, or finished) and these status
/// conditions; none is unfinished.
fn gate_job(name: &str, claim: &str, active: u32, conditions: Value) -> Value {
    json!({"metadata": {"name": name, "namespace": "boss-dev", "labels": {"app": "gate-runner"}},
        "spec": {"template": {"spec": {"volumes": [
            {"name": "gate-tmp", "emptyDir": {}},
            {"name": "gate-seed", "persistentVolumeClaim": {"claimName": claim}}]}}},
        "status": {"active": active, "conditions": conditions}})
}

fn verb() -> Value {
    let p = repo_root().join(format!("infra/ops/verbs/{VERB}.json"));
    let body = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    serde_json::from_str(&body).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// The lines of `out` the verb's declared `effect` matches, judged by the
/// runner's own engine (jq's `test`).
fn effect_lines(out: &str) -> Vec<String> {
    let re = verb()["effect"]
        .as_str()
        .expect("prove-gate-volume declares an `effect`")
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

#[test]
fn prove_gate_volume_applies_the_tree_s_job_and_prints_its_log_and_the_effect() {
    let c = Cluster::new("prove-ok");
    let o = c.run(&["w-1"], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    // What the create was handed is the tree's manifest, the node filled
    // in and the image the gate container's — as gate-runner.yaml's YAML
    // parse reads it, not as the script's own read does, so the two reads
    // are held equal here (CLAUDE.md §9a).
    let (_, gate) = the_gate();
    let image = gate["image"].as_str().expect("the gate names an image");
    // The claim and disk kind are w-1's gate host row, as gates.toml's
    // TOML parse reads it (the verb's read is held equal to it here).
    let (claim, disk) = gate_host("w-1");
    let sent = c.read("sent.yaml");
    let want = std::fs::read_to_string(repo_root().join(MANIFEST))
        .expect("manifest")
        .replace("$GATE_PROOF_NODE", "w-1")
        .replace("$GATE_PROOF_IMAGE", image)
        .replace("$GATE_PROOF_CLAIM", &claim)
        .replace("$GATE_PROOF_DISK", &disk);
    assert_eq!(
        sent, want,
        "the tree's manifest, with only the node, the gate's image and the node's \
         gate host row substituted"
    );
    assert!(
        out.contains(&format!("runs in the gate's image {image}")),
        "the run names the image it applied:\n{out}"
    );
    assert!(
        out.contains(&format!(
            "gate host row w-1 (claim {claim}, disk {disk}) in {GATES}"
        )),
        "the run names the row it read:\n{out}"
    );
    assert!(
        c.calls()
            .iter()
            .any(|l| l.starts_with(&format!("get pvc {claim} "))),
        "the claim read is the row's: {:?}",
        c.calls()
    );
    // The whole log, every line.
    for line in [
        "gate-volume-proof: devices gate-seed=66310 gate-runs=66310 etc-hosts(EPHEMERAL)=66308",
        "gate-volume-proof: df: /dev/nvme2n1    3.5T   25G  3.5T   1% /gate-runs",
        "gate-volume-proof: PROOF-OK: wrote as 65534:1500, cp --reflink=always seed to runs succeeded, cmp equal, marker written",
    ] {
        assert!(
            out.contains(line),
            "the whole log is printed — missing {line:?}:\n{out}"
        );
    }
    let hits = effect_lines(&out);
    assert_eq!(hits.len(), 1, "exactly one effect line:\n{out}");
    assert!(
        hits[0].starts_with(
            "prove-gate-volume: PROVEN w-1 device 66310 marker /gate-runs/.gate-volume"
        ),
        "{hits:?}"
    );
    // One create, and no delete: a finished proof removes itself.
    assert_eq!(
        c.calls()
            .iter()
            .filter(|l| l.starts_with("create "))
            .count(),
        1
    );
    assert!(
        !c.calls().iter().any(|l| l.starts_with("delete ")),
        "{:?}",
        c.calls()
    );
}

#[test]
fn prove_gate_volume_refuses_a_claim_that_is_not_bound() {
    let c = Cluster::new("prove-unbound");
    c.state(
        "pvc.json",
        &json!({"kind": "PersistentVolumeClaim",
            "metadata": {"name": "gate", "namespace": "boss-dev"},
            "spec": {"storageClassName": "gate-local"},
            "status": {"phase": "Pending"}})
        .to_string(),
    );
    let o = c.run(&["w-1"], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains("REFUSED"), "{out}");
    assert!(out.contains("Pending"), "it names the phase: {out}");
    assert!(!c.created(), "nothing was created: {:?}", c.calls());
    assert!(effect_lines(&out).is_empty(), "{out}");

    let c = Cluster::new("prove-no-claim");
    std::fs::remove_file(c.dir.join("state/pvc.json")).expect("rm pvc");
    let o = c.run(&["w-1"], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(!c.created(), "{:?}", c.calls());
}

#[test]
fn prove_gate_volume_refuses_a_claim_bound_to_another_node() {
    let c = Cluster::new("prove-other-node");
    c.state("pv.json", &pv_on("w-2").to_string());
    let o = c.run(&["w-1"], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains("w-2"), "it names where the volume is: {out}");
    assert!(!c.created(), "{:?}", c.calls());
}

#[test]
fn prove_gate_volume_refuses_while_a_gate_runs() {
    // A running pod mounting the claim: a gate, or its seed refresh.
    let c = Cluster::new("prove-gate-running");
    c.state(
        "pods.json",
        &json!([
            pod("boss-dev-858b849c4c-mz6gq", "Running", "work"),
            pod("gate-fix-a-thing-q7x2c-abcde", "Running", "gate"),
            pod("gate-earlier-z9z9z-fghij", "Succeeded", "gate"),
        ])
        .to_string(),
    );
    let o = c.run(&["w-1"], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(
        out.contains("gate-fix-a-thing-q7x2c-abcde"),
        "it names the gate: {out}"
    );
    assert!(
        !out.contains("gate-earlier-z9z9z-fghij"),
        "a finished pod is not in flight: {out}"
    );
    assert!(!c.created(), "{:?}", c.calls());

    // A gate Job admitted but not yet given a pod is in flight too, when
    // its pod template mounts the claim judged (w-1's `gate`).
    let c = Cluster::new("prove-gate-job-unfinished");
    c.state(
        "gatejobs.json",
        &json!([gate_job("gate-fix-a-thing-q7x2c", "gate", 0, json!([]))]).to_string(),
    );
    let o = c.run(&["w-1"], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(
        out.contains("gate Job gate-fix-a-thing-q7x2c (unfinished, active 0)"),
        "{out}"
    );
    assert!(!c.created(), "{:?}", c.calls());
}

/// A previous proof Job standing in boss-dev, uid ...aa, with these
/// conditions.
fn plant_previous_proof(c: &Cluster, conditions: Value) {
    c.state(
        "job.json",
        &json!({"kind": "Job", "metadata": {"name": "gate-volume-proof", "namespace": "boss-dev",
            "uid": "6f1e9b99-0000-4000-8000-0000000000aa", "creationTimestamp": "2026-11-07T02:40:00Z"},
            "status": {"conditions": conditions}})
        .to_string(),
    );
}

#[test]
fn prove_gate_volume_never_touches_a_proof_still_running() {
    let c = Cluster::new("prove-job-running");
    plant_previous_proof(&c, json!([]));
    let o = c.run(&["w-1"], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(
        out.contains("6f1e9b99-0000-4000-8000-0000000000aa"),
        "it names the Job: {out}"
    );
    assert!(out.contains("NOT finished"), "{out}");
    assert!(!c.created(), "{:?}", c.calls());
    assert!(!c.calls().iter().any(|l| l.starts_with("delete ")));
}

#[test]
fn a_finished_previous_proof_is_captured_then_removed_by_uid_before_the_new_one() {
    let c = Cluster::new("prove-job-finished");
    plant_previous_proof(
        &c,
        json!([{"type": "Failed", "status": "True", "reason": "BackoffLimitExceeded"}]),
    );
    let o = c.run(&["w-1"], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    // Its whole log is on this run's record before the delete.
    let captured = out
        .find("gate-volume-proof: REFUSED — an earlier attempt")
        .unwrap_or_else(|| panic!("the previous proof's log is printed: {out}"));
    let removed = out
        .find("removed the previous proof Job")
        .unwrap_or_else(|| panic!("the removal is read back and said: {out}"));
    assert!(captured < removed, "capture before delete: {out}");
    let calls = c.calls();
    let del = calls.iter().position(|l| l.starts_with("delete --raw "));
    let create = calls.iter().position(|l| l.starts_with("create "));
    assert!(
        matches!((del, create), (Some(d), Some(n)) if d < n),
        "one delete, then the create: {calls:?}"
    );
    assert_eq!(
        calls.iter().filter(|l| l.starts_with("delete ")).count(),
        1,
        "{calls:?}"
    );
    let body: Value =
        serde_json::from_str(&c.read("delete-body.json")).expect("the delete carried a body");
    assert_eq!(
        body["preconditions"]["uid"],
        "6f1e9b99-0000-4000-8000-0000000000aa"
    );
    assert_eq!(effect_lines(&out).len(), 1, "{out}");
}

#[test]
fn a_previous_proof_that_will_not_go_stops_the_run_before_any_create() {
    for (mode, why) in [
        ("refuse", "Precondition failed"),
        ("noop", "not read back gone"),
    ] {
        let c = Cluster::new("prove-job-stays");
        plant_previous_proof(&c, json!([{"type": "Complete", "status": "True"}]));
        let o = c.run(&["w-1"], &[("STUB_DELETE", mode)]);
        let out = text(&o);
        assert_eq!(o.status.code(), Some(1), "{mode}: {out}");
        assert!(out.contains(why), "{mode}: {out}");
        assert!(!c.created(), "{mode}: {:?}", c.calls());
        assert!(effect_lines(&out).is_empty(), "{mode}: {out}");
    }
}

/// A copy of the verb's checkout under `dir` — the script, the libraries it
/// sources, and the gate-runner directory with `runner` as gate-runner.yaml
/// — and the path of the copied script.
fn checkout_with_runner(dir: &Path, runner: &str) -> PathBuf {
    let gates = std::fs::read_to_string(repo_root().join(GATES)).expect("gates.toml");
    checkout(dir, runner, &gates)
}

/// The same copy, with `gates` as infra/platform/stations/gates.toml.
fn checkout(dir: &Path, runner: &str, gates: &str) -> PathBuf {
    let tree = dir.join("tree");
    for sub in [
        "infra/forge",
        "infra/gate-runner",
        "infra/lib",
        "infra/estate",
        "infra/platform/stations",
    ] {
        std::fs::create_dir_all(tree.join(sub)).expect("tree");
    }
    // The two libraries the script sources (sor.sh and ops-credentials.sh
    // with what they source), whole, so the copy cannot miss one.
    for sub in ["infra/lib", "infra/estate"] {
        let ok = Command::new("cp")
            .arg("-R")
            .arg(repo_root().join(sub).join("."))
            .arg(tree.join(sub))
            .status()
            .expect("cp runs");
        assert!(ok.success(), "copy {sub}");
    }
    for file in [SCRIPT, "infra/forge/cluster-node-lib.sh", MANIFEST] {
        std::fs::copy(repo_root().join(file), tree.join(file)).expect("copy");
    }
    write_file(&tree.join(RUNNER), runner);
    write_file(&tree.join(GATES), gates);
    tree.join(SCRIPT)
}

/// The tree's gates.toml with w-4's gate host row as `row`: the row the
/// tree declares (car 5 of design f0a10a23) taken out, and `row` appended
/// to the last station, so a case reads the one w-4 row it names.
fn gates_with(row: &str) -> String {
    let gates = std::fs::read_to_string(repo_root().join(GATES)).expect("gates.toml");
    format!("{}\n[[station.gate_hosts]]\n{row}\n", without_w4(&gates))
}

/// `gates` without its w-4 `[[station.gate_hosts]]` row, which runs to
/// the next table or the end of the file.
fn without_w4(gates: &str) -> String {
    let head = "[[station.gate_hosts]]\nnode = \"w-4\"\n";
    let Some(at) = gates.find(head) else {
        return gates.to_string();
    };
    let body = at + head.len();
    let end = gates[body..]
        .find("\n[")
        .map_or(gates.len(), |i| body + i + 1);
    format!("{}{}", &gates[..at], &gates[end..])
}

const W4_ROW: &str = "node = \"w-4\"\nclaim = \"gate-w-4\"\nbays = 1\ndisk = \"shared-scratch\"";

/// THE ROW THESE CASES PROVE IS THE ROW THE TREE SHIPS (design f0a10a23
/// car 5, which declares w-4's row): the claim and kind W4_ROW stands
/// for are w-4's in gates.toml, so the proof these cases pass is the one
/// the shipped row asks for, and the fixture cannot drift from it.
#[test]
fn the_w4_row_these_cases_prove_is_the_shipped_one() {
    assert_eq!(
        gate_host("w-4"),
        ("gate-w-4".to_string(), "shared-scratch".to_string())
    );
    let one: toml::Value = toml::from_str(&gates_with(W4_ROW)).expect("gates_with parses");
    let w4 = one["station"][0]["gate_hosts"]
        .as_array()
        .expect("gate hosts")
        .iter()
        .filter(|h| h["node"].as_str() == Some("w-4"))
        .count();
    assert_eq!(w4, 1, "gates_with leaves one w-4 row");
}

/// A cluster whose w-4 carries its gate directory: claim gate-w-4 Bound
/// to the local PV gate-w-4 at /var/local/gate (gate-seed-local.yaml's
/// declaration), and a w-1 gate running on claim `gate` meanwhile.
fn cluster_with_w4(name: &str) -> Cluster {
    let c = Cluster::new(name);
    c.state(
        "pvc.json",
        &json!({"kind": "PersistentVolumeClaim",
            "metadata": {"name": "gate-w-4", "namespace": "boss-dev"},
            "spec": {"volumeName": "gate-w-4", "storageClassName": "gate-seed-local"},
            "status": {"phase": "Bound"}})
        .to_string(),
    );
    c.state(
        "pv.json",
        &local_pv("gate-w-4", "gate-w-4", "/var/local/gate", "w-4").to_string(),
    );
    c.state(
        "pods.json",
        &json!([
            pod("boss-dev-858b849c4c-mz6gq", "Running", "work"),
            pod("gate-fix-a-thing-q7x2c-abcde", "Running", "gate"),
        ])
        .to_string(),
    );
    c
}

const W4_LOG: [(&str, &str); 3] = [
    ("STUB_NODE", "w-4"),
    ("STUB_DISK", "shared-scratch"),
    ("STUB_RAN_ON", "w-4"),
];

#[test]
fn a_shared_scratch_host_is_proven_on_its_scratch_through_its_own_claim() {
    let c = cluster_with_w4("prove-w4");
    let runner = std::fs::read_to_string(repo_root().join(RUNNER)).expect("gate-runner");
    let script = checkout(&c.dir, &runner, &gates_with(W4_ROW));
    let o = c.run_script(&script, &["w-4"], &W4_LOG);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    // The row's claim and kind reach the Job, and nothing else changed.
    let sent = c.read("sent.yaml");
    assert!(sent.contains("claimName: gate-w-4}"), "{sent}");
    assert!(
        sent.contains("{name: GATE_HOST_DISK, value: \"shared-scratch\"}"),
        "{sent}"
    );
    assert!(
        !sent.contains("$GATE_PROOF_"),
        "every placeholder filled: {sent}"
    );
    // The claim it read and judged in flight is w-4's: w-1's running gate
    // on claim `gate` does not hold w-4's proof, which never touches it.
    assert!(
        c.calls().iter().any(|l| l.starts_with("get pvc gate-w-4 ")),
        "{:?}",
        c.calls()
    );
    let hits = effect_lines(&out);
    assert_eq!(hits.len(), 1, "exactly one effect line:\n{out}");
    assert!(
        hits[0].starts_with("prove-gate-volume: PROVEN w-4 device 66308 marker"),
        "{hits:?}"
    );
    assert!(
        hits[0].contains(" node=w-4 disk=shared-scratch device=66308 "),
        "the effect carries the marker naming its kind: {hits:?}"
    );
}

#[test]
fn only_a_gate_job_on_the_claim_judged_holds_its_proof() {
    // ops-request 7a3109ce (2026-12-12 04:30Z): prove-gate-volume w-4 was
    // refused 'a gate is in flight on claim boss-dev/gate-w-4' naming three
    // unfinished gate Jobs, every one on w-1's claim — nothing can mount
    // gate-w-4 before w-4 is offered, so with the gate queue at its floor
    // a new host could never be proven (backlog d722f34f). A gate Job
    // counts on the claim its pod template mounts, like a pod.
    let w1_gates = json!([
        gate_job(
            "gate-0511674e096e491297db8e5ca4e5c40d",
            "gate",
            1,
            json!([])
        ),
        gate_job(
            "gate-1919a07c37774ba29069a63a0889f6e3",
            "gate",
            1,
            json!([])
        ),
        gate_job(
            "gate-44fa03b5544242d39491b4e0ec1f7eac",
            "gate",
            1,
            json!([])
        ),
    ]);
    let runner = std::fs::read_to_string(repo_root().join(RUNNER)).expect("gate-runner");

    let c = cluster_with_w4("prove-w4-beside-w1-gates");
    c.state("gatejobs.json", &w1_gates.to_string());
    let script = checkout(&c.dir, &runner, &gates_with(W4_ROW));
    let o = c.run_script(&script, &["w-4"], &W4_LOG);
    let out = text(&o);
    assert!(
        o.status.success(),
        "w-1's gates do not hold w-4's proof: {out}"
    );
    let hits = effect_lines(&out);
    assert_eq!(hits.len(), 1, "exactly one effect line:\n{out}");
    assert!(
        hits[0].starts_with("prove-gate-volume: PROVEN w-4 "),
        "{hits:?}"
    );

    // One unfinished gate Job on gate-w-4 itself, admitted with no pod
    // yet, among them: refused, naming it and only it.
    let c = cluster_with_w4("prove-w4-own-gate-job");
    let mut jobs = w1_gates.as_array().expect("jobs").clone();
    jobs.push(gate_job("gate-on-w4-k3m9p", "gate-w-4", 0, json!([])));
    jobs.push(gate_job(
        "gate-on-w4-done-x1y2z",
        "gate-w-4",
        0,
        json!([{"type": "Complete", "status": "True"}]),
    ));
    c.state("gatejobs.json", &Value::Array(jobs).to_string());
    let script = checkout(&c.dir, &runner, &gates_with(W4_ROW));
    let o = c.run_script(&script, &["w-4"], &W4_LOG);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(
        out.contains("in flight on claim boss-dev/gate-w-4"),
        "{out}"
    );
    assert!(
        out.contains("gate Job gate-on-w4-k3m9p (unfinished, active 0)"),
        "{out}"
    );
    assert!(
        !out.contains("gate-on-w4-done-x1y2z"),
        "a finished Job is not in flight: {out}"
    );
    assert!(
        !out.contains("gate-0511674e"),
        "w-1's gates are not on gate-w-4: {out}"
    );
    assert!(!c.created(), "{:?}", c.calls());
}

#[test]
fn a_shared_scratch_proof_off_its_scratch_or_naming_another_kind_is_not_an_effect() {
    for (case, extra) in [
        (
            "runs directory off EPHEMERAL",
            ("STUB_SCENARIO", "offscratch"),
        ),
        ("marker names dedicated", ("STUB_MARKER_DISK", "dedicated")),
    ] {
        let c = cluster_with_w4("prove-w4-not-vouched");
        let runner = std::fs::read_to_string(repo_root().join(RUNNER)).expect("gate-runner");
        let script = checkout(&c.dir, &runner, &gates_with(W4_ROW));
        let mut env = W4_LOG.to_vec();
        env.push(extra);
        let o = c.run_script(&script, &["w-4"], &env);
        let out = text(&o);
        assert_eq!(o.status.code(), Some(1), "{case}: {out}");
        assert!(out.contains("prove-gate-volume: FAILED"), "{case}: {out}");
        assert!(effect_lines(&out).is_empty(), "{case}: {out}");
    }
}

#[test]
fn a_node_without_one_good_gate_host_row_is_refused_before_any_door() {
    // w-2 is a talos-worker the registry declares, and no gate host: the
    // verb has no claim or kind to prove, and a node with no row runs no
    // gate, so it opens nothing.
    let c = Cluster::new("prove-no-row");
    let o = c.run(&["w-2"], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains("gates.toml"), "it names the file: {out}");
    assert!(c.calls().is_empty(), "no door opened: {:?}", c.calls());
    // A row the verb cannot use: twice, an unknown kind, a claim that is
    // not a claim name, no claim — each refused, nothing opened.
    let runner = std::fs::read_to_string(repo_root().join(RUNNER)).expect("gate-runner");
    for (case, row) in [
        (
            "w-4 twice",
            format!("{W4_ROW}\n\n[[station.gate_hosts]]\n{W4_ROW}"),
        ),
        (
            "an unknown kind",
            W4_ROW.replace("shared-scratch", "spinning"),
        ),
        (
            "a claim that is not a name",
            W4_ROW.replace("gate-w-4", "gate w4|x"),
        ),
        ("no claim", W4_ROW.replace("claim = \"gate-w-4\"\n", "")),
    ] {
        let c = cluster_with_w4("prove-bad-row");
        let script = checkout(&c.dir, &runner, &gates_with(&row));
        let o = c.run_script(&script, &["w-4"], &W4_LOG);
        let out = text(&o);
        assert_eq!(o.status.code(), Some(78), "{case}: {out}");
        assert!(out.contains("gates.toml"), "{case}: names the file: {out}");
        assert!(c.calls().is_empty(), "{case}: no door: {:?}", c.calls());
    }
}

#[test]
fn a_gate_line_the_verb_cannot_read_as_one_image_is_refused_before_any_door() {
    // The proof runs in the gate's image, read off the gate container's
    // line at apply (backlog dafb35b4). A checkout whose line the verb
    // cannot read as exactly ONE image reference is refused, nothing
    // opened — never a proof in some other image, never a sed fed a
    // string it was not built for.
    let runner = std::fs::read_to_string(repo_root().join(RUNNER)).expect("gate-runner");
    let name = runner
        .lines()
        .find(|l| l.trim() == "- name: gate")
        .expect("the gate container");
    let indent = &name[..name.len() - name.trim_start().len()];
    let image = runner
        .lines()
        .skip_while(|l| *l != name)
        .nth(1)
        .expect("the line after the gate's name")
        .to_string();
    assert!(
        image.starts_with(&format!("{indent}  image: ")),
        "{RUNNER}: the gate's image is the line right after its name, which is where the verb \
         and infra/agent/image-witness.py both read it: {image:?}"
    );
    let cases = [
        (
            "an image that is not next to the name",
            runner.replacen(
                &format!("{name}\n"),
                &format!("{name}\n{indent}  # a comment\n"),
                1,
            ),
        ),
        (
            "two gate containers",
            format!("{runner}---\n{name}\n{image}\n"),
        ),
        (
            "a reference that is not one",
            runner.replacen(
                &image,
                &format!("{indent}  image: reg.test/ci@sha256:abc|x"),
                1,
            ),
        ),
    ];
    for (case, doctored) in cases {
        let c = Cluster::new("prove-gate-line");
        let script = checkout_with_runner(&c.dir, &doctored);
        let o = c.run_script(&script, &["w-1"], &[]);
        let out = text(&o);
        assert_eq!(o.status.code(), Some(78), "{case}: {out}");
        assert!(
            out.contains("gate-runner.yaml"),
            "{case}: names the file: {out}"
        );
        assert!(
            c.calls().is_empty(),
            "{case}: no door opened: {:?}",
            c.calls()
        );
    }
    // The control: the same copy with the tree's own gate-runner.yaml runs.
    let c = Cluster::new("prove-gate-line-control");
    let script = checkout_with_runner(&c.dir, &runner);
    let o = c.run_script(&script, &["w-1"], &[]);
    assert!(o.status.success(), "the copied checkout runs: {}", text(&o));
}

#[test]
fn prove_gate_volume_bounds_the_node_like_every_node_verb() {
    // A control plane is refused by the registry before any door opens.
    let c = Cluster::new("prove-cp");
    let o = c.run(&["cp-1"], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(c.calls().is_empty(), "no door was opened: {:?}", c.calls());
    // A cordoned worker cannot schedule the proof's pod.
    let c = Cluster::new("prove-cordoned");
    c.state("unsched-w-1", "");
    let o = c.run(&["w-1"], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains("cordoned"), "{out}");
    assert!(!c.created(), "{:?}", c.calls());
    // A malformed node, or more than one argument, before anything is read.
    for args in [&["W-1"][..], &["w-1", "extra"][..], &[][..]] {
        let c = Cluster::new("prove-malformed");
        let o = c.run(args, &[]);
        assert_eq!(o.status.code(), Some(78), "{args:?}: {}", text(&o));
        assert!(c.calls().is_empty(), "{args:?}: {:?}", c.calls());
    }
}

#[test]
fn a_proof_that_refused_is_failed_with_its_whole_log() {
    let c = Cluster::new("prove-refused");
    let o = c.run(&["w-1"], &[("STUB_SCENARIO", "refused")]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(out.contains("prove-gate-volume: FAILED"), "{out}");
    assert!(
        out.contains(
            "gate-volume-proof: REFUSED — /gate-runs is on the same filesystem as /etc/hosts"
        ),
        "the Job's own words are printed: {out}"
    );
    assert!(effect_lines(&out).is_empty(), "{out}");
}

#[test]
fn a_proof_that_never_ran_is_failed_with_the_cluster_s_reason() {
    let c = Cluster::new("prove-deadline");
    let o = c.run(&["w-1"], &[("STUB_SCENARIO", "deadline")]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(out.contains("DeadlineExceeded"), "{out}");
    assert!(effect_lines(&out).is_empty(), "{out}");
}

#[test]
fn a_completed_proof_whose_log_does_not_vouch_is_not_an_effect() {
    // The Job says Complete, and its log is not the proof the verb asked
    // for: another node's marker, the runs directory on EPHEMERAL's device,
    // no marker line at all, a pod that ran somewhere else, or a marker
    // naming another disk kind than w-1's row.
    for (scenario, ran_on, marker_disk) in [
        ("othernode", "w-1", "dedicated"),
        ("ephemeral", "w-1", "dedicated"),
        ("nomarker", "w-1", "dedicated"),
        ("ok", "w-2", "dedicated"),
        ("ok", "w-1", "shared-scratch"),
    ] {
        let c = Cluster::new("prove-not-vouched");
        let o = c.run(
            &["w-1"],
            &[
                ("STUB_SCENARIO", scenario),
                ("STUB_RAN_ON", ran_on),
                ("STUB_MARKER_DISK", marker_disk),
            ],
        );
        let out = text(&o);
        assert_eq!(o.status.code(), Some(1), "{scenario}/{ran_on}: {out}");
        assert!(
            out.contains("prove-gate-volume: FAILED"),
            "{scenario}/{ran_on}: {out}"
        );
        assert!(effect_lines(&out).is_empty(), "{scenario}/{ran_on}: {out}");
    }
}

#[test]
fn the_verb_file_and_the_script_header_state_the_bound_the_read_applies() {
    // Review f37fa403 F1 (2026-12-12): the read began to count a gate Job
    // only on the claim its pod template mounts, and both declarations of
    // the bound still said any unfinished app=gate-runner Job refuses. The
    // sentence stands in two files, so it is held equal here; the case
    // above, only_a_gate_job_on_the_claim_judged_holds_its_proof, is what
    // the code does.
    const BOUND: &str = "unfinished Job labelled app=gate-runner whose pod template \
                         (spec.template.spec.volumes) mounts the row's claim";
    let about = verb()["about"].as_str().unwrap_or_default().to_string();
    let script = std::fs::read_to_string(repo_root().join(SCRIPT)).expect("the script");
    // The header's comment lines, joined so a wrap never hides a phrase.
    let header = script
        .lines()
        .take_while(|l| l.starts_with('#'))
        .flat_map(|l| l.trim_start_matches('#').split_whitespace())
        .collect::<Vec<_>>()
        .join(" ");
    for (place, text) in [
        ("the verb's about", &about),
        ("the script's header", &header),
    ] {
        assert!(text.contains(BOUND), "{place} does not state: {BOUND}");
        assert_eq!(
            text.matches("labelled app=gate-runner").count(),
            1,
            "{place} states the gate Job bound once"
        );
    }
}

#[test]
fn the_verb_file_bounds_what_a_packet_can_ask_and_says_why_it_takes_no_passkey() {
    let v = verb();
    assert_eq!(v["hosts"], json!(["forge"]));
    assert_eq!(v["argv"], json!([SCRIPT, "{1}"]), "the node, nothing else");
    let ps = v["params"].as_array().cloned().unwrap_or_default();
    assert_eq!(ps.len(), 1);
    assert_eq!(ps[0]["name"], "node");
    assert!(ps[0].get("default").is_none(), "a node verb names its node");
    let about = v["about"].as_str().unwrap_or_default();
    assert!(about.starts_with("MUTATING"), "{about}");
    assert!(about.contains("David"), "it names who authorised it");
    assert!(
        about.contains("NO PASSKEY"),
        "the passkey decision is in its about"
    );
    assert!(v["requires_approval"].is_null(), "decided: no passkey");
    assert!(v["plan_verb"].is_null());
    assert!(v["effect"].is_string());
    assert!(v["effect_unread"].is_null());
    let timeout = v["timeout"].as_u64().expect("a declared timeout");
    let deadline = the_job()["spec"]["activeDeadlineSeconds"]
        .as_u64()
        .expect("deadline");
    assert!(
        timeout > deadline + 120,
        "the runner's timeout ({timeout}s) outlasts the Job's deadline ({deadline}s), the wait's margin and the door's first pull"
    );
}
