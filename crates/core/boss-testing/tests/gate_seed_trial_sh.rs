//! The ops verb `gate-seed-trial` (`infra/forge/gate-seed-trial.sh`,
//! backlog 4d3550a8; design f9cad6eb D2 and its amended D5), which applies
//! `infra/gate-runner/gate-seed-trial.yaml` — the Job a width trial
//! freezes, checks and thaws the gate seed through.
//!
//! WHY. D2 refreshes the gate seed to the trial's source head and then
//! FREEZES it for all six arms. seed-refresh.sh carries `freeze`, `frozen`
//! and `thaw` (car 9c4ec971), and car 5c5a364b put the pod that runs them
//! in the tree as a Job — but nothing applied it. This verb is that door:
//! three values from the packet (an action, the trial's 40-hex source head
//! and the trial's protocol-experiment UUID), the gate's image read off
//! the gate's own line, one create through the forge's ops_kubectl door,
//! a bounded wait, the pod's WHOLE log, and a verdict judged from the
//! Job's one RESULT line and the helper's own line, never from the Job's
//! condition alone.
//!
//! WHAT THESE TESTS HOLD. The verb's script runs here against a stub
//! cluster behind ops_kubectl, and the log that stub hands back for the
//! trial's pod is produced by RUNNING the Job's own script with main's
//! seed-refresh.sh against a scratch seed — so the line the verb parses is
//! the line the pod prints, not a copy of it typed here (CLAUDE.md §9a).
//! The refusals come before any door opens; a Job still running is never
//! touched; a finished one is captured, then removed by its uid (the
//! precedent of prove-gate-volume, whose test this file is shaped on);
//! and a RESULT line that is missing, doubled, about another action, head
//! or trial, or disagrees with the Job, is CANNOT ANSWER, never a pass.
//!
//! Nothing here reaches a cluster.

use boss_testing::{repo_root, scratch_dir, write_exec, write_file};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const SCRIPT: &str = "infra/forge/gate-seed-trial.sh";
const MANIFEST: &str = "infra/gate-runner/gate-seed-trial.yaml";
const RUNNER: &str = "infra/gate-runner/gate-runner.yaml";
const HELPER: &str = "infra/gate-runner/seed-refresh.sh";
const VERB: &str = "gate-seed-trial";
const HEAD: &str = "26b7e3081a52923879dd07cda85c2f3f74e7abdf";
const TRIAL: &str = "12345678-9abc-4def-8123-456789abcdef";

// ------------------------------------------------------------ the files

fn documents(rel: &str) -> Vec<Value> {
    let text = std::fs::read_to_string(repo_root().join(rel))
        .unwrap_or_else(|e| panic!("read {rel}: {e}"));
    yaml_serde::Deserializer::from_str(&text)
        .map(|d| Value::deserialize(d).unwrap_or_else(|e| panic!("{rel} parses as YAML: {e}")))
        .collect()
}

/// The image the gate container runs, as gate-runner.yaml's YAML parse
/// reads it — the other read of the line the verb's awk reads.
fn the_gate_image() -> String {
    let job = documents(RUNNER)
        .into_iter()
        .find(|d| d["kind"] == "Job")
        .unwrap_or_else(|| panic!("{RUNNER} declares the gate Job"));
    let pod = &job["spec"]["template"]["spec"];
    ["initContainers", "containers"]
        .iter()
        .flat_map(|k| pod[*k].as_array().cloned().unwrap_or_default())
        .find(|c| c["name"] == "gate")
        .and_then(|c| c["image"].as_str().map(str::to_string))
        .unwrap_or_else(|| panic!("{RUNNER}: the gate container names an image"))
}

fn the_job() -> Value {
    let docs = documents(MANIFEST);
    assert_eq!(docs.len(), 1, "{MANIFEST} declares exactly one object");
    docs.into_iter().next().expect("one document")
}

/// The trial Job's own script, as the pod runs it: `bash -c <args[0]>`.
fn the_trial_script() -> String {
    let job = the_job();
    let c = &job["spec"]["template"]["spec"]["containers"][0];
    c["args"][0]
        .as_str()
        .unwrap_or_else(|| panic!("{MANIFEST}: the container's script: {c}"))
        .to_string()
}

