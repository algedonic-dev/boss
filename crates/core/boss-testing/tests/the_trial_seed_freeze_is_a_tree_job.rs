//! The Job a width trial freezes and thaws the gate seed through,
//! `infra/gate-runner/gate-seed-trial.yaml` (backlog 4d3550a8; design
//! f9cad6eb D2 and its amended D5).
//!
//! WHY. D2 refreshes the gate seed to the trial's source head and then
//! FREEZES it for all six arms, so no arm refreshes it and an arm that
//! finds it moved is void. `infra/gate-runner/seed-refresh.sh` has carried
//! `freeze`, `frozen` and `thaw` since car 9c4ec971 (2026-11-27), reserved
//! for "the trusted trial executor, never the gate's workspace handoff" —
//! and run ee66e071 (2026-12-03) found nothing that calls them: the
//! subcommands act on the seed directory of the claim `gate`, which only a
//! pod on the build node mounts. This Job is that pod, as a file, so the
//! executor that applies it (the forge verb, the next slice) can create
//! only this object, with three values from the caller and nothing else.
//!
//! WHAT THESE PINS HOLD (CLAUDE.md §9a). The seed mount, main's script
//! mount, the uid/gid/fsGroup and the helper's path are the gate pod's
//! `seed-refresh` container's in `gate-runner.yaml` — each read out of
//! that file, never typed here — so the freeze takes the same lock, on the
//! same directory, with the same helper, that every refresh takes. And the
//! Job's own script, run here for real against a scratch seed, admits only
//! the three trial actions: `refresh` and `maintain` are the gate's, and a
//! caller who could name them could refresh past a freeze.
//!
//! Nothing here reaches a cluster.

use boss_testing::{repo_root, scratch_dir};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const MANIFEST: &str = "infra/gate-runner/gate-seed-trial.yaml";
const RUNNER: &str = "infra/gate-runner/gate-runner.yaml";
const HELPER: &str = "infra/gate-runner/seed-refresh.sh";
const HEAD: &str = "26b7e3081a52923879dd07cda85c2f3f74e7abdf";
const TRIAL: &str = "12345678-9abc-4def-8123-456789abcdef";

// ------------------------------------------------------------ the manifest

