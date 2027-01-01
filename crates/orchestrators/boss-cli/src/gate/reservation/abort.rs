//! The exact running test is measured before the write-once abort receipt
//! authorizes one delivery attempt. The gate remains the verdict's producer.

use std::time::Duration;

use boss_jobs::conditional_metadata::{Expected, StepExpectation};
use serde_json::Map;

use super::*;

const KEY: &str = "gate_abort";
const PROBE: &[u8] = include_bytes!("hang_probe.py");
const NAMESPACE: &str = "boss-dev";
type Clock = fn() -> chrono::DateTime<chrono::Utc>;

fn text_at<'a>(record: &'a Value, path: &str) -> Result<&'a str> {
    record
        .pointer(path)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .with_context(|| format!("missing {path} in the observed record"))
}

fn sole_item<'a>(list: &'a Value, kind: &str) -> Result<&'a Value> {
    match list["items"].as_array().map(Vec::as_slice) {
        Some([item]) => Ok(item),
        _ => bail!("expected exactly one {kind} in the live gate identity read"),
    }
}

#[derive(Debug, PartialEq, Serialize)]
struct Target {
    job: String,
    job_uid: String,
    pod: String,
    pod_uid: String,
    container_id: String,
    sidecars: Vec<(String, String, u64)>,
    deadline: chrono::DateTime<chrono::Utc>,
}

impl Target {
    fn observe(job: &Value, pod: &Value, wanted: &str) -> Result<Self> {
        let job_name = text_at(job, "/metadata/name")?;
        let job_uid = text_at(job, "/metadata/uid")?;
        let pod_uid = text_at(pod, "/metadata/uid")?;
        if pod_uid != wanted {
            bail!("requested pod UID {wanted} differs from observed {pod_uid}");
        }
        let owners = pod["metadata"]["ownerReferences"].as_array();
        if !owners.is_some_and(|owners| {
            owners
                .iter()
                .filter(|owner| owner["controller"] == true)
                .count()
                == 1
                && owners.iter().any(|owner| {
                    owner["controller"] == true
                        && owner["kind"] == "Job"
                        && owner["name"] == job_name
                        && owner["uid"] == job_uid
                })
        }) {
            bail!("pod does not have the exact gate Job as its controller");
        }
        if !job["metadata"]["deletionTimestamp"].is_null()
            || !pod["metadata"]["deletionTimestamp"].is_null()
            || !matches!(pod["status"]["phase"].as_str(), Some("Running" | "Pending"))
        {
            bail!("the exact gate Job and its live pod are not both available");
        }
        // Native Kubernetes sidecars are restartable init containers. The
        // manifest's optional seed refresh is a regular container, which is
        // not a dependency of the test. Refuse unread or restarting sidecars.
        let init = pod["spec"]["initContainers"]
            .as_array()
            .context("pod's init and sidecar specification is unreadable")?;
        // The one-shot gate is an init container on current Jobs and was
        // a regular container on older Jobs. Find it in its declared lane.
        let gate_is_init = init.iter().any(|item| item["name"] == "gate");
        let gate_status_path = if gate_is_init {
            "/status/initContainerStatuses"
        } else {
            "/status/containerStatuses"
        };
        let gate = running_container(pod, gate_status_path, "gate")?;
        let mut sidecars = Vec::new();
        for sidecar in init.iter().filter(|item| item["restartPolicy"] == "Always") {
            let name = text_at(sidecar, "/name")?;
            let status = running_container(pod, "/status/initContainerStatuses", name)?;
            if status["ready"] != true {
                bail!("gate sidecar {name} is not ready");
            }
            sidecars.push((
                name.into(),
                text_at(status, "/containerID")?.into(),
                status["restartCount"]
                    .as_u64()
                    .context("sidecar restart count missing")?,
            ));
        }
        if !init
            .iter()
            .any(|item| item["name"] == "postgres" && item["restartPolicy"] == "Always")
        {
            bail!("the gate's Postgres sidecar is absent from the observed pod");
        }
        let seconds = job["spec"]["activeDeadlineSeconds"]
            .as_i64()
            .filter(|n| (1..=10_800).contains(n))
            .context("gate Job has no bounded active deadline")?;
        let start = chrono::DateTime::parse_from_rfc3339(text_at(job, "/status/startTime")?)?
            .with_timezone(&chrono::Utc);
        let deadline = start
            .checked_add_signed(chrono::Duration::seconds(seconds))
            .context("gate Job deadline exceeds the clock range")?;
        Ok(Self {
            job: job_name.into(),
            job_uid: job_uid.into(),
            pod: text_at(pod, "/metadata/name")?.into(),
            pod_uid: pod_uid.into(),
            container_id: text_at(gate, "/containerID")?.into(),
            sidecars,
            deadline,
        })
    }
}