fn verb() -> Value {
    let p = repo_root().join(format!("infra/ops/verbs/{VERB}.json"));
    let body = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    serde_json::from_str(&body).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

// ------------------------------------------------------- the pod's log

/// How the scratch seed stands before the pod runs.
#[derive(Clone, Copy)]
enum Seed {
    /// Installed at HEAD, as a green on the trial's head leaves it.
    AtHead,
    /// Installed at HEAD and frozen for TRIAL.
    Frozen,
}

/// Run the Job's own script, with main's helper, against a scratch seed —
/// what the pod does — and return its output (the pod's log) and exit.
fn pod_log(tag: &str, seed: Seed, action: &str) -> (String, i32) {
    let dir = scratch_dir(&format!("seed-trial-verb-pod-{tag}"));
    let s = dir.join("gate-seed");
    std::fs::create_dir_all(s.join("target/debug")).expect("seed");
    write_file(&s.join(".seed-head"), &format!("{HEAD}\n"));
    if let Seed::Frozen = seed {
        write_file(&s.join(".seed-freeze"), &format!("{HEAD} {TRIAL}\n"));
    }
    let o = Command::new("/bin/bash")
        .arg("-c")
        .arg(the_trial_script())
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("SEED_TRIAL_ACTION", action)
        .env("SEED_TRIAL_HEAD", HEAD)
        .env("SEED_TRIAL_ID", TRIAL)
        .env("SEED_TRIAL_HELPER", repo_root().join(HELPER))
        .env("GATE_SEED_DIR", &s)
        .output()
        .expect("the trial script runs");
    let code = o.status.code().expect("the trial script exits");
    (String::from_utf8_lossy(&o.stdout).into_owned(), code)
}

// ------------------------------------------------------------- the verb

/// The stand-in behind ops_kubectl's `sudo docker run … kubectl
/// --kubeconfig=/kc`. State under $STUB_STATE: `job.json` the trial Job
/// (made by the create, or planted), `sent.yaml` what the create was
/// handed, `log` the new pod's log, `exit` its exit code (0 when absent),
/// `outcome` the Job's life — complete | failed | deadline (no pod ever)
/// — and `polls` how often the made Job was read. A planted previous Job
/// has uid ...aa and one pod, gate-seed-trial-old11. STUB_DELETE is that
/// Job's delete: ok | refuse (a precondition failure) | noop (answers
/// success, removes nothing); a delete whose preconditions.uid is not the
/// standing Job's is refused too.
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
outcome=complete
[ -f "$S/outcome" ] && outcome=$(cat "$S/outcome")
ec=0
[ -f "$S/exit" ] && ec=$(cat "$S/exit")
polls=0
[ -f "$S/polls" ] && polls=$(cat "$S/polls")
finished() { [ "$polls" -gt 1 ]; }
case "$1" in
get)
    case "$2" in
    job)
        [ "$3" = gate-seed-trial ] || { echo "stub: get job $3" >&2; exit 2; }
        [ -f "$S/job.json" ] || exit 0
        if [ -f "$S/made" ]; then
            polls=$((polls + 1)); echo "$polls" > "$S/polls"
            cond='[]'
            if finished; then
                case "$outcome" in
                failed) cond='[{"type":"Failed","status":"True","reason":"BackoffLimitExceeded","message":"Job has reached the specified backoff limit"}]' ;;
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
            printf '{"kind":"List","items":[{"metadata":{"name":"gate-seed-trial-old11","creationTimestamp":"2026-12-04T08:00:00Z"},"spec":{"nodeName":"w-1"},"status":{"phase":"Succeeded","containerStatuses":[{"name":"seed-trial","state":{"terminated":{"exitCode":0}}}]}}]}\n'
            exit 0 ;;
        *"-l batch.kubernetes.io/controller-uid=6f1e9b99-0000-4000-8000-0000000000ae "*)
            if [ "$outcome" = deadline ]; then items='[]'
            elif ! finished; then items='[{"metadata":{"name":"gate-seed-trial-x7k2p"},"spec":{"nodeName":"w-1"},"status":{"phase":"Running"}}]'
            else
                ph=Succeeded
                [ "$ec" = 0 ] || ph=Failed
                items='[{"metadata":{"name":"gate-seed-trial-x7k2p","creationTimestamp":"2026-12-04T09:00:00Z"},"spec":{"nodeName":"w-1"},"status":{"phase":"'"$ph"'","containerStatuses":[{"name":"seed-trial","state":{"terminated":{"exitCode":'"$ec"'}}}]}}]'
            fi
            printf '{"kind":"List","items":%s}\n' "$items"; exit 0 ;;
        esac
        echo "stub: pods by another selector: $*" >&2; exit 2 ;;
    esac ;;