fn documents(rel: &str) -> Vec<Value> {
    let text =
        fs::read_to_string(repo_root().join(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"));
    yaml_serde::Deserializer::from_str(&text)
        .map(|d| Value::deserialize(d).unwrap_or_else(|e| panic!("{rel} parses as YAML: {e}")))
        .collect()
}

fn the_job() -> Value {
    let docs = documents(MANIFEST);
    assert_eq!(docs.len(), 1, "{MANIFEST} declares exactly one object");
    docs.into_iter().next().expect("one document")
}

fn the_trial_pod() -> Value {
    the_job()["spec"]["template"]["spec"].clone()
}

fn the_trial_container() -> Value {
    let pod = the_trial_pod();
    let cs = pod["containers"].as_array().cloned().unwrap_or_default();
    assert_eq!(cs.len(), 1, "the trial Job runs one container: {cs:?}");
    assert!(pod["initContainers"].is_null(), "and no init container");
    cs[0].clone()
}

/// The gate runner's pod spec and its `seed-refresh` container — the one
/// that runs main's seed-refresh.sh on every green today.
fn the_refresher() -> (Value, Value) {
    let job = documents(RUNNER)
        .into_iter()
        .find(|d| d["kind"] == "Job")
        .unwrap_or_else(|| panic!("{RUNNER} declares the gate Job"));
    let pod = job["spec"]["template"]["spec"].clone();
    let refresher = pod["containers"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .find(|c| c["name"] == "seed-refresh")
        .unwrap_or_else(|| panic!("{RUNNER} has a container named seed-refresh"));
    (pod, refresher)
}

/// The volume a pod spec declares under `name`, without its name.
fn volume(pod: &Value, name: &str) -> Value {
    let mut v = pod["volumes"]
        .as_array()
        .and_then(|vs| vs.iter().find(|v| v["name"] == name))
        .cloned()
        .unwrap_or(Value::Null);
    if let Some(o) = v.as_object_mut() {
        o.remove("name");
    }
    v
}

/// The mount of `path` in a container, as (its volume's source, subPath).
fn mount(pod: &Value, container: &Value, path: &str) -> (Value, Value) {
    let m = container["volumeMounts"]
        .as_array()
        .and_then(|ms| ms.iter().find(|m| m["mountPath"] == path))
        .cloned()
        .unwrap_or_else(|| panic!("a mount at {path}: {container}"));
    let name = m["name"].as_str().unwrap_or_default();
    (volume(pod, name), m["subPath"].clone())
}

/// The path of the helper the refresher runs: `bash <path> maintain`.
fn the_helper_path() -> String {
    let (_, refresher) = the_refresher();
    let command = refresher["command"].as_array().cloned().unwrap_or_default();
    assert_eq!(command.first(), Some(&json!("bash")), "{refresher}");
    command[1].as_str().expect("the helper's path").to_string()
}

/// The trial Job's own script, as the pod runs it: `bash -c <args[0]>`.
fn the_trial_script() -> String {
    let c = the_trial_container();
    assert_eq!(c["command"], json!(["/bin/bash", "-c"]), "{c}");
    let args = c["args"].as_array().cloned().unwrap_or_default();
    assert_eq!(args.len(), 1, "one script argument: {args:?}");
    args[0].as_str().expect("the script is text").to_string()
}

#[test]
fn the_trial_job_is_one_named_job_that_keeps_its_history_an_hour() {
    let job = the_job();
    assert_eq!(job["kind"], "Job", "{job}");
    assert_eq!(job["metadata"]["name"], "gate-seed-trial");
    assert_eq!(job["metadata"]["namespace"], "boss-dev");
    assert_eq!(
        job["spec"]["backoffLimit"], 0,
        "a failed freeze is not retried by the controller"
    );
    let deadline = job["spec"]["activeDeadlineSeconds"].as_u64().unwrap_or(0);
    assert!((1..=300).contains(&deadline), "bounded: {deadline}");
    assert_eq!(job["spec"]["ttlSecondsAfterFinished"], 3600);
    let pod = the_trial_pod();
    assert_eq!(pod["restartPolicy"], "Never");
    assert_eq!(
        pod["automountServiceAccountToken"], false,
        "it calls no API"
    );
}

#[test]
fn the_trial_job_mounts_the_seed_and_mains_helper_as_the_refresher_does() {
    let (gate_pod, refresher) = the_refresher();
    let pod = the_trial_pod();
    let c = the_trial_container();
    assert_eq!(
        mount(&pod, &c, "/gate-seed"),
        mount(&gate_pod, &refresher, "/gate-seed"),
        "the freeze takes the lock on the directory every refresh takes it on"
    );
    let helper = the_helper_path();
    let dir = Path::new(&helper)
        .parent()
        .and_then(Path::to_str)
        .expect("the helper's directory")
        .to_string();
    assert_eq!(
        mount(&pod, &c, &dir),
        mount(&gate_pod, &refresher, &dir),
        "main's helper, from the ConfigMap the gate pod runs it from"
    );
    let mounts = c["volumeMounts"].as_array().cloned().unwrap_or_default();
    assert_eq!(
        mounts.len(),
        2,
        "the seed and main's scripts, nothing else: no runs, workspace, database or token: {mounts:?}"
    );
    assert_eq!(pod["volumes"].as_array().map(Vec::len), Some(2), "{pod}");
    let script = the_trial_script();
    assert!(
        script.contains(&format!("bash \"${{SEED_TRIAL_HELPER:-{helper}}}\"")),
        "the script runs the helper at the refresher's path: {script}"
    );
}

#[test]
fn the_trial_job_runs_as_the_refresher_runs() {
    let (gate_pod, refresher) = the_refresher();
    let pod = the_trial_pod();
    let c = the_trial_container();
    for key in ["runAsUser", "runAsGroup"] {
        assert_eq!(
            c["securityContext"][key], refresher["securityContext"][key],
            "{key}: a freeze marker the refresher cannot read is no freeze"
        );
    }
    assert_eq!(c["securityContext"]["allowPrivilegeEscalation"], false);
    assert_eq!(c["securityContext"]["capabilities"]["drop"], json!(["ALL"]));
    assert_eq!(
        pod["securityContext"]["fsGroup"],
        gate_pod["securityContext"]["fsGroup"]
    );
    assert_eq!(pod["securityContext"]["runAsNonRoot"], true);
    assert_eq!(
        c["image"], "$GATE_SEED_TRIAL_IMAGE",
        "the image is the gate's, substituted at apply — never a copy (dafb35b4)"
    );
}

#[test]
fn the_caller_supplies_three_values_and_nothing_else() {
    let c = the_trial_container();
    let env = c["env"].as_array().cloned().unwrap_or_default();
    let named: Vec<(String, String)> = env
        .iter()
        .map(|e| {
            (
                e["name"].as_str().unwrap_or_default().to_string(),
                e["value"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    assert_eq!(
        named,
        vec![
            ("SEED_TRIAL_ACTION".into(), "$GATE_SEED_TRIAL_ACTION".into()),
            ("SEED_TRIAL_HEAD".into(), "$GATE_SEED_TRIAL_HEAD".into()),
            ("SEED_TRIAL_ID".into(), "$GATE_SEED_TRIAL_ID".into()),
        ],
        "three placeholders, one per value, each in an env value and never in the command"
    );
    let text = fs::read_to_string(repo_root().join(MANIFEST)).expect("manifest");
    let placeholders: Vec<&str> = text
        .match_indices("$GATE_")
        .map(|(i, _)| {
            let rest = &text[i + 1..];
            &rest[..rest
                .find(|ch: char| !(ch.is_ascii_uppercase() || ch == '_'))
                .unwrap_or(rest.len())]
        })
        .collect();
    let mut distinct = placeholders.clone();
    distinct.sort_unstable();
    distinct.dedup();
    assert_eq!(
        distinct,
        vec![
            "GATE_SEED_TRIAL_ACTION",
            "GATE_SEED_TRIAL_HEAD",
            "GATE_SEED_TRIAL_ID",
            "GATE_SEED_TRIAL_IMAGE"
        ],
        "the image (read from the gate line) and the three caller values are the only substitutions"
    );
}

// ------------------------------------------------------------ the script

struct Rig {
    seed: PathBuf,
}

/// A seed with an installed target at HEAD, as a green on the trial's
/// head leaves it.
fn rig(tag: &str) -> Rig {
    let dir = scratch_dir(&format!("seed-trial-{tag}"));
    let seed = dir.join("gate-seed");
    fs::create_dir_all(seed.join("target/debug")).unwrap();
    fs::write(seed.join(".seed-head"), format!("{HEAD}\n")).unwrap();
    Rig { seed }
}

fn run(r: &Rig, action: &str, head: &str, trial: &str) -> Output {
    Command::new("/bin/bash")
        .arg("-c")
        .arg(the_trial_script())
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("SEED_TRIAL_ACTION", action)
        .env("SEED_TRIAL_HEAD", head)
        .env("SEED_TRIAL_ID", trial)
        .env("SEED_TRIAL_HELPER", repo_root().join(HELPER))
        .env("GATE_SEED_DIR", &r.seed)
        .output()
        .expect("run the trial script")
}

fn text(o: &Output) -> String {
    format!(
        "exit {:?}\nstdout:\n{}\nstderr:\n{}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn result_line(o: &Output) -> String {
    let out = String::from_utf8_lossy(&o.stdout);
    let lines: Vec<&str> = out
        .lines()
        .filter(|l| l.starts_with("gate-seed-trial: RESULT "))
        .collect();
    assert_eq!(lines.len(), 1, "one RESULT line: {}", text(o));
    lines[0].to_string()
}

#[test]
fn the_trial_job_freezes_checks_and_thaws_through_mains_helper() {
    let r = rig("cycle");
    let freeze = run(&r, "freeze", HEAD, TRIAL);
    assert_eq!(freeze.status.code(), Some(0), "{}", text(&freeze));
    assert_eq!(
        result_line(&freeze),
        format!("gate-seed-trial: RESULT action=freeze head={HEAD} trial={TRIAL} exit=0")
    );
    assert_eq!(
        fs::read_to_string(r.seed.join(".seed-freeze")).unwrap(),
        format!("{HEAD} {TRIAL}\n"),
        "the helper's own marker"
    );
    let frozen = run(&r, "frozen", HEAD, TRIAL);
    assert_eq!(frozen.status.code(), Some(0), "{}", text(&frozen));
    let thaw = run(&r, "thaw", HEAD, TRIAL);
    assert_eq!(thaw.status.code(), Some(0), "{}", text(&thaw));
    assert!(!r.seed.join(".seed-freeze").exists(), "thawed");
    let after = run(&r, "frozen", HEAD, TRIAL);
    assert_eq!(after.status.code(), Some(1), "{}", text(&after));
    assert_eq!(
        result_line(&after),
        format!("gate-seed-trial: RESULT action=frozen head={HEAD} trial={TRIAL} exit=1"),
        "the helper's refusal is carried, never reworded"
    );
}

#[test]
fn the_trial_job_refuses_every_action_but_the_three_trial_ones() {
    for action in ["refresh", "maintain", "", "freeze ", "thaw;true", "FREEZE"] {
        let r = rig("refuse");
        let o = run(&r, action, HEAD, TRIAL);
        assert_eq!(o.status.code(), Some(64), "{action:?}: {}", text(&o));
        assert!(
            String::from_utf8_lossy(&o.stdout).contains("gate-seed-trial: REFUSED"),
            "{action:?}: {}",
            text(&o)
        );
        assert!(
            !r.seed.join(".seed-freeze").exists(),
            "{action:?} wrote nothing"
        );
        assert_eq!(
            fs::read_to_string(r.seed.join(".seed-head")).unwrap(),
            format!("{HEAD}\n"),
            "{action:?} left the seed as it was"
        );
    }
}