fn running_container<'a>(pod: &'a Value, status_path: &str, name: &str) -> Result<&'a Value> {
    let mut matches = pod
        .pointer(status_path)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|item| item["name"] == name);
    let item = matches
        .next()
        .with_context(|| format!("container {name} has no readable status"))?;
    if matches.next().is_some() || !item["state"]["running"].is_object() {
        bail!("container {name} is not uniquely Running");
    }
    Ok(item)
}

async fn native_json(doors: &Doors<'_>, args: &[&str]) -> Result<Value> {
    let output = native_read(doors, NAMESPACE, args).await?;
    if !output.status.success() {
        bail!(
            "gate identity read failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

async fn target(doors: &Doors<'_>, packet: &str, pod_uid: &str) -> Result<Target> {
    let jobs = native_json(
        doors,
        &[
            "get",
            "jobs",
            "-l",
            &gate_identity_selector(packet),
            "-o",
            "json",
        ],
    )
    .await?;
    let job = sole_item(&jobs, "gate Job")?;
    let owner = text_at(job, "/metadata/uid")?;
    // UUID validation makes this an exact selector with no input syntax.
    Uuid::parse_str(owner).context("gate Job UID is not a UUID")?;
    let selector = format!("batch.kubernetes.io/controller-uid={owner}");
    let pods = native_json(doors, &["get", "pods", "-l", &selector, "-o", "json"]).await?;
    Target::observe(job, sole_item(&pods, "gate pod")?, pod_uid)
}

fn require_open_gate(row: &Value) -> Result<&Value> {
    if row["kind"] != "gate-run" || row["status"] != "open" {
        bail!("an open gate-run is required");
    }
    let verdict = crate::train::find_step(row, "record-verdict", "Record the receipt")
        .context("gate-run has no readable verdict step")?;
    if !matches!(verdict["status"].as_str(), Some("ready" | "active"))
        || verdict.pointer("/metadata/verdict").is_some()
    {
        bail!("the gate verdict has already been judged or is unavailable");
    }
    Ok(verdict)
}

fn require_gate_target(row: &Value, target: &Target) -> Result<()> {
    let metadata = &row["metadata"];
    if metadata.get("gate_orphan_claim").is_some() {
        bail!("gate has a protected negative decision");
    }
    if let Some(observation) = metadata.get(model::OBSERVATION) {
        if !model::native_observed(metadata)
            || observation["uid"] != target.job_uid
            || observation["name"] != target.job
            || observation["namespace"] != NAMESPACE
        {
            bail!("live Job disagrees with the gate packet's immutable native observation");
        }
    } else if metadata.get(model::INTENT).is_some() {
        bail!("gate has an unconfirmed native launch intent");
    }
    Ok(())
}

async fn observe_test(
    doors: &Doors<'_>,
    packet: &str,
    target: &Target,
    binary: &str,
    delivery: Option<(&str, &Value)>,
) -> Result<Vec<u8>> {
    let mut command = native_command(doors, NAMESPACE);
    let operation = delivery.map_or("probe", |(operation, _)| operation);
    command.args([
        "exec",
        "-i",
        &target.pod,
        "-c",
        "gate",
        "--",
        "python3",
        "-I",
        "-B",
        "-",
        operation,
        packet,
        &target.job,
        &target.job_uid,
        &target.pod_uid,
        binary,
    ]);
    if let Some((_, proof)) = delivery {
        command.arg(serde_json::to_string(proof)?);
    }
    let seconds = if delivery.is_some() { 45 } else { 150 };
    let observation = native_create_with_bound(command, PROBE, Duration::from_secs(seconds)).await;
    // The program's successful stdout is the complete snapshot. A
    // transport error may have seen only a prefix, so never attach it.
    match observation {
        NativeCreate::Spawned {
            status: Some(0),
            stdout,
            input_error: None,
            wait_error: None,
            stdout_error: None,
            stderr_error: None,
            ..
        } => Ok(stdout),
        NativeCreate::Spawned {
            stderr, wait_error, ..
        } => bail!(
            "gate test {operation} failed or was interrupted: {} {}",
            wait_error.as_deref().unwrap_or_default(),
            String::from_utf8_lossy(&stderr).trim(),
        ),
        NativeCreate::NotSpawned { os_error, .. } => {
            bail!("could not start gate test {operation}: {os_error}")
        }
    }
}

fn existing(
    record: &Value,
    pod_uid: &str,
    binary: &str,
) -> Result<Option<chrono::DateTime<chrono::Utc>>> {
    let Some(abort) = record.pointer("/metadata/gate_abort") else {
        return Ok(None);
    };
    if abort["target"]["pod_uid"] != pod_uid || abort["binary"] != binary {
        bail!("gate already carries an abort for a different exact pod and test binary");
    }
    let deadline = chrono::DateTime::parse_from_rfc3339(text_at(abort, "/target/deadline")?)?
        .with_timezone(&chrono::Utc);
    Ok(Some(deadline))
}

fn terminal(job: &Value) -> Result<Option<&Value>> {
    if job["status"] == "open" {
        return Ok(None);
    }
    let step = crate::train::find_step(job, "record-verdict", "Record the receipt")
        .context("gate has no verdict record")?;
    if !crate::train::step_done(Some(step)) {
        bail!("gate is no longer open, but its verdict has not been observed");
    }
    let record = &step["metadata"];
    text_at(record, "/verdict")?;
    Ok(Some(record))
}

async fn readback(
    doors: &Doors<'_>,
    packet: &str,
    deadline: chrono::DateTime<chrono::Utc>,
    clock: Clock,
) -> Result<()> {
    loop {
        let row = read_on(doors, packet).await?;
        if let Some(verdict) = terminal(&row)? {
            println!(
                "gate-run {packet} recorded {} with abort effect {}",
                verdict["verdict"],
                verdict["abort_effect"].as_str().unwrap_or("unrecorded"),
            );
            return Ok(());
        }
        if clock() >= deadline {
            bail!(
                "gate-run {packet} has a recorded abort request but its terminal was not observed"
            );
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

fn selector(proof: &Value) -> Result<String> {
    // Match the wide runner's rerun line. This says which Cargo target
    // the recorded executable belongs to, for the verdict's effect.
    let package = text_at(proof, "/artifact/package_id")?;
    let package = if let Some((_, fragment)) = package.rsplit_once('#') {
        fragment.split_once('@').map_or_else(
            || {
                package
                    .split('#')
                    .next()
                    .and_then(|url| url.rsplit('/').next())
                    .unwrap_or("")
            },
            |(name, _)| name,
        )
    } else {
        package.split_whitespace().next().unwrap_or("")
    };
    let name = text_at(proof, "/artifact/target/name")?;
    let kind = text_at(proof, "/artifact/target/kind/0")?;
    let cargo_name = |name: &str| {
        !name.is_empty()
            && name.len() <= 128
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    };
    if !cargo_name(package) || !cargo_name(name) {
        bail!("test binary's Cargo package or target name is invalid");
    }
    match kind {
        "lib" | "rlib" | "proc-macro" => Ok(["-p", package, "--lib"].join(" ")),
        "test" | "bin" | "example" | "bench" => Ok(format!("-p {package} --{kind} {name}")),
        _ => bail!("unrecognized Cargo test target kind {kind}"),
    }
}

fn make_command(packet: &str, row: &Value, record: Value) -> Result<Command> {
    let verdict = require_open_gate(row)?;
    let metadata = row["metadata"]
        .as_object()
        .context("gate metadata unread")?;
    let mut expected = std::collections::BTreeMap::new();
    for key in [
        KEY,
        model::OBSERVATION,
        model::INTENT,
        "gate_orphan_claim",
        "sha",
    ] {
        expected.insert(
            key.into(),
            Expected {
                present: metadata.contains_key(key),
                value: metadata.get(key).cloned().unwrap_or(Value::Null),
            },
        );
    }
    if expected[KEY].present {
        bail!("gate already carries an abort");
    }
    let identity = serde_json::to_vec(&json!([
        KEY,
        packet,
        record["target"]["pod_uid"],
        record["pid"],
        record["pid_starttime"],
        record["binary"],
    ]))?;
    Ok(Command {
        contract_version: 2,
        // One target has one operation key. The invocation id in the
        // patch means a competing process cannot adopt this one's claim.
        idempotency_key: Uuid::new_v5(&Uuid::NAMESPACE_OID, &identity),
        expected,
        patch: Map::from_iter([(KEY.into(), record)]),
        // The gate-run protocol declares no immutable `gate_abort`, and
        // the door refuses a binding its pin does not declare. What makes
        // this write-once here is `expected`: the key must be absent.
        immutable_keys: vec![],
        guarded_keys: vec![],
        // The verdict can be written before the packet closes. Compare
        // its step under the same lock that records the abort intent.
        expected_step: Some(StepExpectation {
            id: serde_json::from_value(verdict["id"].clone())?,
            status: serde_json::from_value(verdict["status"].clone())?,
            metadata: [(
                "verdict".into(),
                Expected {
                    present: false,
                    value: Value::Null,
                },
            )]
            .into(),
            metadata_sha256: None,
        }),
    })
}

fn require_abort_receipt(result: Result<Receipt>, actor: &str) -> Result<()> {
    let receipt = result.context("abort write did not return its exact receipt; no signal sent")?;
    if receipt.contract_version != 2
        || receipt.actor != actor
        || receipt.event_id.is_nil()
        || receipt.receipt_event_id.is_none_or(|id| id.is_nil())
    {
        bail!("stored abort does not match its author and exact receipt; no signal sent");
    }
    Ok(())
}

fn require_abort_readback(row: &Value, record: &Value) -> Result<()> {
    if row["metadata"][KEY] != *record {
        bail!("the packet does not carry the abort just recorded; no signal sent");
    }
    Ok(())
}

pub(crate) async fn run(
    packet_ref: &str,
    pod: &str,
    binary: &str,
    reason: &str,
    dry: bool,
    clock: Clock,
) -> Result<()> {
    let uid = Uuid::parse_str(pod).context("--pod requires the exact pod UID")?;
    let pod = uid.to_string();
    let (target_name, suffix) = binary
        .rsplit_once('-')
        .context("expected Cargo executable basename")?;
    if reason.trim().is_empty()
        || reason.len() > 2048
        || target_name.is_empty()
        || binary.len() > 128
        || !target_name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        || suffix.len() != 16
        || !suffix
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        bail!("a nonempty bounded --reason and exact test binary basename are required");
    }
    let http = crate::sor_client::machine_client()?;
    let doors = Doors::live(&http)?;
    doors
        .caller
        .as_ref()
        .context("gate abort requires a signed caller")?;
    let packet = crate::job::fetch_and_resolve(&http, packet_ref).await?;
    let row = read_on(&doors, &packet).await?;
    if row["kind"] != "gate-run" {
        bail!("the target is not a gate-run");
    }
    if let Some(deadline) = existing(&row, &pod, binary)? {
        println!(
            "gate-run {packet}: matching abort is already recorded. This run sends no signal, and whether the \
             first one did is not known here; waiting for the gate's own verdict"
        );
        return readback(&doors, &packet, deadline, clock).await;
    }
    require_open_gate(&row)?;
    let metadata = model::source_metadata(&row["metadata"]).map_err(anyhow::Error::msg)?;
    let head = text_at(metadata, "/sha")?;
    if head.len() != 40
        || !head
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        bail!("gate-run does not record a full frozen source SHA");
    }
    let native_target = target(&doors, &packet, &pod).await?;
    require_gate_target(&row, &native_target)?;
    if native_target.deadline <= clock() + chrono::Duration::seconds(120) {
        bail!("the gate Job will reach its native deadline before a complete probe could finish");
    }
    let bytes = observe_test(&doors, &packet, &native_target, binary, None).await?;
    let proof: Value = serde_json::from_slice(&bytes)?;
    let target_selector = selector(&proof)?;
    let process = proof["identity"]["pid"]
        .as_u64()
        .context("probe returned no PID")?;
    let start = proof["identity"]["start"]
        .as_u64()
        .context("probe returned no process start")?;
    let accepted = json!({"identity": proof["identity"], "sample": proof["probe"]["after"]});
    if serde_json::to_vec(&accepted)?.len() > 32 * 1024 {
        bail!("probe identity and thread sample exceed the native delivery bound");
    }
    if dry {
        println!("gate-run {packet}: {binary} pid {process} start {start} passed the hang probe");
        return Ok(());
    }
    capability_on(&doors).await?;
    let actor = submission::canonical_actor(&doors, &packet).await?;
    // The attachment door verifies the packet target and reads the bytes
    // back by id and hash before it returns the attachment reference.
    let snapshot = retain(&doors, &packet, &bytes).await?;
    eprintln!(
        "gate-run {packet}: snapshot {} read back with SHA-256 {}",
        snapshot.file_id, snapshot.sha256
    );
    let row = read_on(&doors, &packet).await?;
    require_open_gate(&row)?;
    require_gate_target(&row, &native_target)?;
    if model::source_metadata(&row["metadata"]).map_err(anyhow::Error::msg)?["sha"] != head
        || target(&doors, &packet, &pod).await? != native_target
        || native_target.deadline <= clock()
    {
        bail!("gate source, native runner or deadline changed after snapshot; abort not recorded");
    }
    let record = json!({
        "actor": actor,
        "agent_run": std::env::var("BOSS_AGENT_RUN").ok(),
        "reason": reason,
        "check": "test",
        "binary": binary,
        "selector": target_selector,
        "sha": head,
        "target": native_target,
        "pid": process,
        "pid_starttime": start,
        "snapshot": {
            "file_id": snapshot.file_id,
            "sha256": snapshot.sha256,
            "size_bytes": snapshot.size_bytes,
        },
        "invocation_id": Uuid::new_v4(),
        "requested_at": clock(),
    });
    let command = make_command(&packet, &row, record.clone())?;
    require_abort_receipt(apply_on(&doors, &packet, &command).await, &actor)?;
    let row = read_on(&doors, &packet)
        .await
        .context("abort receipt recorded but packet readback failed; no signal sent")?;
    require_abort_readback(&row, &record)?;
    for operation in ["terminate", "finish"] {
        let outcome = deliver_signal(
            &doors,
            &packet,
            &native_target,
            binary,
            operation,
            &accepted,
            clock,
        )
        .await;
        match outcome {
            Ok(true) => {
                println!("gate-run {packet}: exit of the exact test process observed");
                break;
            }
            Ok(false) => {
                eprintln!("gate-run {packet}: process exit not observed after {operation}")
            }
            Err(error) => {
                eprintln!(
                    "gate-run {packet}: abort recorded; {operation} did not return cleanly: {error:#}"
                );
                break;
            }
        }
    }
    readback(&doors, &packet, native_target.deadline, clock).await
}

async fn deliver_signal(
    doors: &Doors<'_>,
    packet: &str,
    native_target: &Target,
    binary: &str,
    operation: &str,
    accepted: &Value,
    clock: Clock,
) -> Result<bool> {
    let row = read_on(doors, packet).await?;
    require_open_gate(&row).context("gate verdict moved before the next signal")?;
    require_gate_target(&row, native_target)?;
    if target(doors, packet, &native_target.pod_uid).await? != *native_target
        || native_target.deadline <= clock()
    {
        bail!("native runner or its deadline changed before the next signal");
    }
    let body = observe_test(
        doors,
        packet,
        native_target,
        binary,
        Some((operation, accepted)),
    )
    .await?;
    serde_json::from_slice::<Value>(&body)?["process_exit_observed"]
        .as_bool()
        .context("delivery reply did not distinguish observed and unobserved exit")
}

/// What the recorded abort did to the verdict. `run` must have been read
/// AFTER the gate's end was seen: the abort is on the packet before its
/// signal is sent, so only a later read is sure to hold it.
pub(crate) fn effect(run: &Value, verdict: &str, receipt: Option<&Value>) -> Value {
    let Some(record) = run.pointer("/metadata/gate_abort") else {
        return Value::Null;
    };
    let Some(selector) = record.get("selector").and_then(Value::as_str) else {
        return Value::Null;
    };
    let Some(receipt) = receipt.filter(|_| verdict != "lost") else {
        return json!("undelivered");
    };
    let prefix = format!("error: test failed, to rerun pass `{selector}` ");
    let matches = |line: &str| {
        matches!(
            line.trim_start().strip_prefix(&prefix),
            Some(
                "(exit status: 143, signal: 15, SIGTERM)"
                    | "(exit status: 137, signal: 9, SIGKILL)"
            )
        )
    };
    let fails: Vec<&str> = receipt["fails"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let excerpt = receipt
        .pointer("/fails_excerpt/test")
        .and_then(Value::as_str);
    let ended_by_the_signal = fails
        .iter()
        .filter_map(|entry| entry.strip_prefix("test: | "))
        .any(matches)
        || excerpt.is_some_and(|excerpt| excerpt.lines().any(matches));
    let test_failed = excerpt.is_some() || fails.iter().any(|entry| entry.starts_with("test:"));
    json!(if verdict != "failed" {
        "superseded"
    } else if ended_by_the_signal {
        "delivered"
    } else if test_failed {
        // Both are cut to a length, so when another test failed as well
        // the killed one's line may be what was cut.
        "unproven"
    } else {
        "superseded"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate() -> Value {
        json!({
            "kind": "gate-run",
            "status": "open",
            "metadata": {"sha": "abcdef"},
            "steps": [{"id":"71cfe7e9-a738-4e38-89c9-faa1918a5d09", "spec_slug": "record-verdict", "status": "ready"}],
        })
    }

    #[test]
    fn the_hang_probe_measures_and_ends_only_a_hung_test() {
        let output = std::process::Command::new("python3")
            .args([
                "-I",
                "-B",
                "crates/orchestrators/boss-cli/src/gate/reservation/hang_probe_test.py",
            ])
            .current_dir(boss_testing::repo_root())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn gated_abort_requires_an_open_unjudged_gate_and_an_absent_command() {
        let mut row = gate();
        require_open_gate(&row).unwrap();
        let command = make_command("gate-a", &row, json!({"pid": 31})).unwrap();
        assert!(!command.expected[KEY].present);
        assert!(command.immutable_keys.is_empty());
        assert_eq!(command.patch[KEY], json!({"pid": 31}));
        let competitor =
            make_command("gate-a", &row, json!({"pid": 31, "invocation_id": "other"})).unwrap();
        assert_eq!(command.idempotency_key, competitor.idempotency_key);
        assert_ne!(command, competitor);
        row["steps"][0]["metadata"]["verdict"] = json!("failed");
        assert!(require_open_gate(&row).is_err());
        row["steps"][0]["metadata"] = json!({});
        row["metadata"][KEY] = json!({"pid": 31});
        assert!(make_command("gate-a", &row, json!({"pid": 99})).is_err());
        assert!(existing(&row, "another-pod", "new-binary").is_err());
    }

    #[tokio::test]
    async fn only_an_exact_v2_abort_receipt_allows_delivery() {
        use boss_core::actor::ActorId;
        use boss_core::job::{Job, JobStatus, Priority, Step, StepStatus, Subject};
        use boss_core::publisher::EventStamp;
        use boss_jobs::{InMemoryJobs, JobsRepository};

        let repo = InMemoryJobs::new();
        let stamp = EventStamp::new("jobs", ActorId::Automation("abort-fixture".into()));
        let actor = stamp.actor().to_string();
        let mut job = Job::new(
            "gate-run",
            Subject::new("custom", "gate"),
            "Synthetic gate abort",
            &actor,
            Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 12, 24).unwrap(),
        );
        job.status = JobStatus::Open;
        job.metadata = json!({"sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"});
        let mut step = Step::new(job.id, "task", "Record the receipt", 1);
        step.spec_slug = Some("record-verdict".into());
        step.status = StepStatus::Ready;
        repo.create_job(&job).await.unwrap();
        repo.add_step(&step).await.unwrap();
        let row =
            json!({"kind":"gate-run", "status":"open", "metadata":job.metadata, "steps":[step]});
        let record = json!({
            "actor": actor,
            "target": {"pod_uid":"exact-pod","deadline":"2026-12-24T15:00:00Z"},
            "binary":"smoke-1234567890abcdef",
            "selector":"-p boss-cli --lib",
            "pid":42,
            "pid_starttime":100,
        });
        let command = make_command(&job.id.to_string(), &row, record.clone()).unwrap();

        // A natural verdict persisted before the conditional write is a
        // refusal even while the job row and step status are still open.
        let verdict = Map::from_iter([("verdict".into(), json!("green"))]);
        repo.merge_step_metadata_at(&step.id, &verdict, &stamp)
            .await
            .unwrap();
        let refused = repo
            .conditional_job_metadata_at(&job.id, &command, None, &stamp)
            .await;
        assert!(require_abort_receipt(refused.map_err(Into::into), &actor).is_err());
        let current = repo.get_job(&job.id).await.unwrap().unwrap();
        assert!(current.metadata.get(KEY).is_none());

        let absent = Map::from_iter([("verdict".into(), Value::Null)]);
        repo.merge_step_metadata_at(&step.id, &absent, &stamp)
            .await
            .unwrap();
        let outcome = repo
            .conditional_job_metadata_decision_at(&job.id, &command, None, &stamp)
            .await
            .unwrap();
        assert!(outcome.applied);

        // The former v1 request really can persist its intent, yet
        // supplies no paired event ID to authorize signal delivery.
        let legacy_repo = InMemoryJobs::new();
        legacy_repo.create_job(&job).await.unwrap();
        let legacy = Command {
            contract_version: 1,
            expected_step: None,
            ..command.clone()
        };
        let v1 = legacy_repo
            .conditional_job_metadata_at(&job.id, &legacy, None, &stamp)
            .await
            .unwrap();
        assert!(v1.receipt_event_id.is_none());
        assert_eq!(v1.job.metadata[KEY], record);
        assert!(require_abort_receipt(Ok(v1), &actor).is_err());
        let mut missing_pair = outcome.receipt.clone();
        missing_pair.receipt_event_id = None;
        assert!(require_abort_receipt(Ok(missing_pair), &actor).is_err());
        assert!(require_abort_receipt(Ok(outcome.receipt.clone()), "different actor").is_err());
        require_abort_receipt(Ok(outcome.receipt.clone()), &actor).unwrap();

        let current = repo.get_job(&job.id).await.unwrap().unwrap();
        let row = serde_json::to_value(current).unwrap();
        require_abort_readback(&row, &record).unwrap();
        assert!(require_abort_readback(&row, &json!({"pid":43})).is_err());
        assert!(existing(&row, "another-pod", "smoke-1234567890abcdef").is_err());
        assert!(
            existing(&row, "exact-pod", "smoke-1234567890abcdef")
                .unwrap()
                .is_some()
        );

        let replay = repo
            .conditional_job_metadata_decision_at(&job.id, &command, None, &stamp)
            .await
            .unwrap();
        assert!(!replay.applied);
        assert_eq!(replay.receipt, outcome.receipt);
        assert_eq!(effect(&row, "lost", None), json!("undelivered"));
        let receipt = json!({"fails":[
            "test: | error: test failed, to rerun pass `-p boss-cli --lib` (exit status: 143, signal: 15, SIGTERM)"
        ]});
        assert_eq!(effect(&row, "failed", Some(&receipt)), json!("delivered"));
    }

    #[test]
    fn cargo_selector_matches_the_wide_runners_rerun_arguments() {
        let mut proof = json!({"artifact": {
            "package_id":"path+file:///workspace/source/boss-cli#1.0.0",
            "target":{"kind":["lib"],"name":"boss_cli"}
        }});
        assert_eq!(selector(&proof).unwrap(), "-p boss-cli --lib");
        proof["artifact"]["target"] = json!({"kind":["test"],"name":"smoke"});
        assert_eq!(selector(&proof).unwrap(), "-p boss-cli --test smoke");
    }

    #[test]
    fn judged_init_gate_is_live_while_the_pod_is_pending_and_sidecar_is_ready() {
        let job = json!({
            "metadata": {"name": "gate-example", "uid": "job-uid"},
            "spec": {"activeDeadlineSeconds": 10800},
            "status": {"startTime": "2026-12-09T03:00:00Z"},
        });
        let mut pod = json!({
            "metadata": {
                "name": "gate-example-123",
                "uid": "pod-uid",
                "ownerReferences": [
                    {"controller":true,"kind":"Job","name":"gate-example","uid":"job-uid"}
                ],
            },
            "spec": {"initContainers": [
                {"name": "postgres", "restartPolicy": "Always"}, {"name": "gate"}
            ]},
            "status": {
                "phase": "Pending",
                "initContainerStatuses": [
                    {"name":"postgres","ready":true,"restartCount":0,"containerID":"pg",
                        "state":{"running":{}}},
                    {"name":"gate","ready":false,"containerID":"gate",
                        "state":{"running":{}}},
                ],
            },
        });
        let target = Target::observe(&job, &pod, "pod-uid").unwrap();
        assert_eq!(target.container_id, "gate");
        assert_eq!(target.sidecars, [("postgres".into(), "pg".into(), 0)]);
        assert!(Target::observe(&job, &pod, "stale-pod").is_err());
        pod["status"]["initContainerStatuses"][0]["state"] = json!({"terminated": {}});
        assert!(Target::observe(&job, &pod, "pod-uid").is_err());
        pod["status"]["initContainerStatuses"][0]["state"] = json!({"running": {}});
        pod["metadata"]["ownerReferences"][0]["uid"] = json!("different-job");
        assert!(Target::observe(&job, &pod, "pod-uid").is_err());
    }

    #[test]
    fn settlement_uses_the_gates_own_verdict_and_exact_signal_record() {
        let mut row = gate();
        assert_eq!(effect(&row, "lost", None), Value::Null);
        row["metadata"][KEY]["selector"] = json!("-p boss-cli --test smoke");
        assert_eq!(effect(&row, "lost", None), json!("undelivered"));
        let receipt = json!({"fails":[
            "test: | error: test failed, to rerun pass `-p boss-cli --test smoke` (exit status: 143, signal: 15, SIGTERM)"
        ]});
        assert_eq!(effect(&row, "failed", Some(&receipt)), json!("delivered"));
        assert_eq!(effect(&row, "green", Some(&receipt)), json!("superseded"));
        row["metadata"][KEY]["selector"] = json!("-p boss-cli --test different");
        assert_eq!(effect(&row, "failed", Some(&receipt)), json!("unproven"));
        let excerpt = json!({"fails": [], "fails_excerpt": {"test": "another test failed"}});
        assert_eq!(effect(&row, "failed", Some(&excerpt)), json!("unproven"));
        let elsewhere = json!({"fails": ["clippy: | error: unused"]});
        assert_eq!(
            effect(&row, "failed", Some(&elsewhere)),
            json!("superseded")
        );
    }
}