create)
    case "$*" in
    "create -f - -n boss-dev -o json "*) ;;
    *) echo "stub: a create that is not the manifest on stdin into boss-dev: $*" >&2; exit 2 ;;
    esac
    cat > "$S/sent.yaml"
    if [ -f "$S/job.json" ]; then
        echo 'Error from server (AlreadyExists): error when creating "STDIN": jobs.batch "gate-seed-trial" already exists' >&2
        exit 1
    fi
    printf '{"kind":"Job","metadata":{"name":"gate-seed-trial","namespace":"boss-dev","uid":"6f1e9b99-0000-4000-8000-0000000000ae"},"status":{}}\n' > "$S/job.json"
    touch "$S/made"
    cat "$S/job.json"; exit 0 ;;
logs)
    case "$*" in
    "logs gate-seed-trial-old11 -n boss-dev -c seed-trial "*)
        printf 'seed-refresh: an earlier action, captured before its removal\n'
        exit 0 ;;
    "logs gate-seed-trial-x7k2p -n boss-dev -c seed-trial "*)
        cat "$S/log"; exit 0 ;;
    esac
    echo "stub: logs $*" >&2; exit 2 ;;
delete)
    case "$*" in
    "delete --raw /apis/batch/v1/namespaces/boss-dev/jobs/gate-seed-trial -f - "*) ;;
    *) echo "stub: a delete that is not the trial Job by its path: $*" >&2; exit 2 ;;
    esac
    cat > "$S/delete-body.json"
    want=$(jq -r .metadata.uid "$S/job.json")
    have=$(jq -r .preconditions.uid "$S/delete-body.json")
    if [ "${STUB_DELETE:-ok}" = refuse ] || [ "$have" != "$want" ]; then
        echo "Error from server (Conflict): Operation cannot be fulfilled on jobs.batch \"gate-seed-trial\": Precondition failed: UID in precondition: $have, UID in object meta: $want" >&2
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
    for tool in ["jq", "flock"] {
        let ok = Command::new(tool)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
        assert!(
            ok,
            "gate_seed_trial_sh: no {tool} on this box — the gate image has it, and a \
             trust-boundary test that cannot run must fail, never pass by returning early"
        );
    }
}

impl Cluster {
    /// Nothing standing in boss-dev; the trial pod, once made, prints `log`
    /// and exits `code` (the Job Complete on 0, Failed otherwise).
    fn new(name: &str, log: &str, code: i32) -> Self {
        needs_tools();
        let dir = scratch_dir(name);
        std::fs::create_dir_all(dir.join("bin")).expect("bin");
        std::fs::create_dir_all(dir.join("state")).expect("state");
        write_exec(&dir.join("bin/sudo"), STUB);
        // The script's wait sleeps between polls; here it returns at once.
        write_exec(&dir.join("bin/sleep"), "#!/bin/sh\nexit 0\n");
        let c = Cluster { dir };
        c.state("log", log);
        c.state("exit", &code.to_string());
        c.state("outcome", if code == 0 { "complete" } else { "failed" });
        c
    }

    /// The pod's life as the real Job script and helper produce it.
    fn real(name: &str, seed: Seed, action: &str) -> Self {
        let (log, code) = pod_log(name, seed, action);
        Self::new(name, &log, code)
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

    /// A previous trial Job standing in boss-dev, uid ...aa.
    fn plant_previous(&self, conditions: Value) {
        self.state(
            "job.json",
            &json!({"kind": "Job", "metadata": {"name": "gate-seed-trial", "namespace": "boss-dev",
                "uid": "6f1e9b99-0000-4000-8000-0000000000aa", "creationTimestamp": "2026-12-04T08:00:00Z"},
                "status": {"conditions": conditions}})
            .to_string(),
        );
    }
}

/// The lines of `out` the verb's declared `effect` matches, judged by the
/// runner's own engine (jq's `test`).
fn effect_lines(out: &str) -> Vec<String> {
    let re = verb()["effect"]
        .as_str()
        .expect("gate-seed-trial declares an `effect`")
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
fn gate_seed_trial_freezes_through_the_tree_s_job_and_reads_the_helper_back() {
    let c = Cluster::real("trial-freeze", Seed::AtHead, "freeze");
    let o = c.run(&["freeze", HEAD, TRIAL], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    // What the create was handed is the tree's manifest with its four
    // placeholders filled: the three values, and the gate's image as
    // gate-runner.yaml's YAML parse reads it — so the verb's awk and that
    // parse are held equal here (CLAUDE.md §9a).
    let image = the_gate_image();
    let want = std::fs::read_to_string(repo_root().join(MANIFEST))
        .expect("manifest")
        .replace("$GATE_SEED_TRIAL_ACTION", "freeze")
        .replace("$GATE_SEED_TRIAL_HEAD", HEAD)
        .replace("$GATE_SEED_TRIAL_ID", TRIAL)
        .replace("$GATE_SEED_TRIAL_IMAGE", &image);
    assert_eq!(
        c.read("sent.yaml"),
        want,
        "the tree's manifest, with only the three values and the gate's image substituted"
    );
    assert!(
        out.contains(&format!("runs in the gate's image {image}")),
        "the run names the image it applied:\n{out}"
    );
    // The whole log, every line the pod printed.
    for line in [
        format!("seed-refresh: frozen {HEAD} for trial {TRIAL}"),
        format!("gate-seed-trial: RESULT action=freeze head={HEAD} trial={TRIAL} exit=0"),
    ] {
        assert!(
            out.contains(&line),
            "the whole log — missing {line:?}:\n{out}"
        );
    }
    let hits = effect_lines(&out);
    assert_eq!(hits.len(), 1, "exactly one effect line:\n{out}");
    assert!(
        hits[0].starts_with(&format!(
            "gate-seed-trial: FROZEN seed head {HEAD} trial {TRIAL} — "
        )),
        "{hits:?}"
    );
    assert_eq!(
        c.calls()
            .iter()
            .filter(|l| l.starts_with("create "))
            .count(),
        1
    );
    assert!(
        !c.calls().iter().any(|l| l.starts_with("delete ")),
        "nothing stood, so nothing is removed: {:?}",
        c.calls()
    );
}

#[test]
fn the_check_and_the_thaw_read_back_as_their_own_effects() {
    for (action, word) in [("frozen", "STILL FROZEN"), ("thaw", "THAWED")] {
        let c = Cluster::real(&format!("trial-{action}"), Seed::Frozen, action);
        let o = c.run(&[action, HEAD, TRIAL], &[]);
        let out = text(&o);
        assert!(o.status.success(), "{action}: {out}");
        assert!(
            c.read("sent.yaml")
                .contains(&format!("{{name: SEED_TRIAL_ACTION, value: \"{action}\"}}")),
            "{action}: the action rides in its env value: {}",
            c.read("sent.yaml")
        );
        let hits = effect_lines(&out);
        assert_eq!(hits.len(), 1, "{action}: {out}");
        assert!(
            hits[0].starts_with(&format!(
                "gate-seed-trial: {word} seed head {HEAD} trial {TRIAL} — "
            )),
            "{action}: {hits:?}"
        );
    }
}

#[test]
fn a_helper_refusal_is_failed_with_its_own_words() {
    // A check of a seed nobody froze, a freeze of a seed already frozen by
    // this trial's twin, and a thaw with nothing to thaw — each the
    // helper's own refusal, carried by the Job's RESULT line.
    for (tag, seed, action, words) in [
        (
            "check-unfrozen",
            Seed::AtHead,
            "frozen",
            "no freeze recorded for trial",
        ),
        (
            "thaw-unfrozen",
            Seed::AtHead,
            "thaw",
            "no freeze recorded for trial",
        ),
    ] {
        let c = Cluster::real(&format!("trial-refused-{tag}"), seed, action);
        let o = c.run(&[action, HEAD, TRIAL], &[]);
        let out = text(&o);
        assert_eq!(o.status.code(), Some(1), "{tag}: {out}");
        assert!(out.contains("gate-seed-trial: FAILED"), "{tag}: {out}");
        assert!(out.contains(words), "{tag}: the helper's words: {out}");
        assert!(
            out.contains("exit 1"),
            "{tag}: the helper's exit, from its RESULT line: {out}"
        );
        assert!(effect_lines(&out).is_empty(), "{tag}: {out}");
    }
}

#[test]
fn bad_arguments_are_refused_before_any_door() {
    let upper_head = HEAD.to_uppercase();
    let upper_trial = TRIAL.to_uppercase();
    let cases: Vec<Vec<&str>> = vec![
        vec![],
        vec!["freeze", HEAD],
        vec!["freeze", HEAD, TRIAL, "extra"],
        vec!["refresh", HEAD, TRIAL],
        vec!["maintain", HEAD, TRIAL],
        vec!["FREEZE", HEAD, TRIAL],
        vec!["freeze", &HEAD[..39], TRIAL],
        vec!["freeze", &upper_head, TRIAL],
        vec!["freeze", HEAD, "12345678-9abc-4def-8123"],
        vec!["freeze", HEAD, &upper_trial],
        vec!["freeze", HEAD, "--all"],
        vec!["freeze", "$(true)", TRIAL],
    ];
    for args in cases {
        let c = Cluster::new("trial-bad-args", "", 0);
        let o = c.run(&args, &[]);
        let out = text(&o);
        assert_eq!(o.status.code(), Some(78), "{args:?}: {out}");
        assert!(out.contains("gate-seed-trial: REFUSED"), "{args:?}: {out}");
        assert!(
            c.calls().is_empty(),
            "{args:?}: no door opened: {:?}",
            c.calls()
        );
    }
}

#[test]
fn a_trial_job_still_running_is_never_touched() {
    let c = Cluster::new("trial-job-running", "", 0);
    c.plant_previous(json!([]));
    let o = c.run(&["thaw", HEAD, TRIAL], &[]);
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
fn a_finished_trial_job_is_captured_then_removed_by_uid_before_the_new_one() {
    let c = Cluster::real("trial-job-finished", Seed::Frozen, "frozen");
    c.plant_previous(json!([{"type": "Complete", "status": "True"}]));
    let o = c.run(&["frozen", HEAD, TRIAL], &[]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let captured = out
        .find("seed-refresh: an earlier action, captured before its removal")
        .unwrap_or_else(|| panic!("the previous Job's log is printed: {out}"));
    let removed = out
        .find("removed the previous trial Job")
        .unwrap_or_else(|| panic!("the removal is read back and said: {out}"));
    assert!(captured < removed, "capture before delete: {out}");
    let calls = c.calls();
    let del = calls.iter().position(|l| l.starts_with("delete --raw "));
    let create = calls.iter().position(|l| l.starts_with("create "));
    assert!(
        matches!((del, create), (Some(d), Some(n)) if d < n),
        "one delete, then the create: {calls:?}"
    );
    let body: Value =
        serde_json::from_str(&c.read("delete-body.json")).expect("the delete carried a body");
    assert_eq!(
        body["preconditions"]["uid"],
        "6f1e9b99-0000-4000-8000-0000000000aa"
    );
    assert_eq!(effect_lines(&out).len(), 1, "{out}");

    for (mode, why) in [
        ("refuse", "Precondition failed"),
        ("noop", "not read back gone"),
    ] {
        let c = Cluster::new("trial-job-stays", "", 0);
        c.plant_previous(json!([{"type": "Failed", "status": "True"}]));
        let o = c.run(&["thaw", HEAD, TRIAL], &[("STUB_DELETE", mode)]);
        let out = text(&o);
        assert_eq!(o.status.code(), Some(1), "{mode}: {out}");
        assert!(out.contains(why), "{mode}: {out}");
        assert!(!c.created(), "{mode}: {:?}", c.calls());
        assert!(effect_lines(&out).is_empty(), "{mode}: {out}");
    }
}

#[test]
fn a_missing_or_garbled_result_line_cannot_answer() {
    let said = format!("seed-refresh: frozen {HEAD} for trial {TRIAL}\n");
    let result = |action: &str, trial: &str, exit: &str| {
        format!("gate-seed-trial: RESULT action={action} head={HEAD} trial={trial} exit={exit}\n")
    };
    let other = "87654321-9abc-4def-8123-456789abcdef";
    // (case, log, pod exit) — the Job Complete on a 0, Failed otherwise.
    let cases: Vec<(&str, String, i32)> = vec![
        ("no RESULT line", said.clone(), 0),
        ("no line at all", String::new(), 0),
        (
            "two RESULT lines",
            format!(
                "{said}{}{}",
                result("freeze", TRIAL, "0"),
                result("freeze", TRIAL, "0")
            ),
            0,
        ),
        (
            "another trial",
            format!("{said}{}", result("freeze", other, "0")),
            0,
        ),
        (
            "another action",
            format!("{said}{}", result("thaw", TRIAL, "0")),
            0,
        ),
        (
            "a garbled exit",
            format!("{said}{}", result("freeze", TRIAL, "zero")),
            0,
        ),
        (
            "RESULT says 1 while the pod says 0",
            format!("{said}{}", result("freeze", TRIAL, "1")),
            0,
        ),
        (
            "RESULT says 0 while the pod says 1",
            format!("{said}{}", result("freeze", TRIAL, "0")),
            1,
        ),
        (
            "exit 0 with no helper line",
            result("freeze", TRIAL, "0"),
            0,
        ),
        (
            "the helper's line for another trial",
            format!(
                "seed-refresh: frozen {HEAD} for trial {other}\n{}",
                result("freeze", TRIAL, "0")
            ),
            0,
        ),
    ];
    for (case, log, code) in cases {
        let c = Cluster::new("trial-cannot-answer", &log, code);
        let o = c.run(&["freeze", HEAD, TRIAL], &[]);
        let out = text(&o);
        assert_eq!(o.status.code(), Some(1), "{case}: {out}");
        assert!(
            out.contains("gate-seed-trial: CANNOT ANSWER"),
            "{case}: {out}"
        );
        assert!(effect_lines(&out).is_empty(), "{case}: {out}");
    }
}

#[test]
fn a_trial_job_that_never_ran_cannot_answer() {
    let c = Cluster::new("trial-deadline", "", 0);
    c.state("outcome", "deadline");
    let o = c.run(&["freeze", HEAD, TRIAL], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(out.contains("gate-seed-trial: CANNOT ANSWER"), "{out}");
    assert!(out.contains("DeadlineExceeded"), "the Job's reason: {out}");
    assert!(effect_lines(&out).is_empty(), "{out}");
}

#[test]
fn a_gate_line_the_verb_cannot_read_as_one_image_is_refused_before_any_door() {
    // A checkout whose gate-runner.yaml names the gate container twice:
    // the image the trial pod would run in is not one fact, so nothing is
    // opened (backlog dafb35b4, prove-gate-volume's rule).
    let c = Cluster::new("trial-gate-line", "", 0);
    let tree = c.dir.join("tree");
    for sub in [
        "infra/forge",
        "infra/gate-runner",
        "infra/lib",
        "infra/estate",
    ] {
        std::fs::create_dir_all(tree.join(sub)).expect("tree");
    }
    for sub in ["infra/lib", "infra/estate"] {
        let ok = Command::new("cp")
            .arg("-R")
            .arg(repo_root().join(sub).join("."))
            .arg(tree.join(sub))
            .status()
            .expect("cp runs");
        assert!(ok.success(), "copy {sub}");
    }
    for file in [SCRIPT, MANIFEST] {
        std::fs::copy(repo_root().join(file), tree.join(file)).expect("copy");
    }
    let runner = std::fs::read_to_string(repo_root().join(RUNNER)).expect("gate-runner");
    let name = runner
        .lines()
        .find(|l| l.trim() == "- name: gate")
        .expect("the gate container");
    let image = runner
        .lines()
        .skip_while(|l| *l != name)
        .nth(1)
        .expect("the line after the gate's name");
    write_file(
        &tree.join(RUNNER),
        &format!("{runner}---\n{name}\n{image}\n"),
    );
    let o = c.run_script(&tree.join(SCRIPT), &["freeze", HEAD, TRIAL], &[]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(78), "{out}");
    assert!(out.contains("gate-runner.yaml"), "names the file: {out}");
    assert!(c.calls().is_empty(), "no door opened: {:?}", c.calls());
}

#[test]
fn the_verb_file_bounds_what_a_packet_can_ask_and_says_why_it_takes_no_passkey() {
    let v = verb();
    assert_eq!(v["hosts"], json!(["forge"]));
    assert_eq!(v["argv"], json!([SCRIPT, "{1}", "{2}", "{3}"]));
    let ps = v["params"].as_array().cloned().unwrap_or_default();
    let names: Vec<&str> = ps.iter().filter_map(|p| p["name"].as_str()).collect();
    assert_eq!(names, ["action", "head", "trial"]);
    assert_eq!(
        ps[0]["one_of"],
        json!(["freeze", "frozen", "thaw"]),
        "a literal list: never refresh or maintain, the gate's own"
    );
    for p in &ps {
        assert!(
            p.get("default").is_none() && p.get("optional").is_none(),
            "{p}: every value is named"
        );
    }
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
    let timeout = v["timeout"].as_u64().expect("a declared timeout");
    let deadline = the_job()["spec"]["activeDeadlineSeconds"]
        .as_u64()
        .expect("deadline");
    assert!(
        timeout > deadline + 120,
        "the runner's timeout ({timeout}s) outlasts the Job's deadline ({deadline}s), the wait's margin and the door's first pull"
    );
}
