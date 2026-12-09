//! The receipt says how full the gate's Postgres data volume got and what
//! the gate container's memory did — as EVIDENCE, and the verdict is never
//! touched (backlog 9cd74fd5; review bc011e92, finding F1).
//!
//! The data directory is a memory volume with a size limit
//! (the_gate_postgres_data_lives_in_memory.rs). A limit nobody reads is an
//! argument, so the collector reads the volume at every check boundary and
//! from a watcher between them, and the receipt carries the peak, a `full`
//! mark, and the gate cgroup's memory peak and OOM-kill count.
//!
//! THE COLLECTOR DECIDES NOTHING. The first version of this car rewrote
//! `failed` to `refused` when the run failed beside a full volume or a
//! kill. That is co-occurrence, not cause: the collector does not know
//! which check failed or why, a car whose own tests fill the database or
//! eat the gate's memory earned its red, and every reader of `refused`
//! relaunches without bound and strikes nobody — so a deterministic red
//! would have been relaunched for ever. These tests pin the opposite:
//! whatever the evidence says, `merge` leaves the verdict gate.sh wrote.
//! An eviction or a kill of the whole pod leaves no receipt at all, and
//! the conductor already settles that `lost`.
//!
//! Every test names its own layout: a gate pod hands BOSS_GATE_PGDATA to
//! every process in it, these tests included.

use boss_testing::{feed_stdin, repo_root, scratch_dir};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn helper() -> PathBuf {
    repo_root().join("infra/gate-runner/runtime-evidence.py")
}

const GATE_RUN: &str = "166fbc57-3591-4225-b3f2-138228ef89b8";
const POD_UID: &str = "acae5f22-8d09-42b1-924f-92099d62bffd";
const CONTAINER: &str =
    "containerd://0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const TEST_FINISH: &str = "2026-10-08T00:00:59.100000001Z";
const SIDECAR_LIMIT: u64 = 9 * (1 << 30);
const SIDECAR_PEAK: u64 = 8 * (1 << 30);

fn sidecar_sample() -> Value {
    json!({
        "gate_run": GATE_RUN, "pod_uid": POD_UID, "container_id": CONTAINER,
        "container": "postgres", "restart_count": 0,
        "captured_at": "2026-10-08T00:00:59.100000002Z",
        "cgroup": {
            "memory.peak": format!("{SIDECAR_PEAK}\n"),
            "memory.max": format!("{SIDECAR_LIMIT}\n"),
        }
    })
}

fn width_trial() -> Value {
    let head = "a".repeat(40);
    let rows = [
        ("A", 4, 2, 100, 10_000),
        ("A", 4, 2, 100, 12_000),
        ("B", 6, 2, 150, 9_350),
        ("B", 6, 2, 150, 9_350),
        ("C", 4, 4, 100, 9_300),
        ("C", 4, 4, 100, 9_300),
    ];
    json!({
        "branch": "trial/width", "head": head,
        "runs": rows.iter().enumerate().map(|(i, (arm, binaries, threads, db_cap, duration))| json!({
            "arm": arm, "gate_run": format!("a0000000-0000-0000-0000-{i:012x}"),
            "receipt_sha256": format!("{:064x}", i + 1),
            "branch": "trial/width", "head": head, "frozen_seed_head": head,
            "mode": "full", "test_roster_sha256": "e".repeat(64),
            "test_binaries": binaries, "test_threads": threads, "max_connections": db_cap,
            "cpu_request_millicores": 4000, "cpu_limit_millicores": 20000, "cargo_jobs": 20,
            "test_ms": duration, "total_ms": 20_000, "gate_cpu_peak_millicores": 1000,
            "gate_memory_peak_bytes": 2_u64 << 30, "postgres_peak_bytes": 8_u64 << 30,
            "postgres_limit_bytes": 9_u64 << 30, "other_gates": 2,
            "io_some_avg10_hundredths": 6499, "io_full_avg10_hundredths": 2500,
            "verdict": "green", "baseline_regressions": 0
        })).collect::<Vec<_>>()
    })
}

fn width_trial_report(trial: &Value) -> Value {
    let mut child = Command::new("python3")
        .args(["-I", "-B"])
        .arg(repo_root().join("infra/gate-runner/trial-width-decision.py"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    feed_stdin(&mut child, trial.to_string().as_bytes());
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn width_trial_applies_d4_to_both_repeats_and_names_the_faster_qualifier() {
    let mut trial = width_trial();
    let decision = width_trial_report(&trial);
    assert_eq!(decision["arm"], "C");
    assert_eq!(decision["follow_up"], true);

    trial["runs"][5]["baseline_regressions"] = json!(1);
    let decision = width_trial_report(&trial);
    assert_eq!(decision["arm"], "B");
    assert_eq!(decision["follow_up"], false);

    trial["runs"][3]["test_ms"] = json!(9351);
    trial["runs"][3]["io_some_avg10_hundredths"] = json!(6500);
    trial["runs"][3]["postgres_peak_bytes"] = json!((8_u64 << 30) + 1);
    let decision = width_trial_report(&trial);
    assert_eq!(decision["arm"], "A");
    assert_eq!(
        decision["candidates"]["B"][1],
        json!(["test-time", "drive-pressure", "sidecar-headroom"])
    );
}

#[test]
fn width_trial_keeps_baseline_when_receipts_are_incomparable_or_tied() {
    for (field, value) in [
        ("frozen_seed_head", json!("b".repeat(40))),
        ("test_roster_sha256", json!("b".repeat(64))),
        ("mode", json!("auto")),
        ("max_connections", json!(100)),
        ("cargo_jobs", json!(21)),
        ("io_full_avg10_hundredths", Value::Null),
    ] {
        let mut trial = width_trial();
        trial["runs"][2][field] = value;
        assert_eq!(
            width_trial_report(&trial)["state"],
            "inconclusive",
            "{field}"
        );
    }

    let mut trial = width_trial();
    trial["runs"][1]["gate_run"] = trial["runs"][0]["gate_run"].clone();
    assert_eq!(width_trial_report(&trial)["state"], "inconclusive");

    let mut trial = width_trial();
    trial["runs"][4]["test_ms"] = json!(9350);
    trial["runs"][5]["test_ms"] = json!(9350);
    assert_eq!(width_trial_report(&trial)["state"], "inconclusive");
}

fn sidecar_report(raw: &str, expected_exit: i32) -> Value {
    let mut child = Command::new("python3")
        .args(["-I", "-B"])
        .arg(repo_root().join("infra/gate-runner/postgres-sidecar-evidence.py"))
        .args([GATE_RUN, POD_UID, CONTAINER, TEST_FINISH])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    feed_stdin(&mut child, raw.as_bytes());
    let output = child.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(expected_exit),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn sidecar_lifetime_peak_is_measured_when_it_covers_the_tests() {
    let mut sample = sidecar_sample();
    let measured = sidecar_report(&sample.to_string(), 0);
    assert_eq!(measured["state"], "measured");
    assert_eq!(measured["gate_run"], GATE_RUN);
    assert_eq!(measured["pod_uid"], POD_UID);
    assert_eq!(measured["container_id"], CONTAINER);
    assert_eq!(measured["peak_bytes"], SIDECAR_PEAK);
    assert_eq!(measured["limit_bytes"], SIDECAR_LIMIT);
    assert_eq!(measured["headroom_bytes"], 1 << 30);
    assert_eq!(measured["meets_width_trial_memory_requirement"], true);
    assert_eq!(measured["method"], "cgroup v2 memory.peak and memory.max");

    sample["cgroup"]["memory.peak"] = json!((SIDECAR_PEAK + 1).to_string());
    let over = sidecar_report(&sample.to_string(), 0);
    assert_eq!(over["state"], "measured");
    assert_eq!(over["meets_width_trial_memory_requirement"], false);

    sample["cgroup"]["memory.peak"] = json!("0\n");
    let zero = sidecar_report(&sample.to_string(), 0);
    assert_eq!(zero["state"], "measured");
    assert_eq!(zero["peak_bytes"], 0);
}

#[test]
fn sidecar_working_set_wrong_lifetime_and_early_samples_are_unavailable() {
    let sample = sidecar_sample();
    for (key, wrong, reason) in [
        (
            "container",
            json!("gate"),
            "not the expected PostgreSQL sidecar",
        ),
        (
            "gate_run",
            json!(POD_UID),
            "not the expected PostgreSQL sidecar",
        ),
        (
            "pod_uid",
            json!(GATE_RUN),
            "not the expected PostgreSQL sidecar",
        ),
        (
            "container_id",
            json!(format!("containerd://{}", "a".repeat(64))),
            "not the expected PostgreSQL sidecar",
        ),
        ("restart_count", json!(1), "restart count"),
        ("restart_count", json!(false), "restart count"),
        (
            "captured_at",
            json!("2026-10-08T00:00:59.100000000Z"),
            "before test completion",
        ),
        ("captured_at", json!("2026-02-30T00:00:59Z"), "timestamp"),
        (
            "cgroup",
            json!({"workingSetBytes": SIDECAR_PEAK, "memory.max": SIDECAR_LIMIT.to_string()}),
            "memory.peak",
        ),
        (
            "cgroup",
            json!({"memory.peak":"1", "memory.max":"max"}),
            "memory.max",
        ),
        (
            "cgroup",
            json!({"memory.peak":"18446744073709551616", "memory.max": SIDECAR_LIMIT.to_string()}),
            "memory.peak",
        ),
        (
            "cgroup",
            json!({"memory.peak":"1", "memory.max":"2147483648"}),
            "9 GiB",
        ),
    ] {
        let mut invalid = sample.clone();
        invalid[key] = wrong;
        let report = sidecar_report(&invalid.to_string(), 75);
        assert_eq!(report["state"], "unavailable", "{key}: {report}");
        assert!(
            report["reason"].as_str().unwrap().contains(reason),
            "{key}: {report}"
        );
        assert!(report.get("peak_bytes").is_none(), "{key}: {report}");
    }
}

#[test]
fn sidecar_evidence_is_bounded_and_never_guesses_on_missing_input() {
    let sample = sidecar_sample().to_string();
    let duplicate = format!("{{\"container\":\"postgres\",{}", &sample[1..]);
    for (input, reason) in [
        ("".to_owned(), "no sidecar sample"),
        ("{}".to_owned(), "not the expected PostgreSQL sidecar"),
        (duplicate, "malformed or ambiguous"),
        (format!("{sample}{}", " ".repeat(4096)), "byte bound"),
    ] {
        let report = sidecar_report(&input, 75);
        assert_eq!(report["state"], "unavailable", "{report}");
        assert!(
            report["reason"].as_str().unwrap().contains(reason),
            "{report}"
        );
    }
}

/// The collector, with no data volume, no gate Postgres and the host's
/// real cgroup unless the caller says otherwise. A gate pod hands every
/// process BOSS_TEST_POSTGRES_ADMIN_URL, and a `runner-finish` sample
/// reads the server it names (4d3550a8), so it is removed here too.
fn collector(args: &[&str]) -> Command {
    let mut cmd = Command::new("python3");
    cmd.arg(helper())
        .args(args)
        .env_remove("BOSS_GATE_PGDATA")
        .env_remove("BOSS_TEST_POSTGRES_ADMIN_URL");
    cmd
}

fn ok(out: Output) -> Output {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

fn side(journal: &Path) -> PathBuf {
    PathBuf::from(format!("{}.pgdata", journal.display()))
}

fn readings(journal: &Path, rows: &[(&str, u64, u64)]) {
    let text: String = rows
        .iter()
        .enumerate()
        .map(|(i, (label, used, capacity))| {
            json!({"label": label, "at": format!("2026-10-08T00:00:{i:02}+00:00"),
                   "used_bytes": used, "capacity_bytes": capacity})
            .to_string()
                + "\n"
        })
        .collect();
    std::fs::write(side(journal), text).unwrap();
}

fn report(journal: &Path) -> Value {
    let out = ok(collector(&["report", journal.to_str().unwrap()])
        .output()
        .unwrap());
    serde_json::from_slice(&out.stdout).unwrap()
}

fn merged(journal: &Path, receipt: &Path, verdict: &str) -> Value {
    std::fs::write(
        receipt,
        json!({"verdict": verdict, "fails": ["original failure"]}).to_string(),
    )
    .unwrap();
    ok(collector(&[
        "merge",
        journal.to_str().unwrap(),
        receipt.to_str().unwrap(),
    ])
    .output()
    .unwrap());
    serde_json::from_slice(&std::fs::read(receipt).unwrap()).unwrap()
}

const GIB: u64 = 1 << 30;

/// A sample reads the volume it is pointed at, and the report carries the
/// PEAK over every reading — not the last one: scratch databases are
/// dropped again, so a volume that was nearly full reads small at the end.
#[test]
fn a_sample_reads_the_data_volume_and_the_report_carries_its_peak() {
    let dir = scratch_dir("pgdata-evidence-sample");
    let journal = dir.join("samples.jsonl");
    let volume = dir.join("volume");
    std::fs::create_dir_all(&volume).unwrap();
    ok(
        collector(&["sample", journal.to_str().unwrap(), "runner-start"])
            .env("BOSS_GATE_PGDATA", &volume)
            .output()
            .unwrap(),
    );
    let text = std::fs::read_to_string(side(&journal)).expect("the sample wrote a reading");
    let row: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    assert_eq!(row["label"], "runner-start");
    assert!(row["capacity_bytes"].as_u64().unwrap() > 0, "{row}");
    assert!(row["used_bytes"].as_u64().unwrap() <= row["capacity_bytes"].as_u64().unwrap());

    readings(
        &journal,
        &[
            ("check-start:test", GIB / 10, 6 * GIB),
            ("watch", 2 * GIB, 6 * GIB),
            ("check-finish:test", GIB / 5, 6 * GIB),
        ],
    );
    let pg = &report(&journal)["pgdata"];
    assert_eq!(pg["state"], "measured", "{pg}");
    assert_eq!(pg["peak_bytes"], 2 * GIB);
    assert_eq!(pg["peak_label"], "watch");
    assert_eq!(pg["last_bytes"], GIB / 5);
    assert_eq!(pg["capacity_bytes"], 6 * GIB);
    assert_eq!(pg["readings"], 3);
    assert_eq!(pg["watch_readings"], 1);
    assert_eq!(pg["full"], false);
}

/// ABSENT IS NOT ZERO. A runner rendered from an older manifest mounts no
/// data volume; its receipt must say nothing was read, never "0 bytes".
#[test]
fn a_gate_with_no_data_volume_says_unavailable_never_zero() {
    let dir = scratch_dir("pgdata-evidence-absent");
    let journal = dir.join("samples.jsonl");
    ok(
        collector(&["sample", journal.to_str().unwrap(), "runner-start"])
            .output()
            .unwrap(),
    );
    assert!(!side(&journal).exists(), "no volume declared, no reading");
    let pg = &report(&journal)["pgdata"];
    assert_eq!(pg["state"], "unavailable", "{pg}");
    assert!(pg["peak_bytes"].is_null(), "{pg}");
    assert!(pg["reason"].as_str().unwrap().contains("BOSS_GATE_PGDATA"));

    // A volume that cannot be read is recorded as that, and is not a peak.
    ok(
        collector(&["sample", journal.to_str().unwrap(), "check-start:test"])
            .env("BOSS_GATE_PGDATA", dir.join("not-mounted"))
            .output()
            .unwrap(),
    );
    let pg = &report(&journal)["pgdata"];
    assert_eq!(pg["state"], "unavailable", "{pg}");
    assert!(pg["peak_bytes"].is_null(), "{pg}");
    assert_eq!(pg["errors"], 1);

    // Boundary readings alone are a LOWER bound on the peak, and say so.
    readings(&journal, &[("check-start:test", GIB, 6 * GIB)]);
    let pg = &report(&journal)["pgdata"];
    assert_eq!(pg["state"], "partial", "{pg}");
    assert_eq!(pg["peak_bytes"], GIB);
    assert_eq!(pg["watch_readings"], 0);
}

/// Everything `merge` may add to a receipt: one key. A verdict rewrite
/// would have to add `refused_because` or change `verdict`; both are read
/// here on every receipt these tests merge.
fn assert_only_evidence_was_added(value: &Value, verdict: &str, what: &str) {
    assert_eq!(
        value["verdict"], verdict,
        "{what}: the collector's merge changed the verdict gate.sh wrote. It holds \
         co-occurrence, not cause — which check failed is not something it reads — and a \
         `refused` is relaunched without bound and strikes nobody: {value}"
    );
    let mut keys: Vec<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["fails", "runtime_evidence", "verdict"],
        "{what}: merge adds runtime_evidence and nothing else: {value}"
    );
    assert_eq!(value["fails"][0], "original failure", "{what}");
    assert!(
        value["runtime_evidence"]["reclassified"].is_null(),
        "{what}: {value}"
    );
}

/// A FAILED RUN BESIDE A FULL VOLUME STAYS FAILED, and the receipt shows
/// the volume was full. Green stays green beside the same volume.
#[test]
fn a_gate_that_failed_beside_a_full_data_volume_stays_failed_and_the_receipt_shows_it() {
    let dir = scratch_dir("pgdata-evidence-full");
    let journal = dir.join("samples.jsonl");
    ok(
        collector(&["sample", journal.to_str().unwrap(), "runner-finish"])
            .output()
            .unwrap(),
    );
    let receipt = dir.join("receipt.json");

    // Full at the PEAK, an hour before the end: scratch databases are
    // dropped again, so the last reading has room.
    readings(
        &journal,
        &[
            ("watch", 6 * GIB - 4096, 6 * GIB),
            ("check-finish:test", GIB, 6 * GIB),
        ],
    );
    for verdict in ["failed", "green", "refused", "lost"] {
        let value = merged(&journal, &receipt, verdict);
        assert_only_evidence_was_added(&value, verdict, "full volume");
        let pg = &value["runtime_evidence"]["pgdata"];
        assert_eq!(pg["full"], true, "{verdict}: {pg}");
        assert_eq!(pg["peak_bytes"], 6 * GIB - 4096);
        assert_eq!(pg["capacity_bytes"], 6 * GIB);
        assert_eq!(pg["last_bytes"], GIB);
    }

    readings(&journal, &[("watch", 2 * GIB, 6 * GIB)]);
    let value = merged(&journal, &receipt, "failed");
    assert_only_evidence_was_added(&value, "failed", "volume with room");
    assert_eq!(value["runtime_evidence"]["pgdata"]["full"], false);
}

/// `full` IS 95% OF THE VOLUME, AT THE PEAK. The mark is only evidence,
/// and evidence a reader acts on has to mean one thing: 94% is not full
/// (so the threshold is not lower), 96% is (so it is not higher), and a
/// volume that was full and emptied again is still marked.
#[test]
fn the_full_mark_is_ninety_five_percent_of_the_volume_at_its_peak() {
    let dir = scratch_dir("pgdata-evidence-threshold");
    let journal = dir.join("samples.jsonl");
    // A size 95% of which is a whole number of bytes.
    let capacity = 6_000_000_000u64;
    for (percent, full) in [(50u64, false), (94, false), (95, true), (96, true)] {
        readings(
            &journal,
            &[
                ("watch", capacity / 100 * percent, capacity),
                ("check-finish:test", GIB / 10, capacity),
            ],
        );
        let pg = &report(&journal)["pgdata"];
        assert_eq!(
            pg["full"], full,
            "a peak at {percent}% of the volume: runtime-evidence.py marks `full` at 95% \
             (PGDATA_FULL): {pg}"
        );
    }
}

fn cgroup(dir: &Path, oom_kill: u64, peak: u64) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("cpu.stat"), "usage_usec 100\n").unwrap();
    std::fs::write(dir.join("memory.peak"), format!("{peak}\n")).unwrap();
    std::fs::write(
        dir.join("memory.events"),
        format!("low 0\nhigh 0\nmax 3\noom 1\noom_kill {oom_kill}\noom_group_kill 0\n"),
    )
    .unwrap();
}

fn sampled(journal: &Path, cg: &Path, label: &str, kills: u64, peak: u64) {
    cgroup(cg, kills, peak);
    ok(collector(&["sample", journal.to_str().unwrap(), label])
        .env("BOSS_RUNTIME_CGROUP_ROOT", cg)
        .env("GATE_MEMORY_LIMIT", (32 * GIB).to_string())
        .output()
        .unwrap());
}

/// A FAILED RUN BESIDE AN OOM KILL STAYS FAILED, and the receipt counts
/// the kill: `oom_kill` in the gate cgroup's memory.events, as a DELTA
/// over the run. The memory summary is on every receipt whatever the
/// verdict, because the receipt's samples are the first thing its byte
/// bound drops. (On a live gate the kubelet sets memory.oom.group, so a
/// kill in the gate container takes run.sh with it and there is no
/// receipt: this count is evidence a receipt will rarely carry.)
#[test]
fn a_gate_that_failed_beside_an_oom_kill_stays_failed_and_the_receipt_counts_it() {
    let dir = scratch_dir("pgdata-evidence-oom");
    let cg = dir.join("cgroup");
    let receipt = dir.join("receipt.json");
    for (name, kills, verdict) in [
        ("killed", [2u64, 3], "failed"),
        ("quiet", [2, 2], "failed"),
        ("killed-green", [0, 1], "green"),
    ] {
        let journal = dir.join(format!("{name}.jsonl"));
        sampled(&journal, &cg, "runner-start", kills[0], 3 * GIB);
        sampled(&journal, &cg, "runner-finish", kills[1], 14 * GIB);
        let value = merged(&journal, &receipt, verdict);
        assert_only_evidence_was_added(&value, verdict, name);
        let memory = &value["runtime_evidence"]["memory"];
        assert_eq!(memory["state"], "measured", "{name}: {memory}");
        assert_eq!(memory["peak_bytes"], 14 * GIB);
        assert_eq!(memory["limit_bytes"], 32 * GIB);
        assert_eq!(memory["oom_kill"], kills[1] - kills[0]);
    }
    // One sample is no interval: nothing is counted.
    let journal = dir.join("one.jsonl");
    sampled(&journal, &cg, "runner-finish", 5, GIB);
    let value = merged(&journal, &receipt, "failed");
    assert_only_evidence_was_added(&value, "failed", "one sample");
    assert!(value["runtime_evidence"]["memory"]["oom_kill"].is_null());
}

/// A COUNT ACROSS TWO CONTAINER LIFETIMES IS NOT A COUNT. memory.events
/// belongs to one cgroup; if the first and last sample read different
/// ones (a restarted container: another cgroup directory), their
/// difference is two unrelated numbers. The receipt says null, not 1.
#[test]
fn an_oom_count_across_a_container_restart_is_absent_never_a_number() {
    let dir = scratch_dir("pgdata-evidence-lifetime");
    let journal = dir.join("samples.jsonl");
    let (before, after) = (dir.join("cgroup-before"), dir.join("cgroup-after"));
    sampled(&journal, &before, "runner-start", 2, 3 * GIB);
    sampled(&journal, &after, "runner-finish", 3, 14 * GIB);
    let memory = &report(&journal)["memory"];
    assert_eq!(memory["state"], "measured", "{memory}");
    assert_eq!(memory["peak_bytes"], 14 * GIB);
    assert!(
        memory["oom_kill"].is_null(),
        "the first and last sample read two different cgroups (a restart); 3 - 2 is not a \
         kill count for either: {memory}"
    );
}

/// THE WATCHER READS BETWEEN BOUNDARIES AND ENDS BY ITSELF. It is started
/// in the background by run.sh, so it must stop on a count (here) or when
/// its parent is gone, and must never need a signal: the gate image has
/// no `kill`.
#[test]
fn the_watcher_reads_until_its_bound_and_stops() {
    let dir = scratch_dir("pgdata-evidence-watch");
    let journal = dir.join("samples.jsonl");
    let volume = dir.join("volume");
    std::fs::create_dir_all(&volume).unwrap();
    ok(collector(&["watch", journal.to_str().unwrap(), "0", "3"])
        .env("BOSS_GATE_PGDATA", &volume)
        .output()
        .unwrap());
    let text = std::fs::read_to_string(side(&journal)).unwrap();
    assert_eq!(text.lines().count(), 3, "{text}");
    assert!(text.lines().all(|l| l.contains("\"label\":\"watch\"")));
    // With no volume declared it has nothing to watch: it exits at once,
    // takes no reading, and SAYS so where the receipt reads it.
    let quiet = dir.join("quiet.jsonl");
    ok(collector(&["watch", quiet.to_str().unwrap(), "0", "3"])
        .output()
        .unwrap());
    assert!(!side(&quiet).exists());
    let said = std::fs::read_to_string(watch_log(&quiet)).unwrap();
    assert!(said.contains("watcher not started"), "{said}");
}

fn watch_log(journal: &Path) -> PathBuf {
    PathBuf::from(format!("{}.watch", journal.display()))
}

/// A DEAD WATCHER DOES NOT LOOK LIKE ONE THAT NEVER STARTED (review
/// bc011e92, F5). run.sh used to launch it with `> /dev/null 2>&1`. Now
/// it writes its own words beside the journal — the start, its FIRST
/// failed reading, never a line per reading — and the receipt carries
/// them, so `watch_readings: 0` comes with the reason.
#[test]
fn the_receipt_tells_a_watcher_that_never_started_from_one_that_failed() {
    let dir = scratch_dir("pgdata-evidence-watcher");
    let volume = dir.join("volume");
    std::fs::create_dir_all(&volume).unwrap();

    // Never started: boundary readings only, no watcher file.
    let never = dir.join("never.jsonl");
    ok(
        collector(&["sample", never.to_str().unwrap(), "runner-start"])
            .env("BOSS_GATE_PGDATA", &volume)
            .output()
            .unwrap(),
    );
    let pg = &report(&never)["pgdata"];
    assert_eq!(pg["state"], "partial", "{pg}");
    assert_eq!(pg["watch_readings"], 0);
    assert_eq!(pg["watcher"]["state"], "not started", "{pg}");
    assert!(
        pg["note"].as_str().unwrap().contains("No watcher started"),
        "{pg}"
    );

    // Started and read: one start line however many readings.
    let read = dir.join("read.jsonl");
    let out = ok(collector(&["watch", read.to_str().unwrap(), "0", "5"])
        .env("BOSS_GATE_PGDATA", &volume)
        .output()
        .unwrap());
    assert!(
        out.stdout.is_empty() && out.stderr.is_empty(),
        "the watcher writes to its own file, not to the runner's log"
    );
    let said = std::fs::read_to_string(watch_log(&read)).unwrap();
    assert_eq!(
        said.lines().count(),
        1,
        "one line for five readings: {said}"
    );
    assert!(said.contains("watcher started:"), "{said}");
    let pg = &report(&read)["pgdata"];
    assert_eq!(pg["state"], "measured", "{pg}");
    assert_eq!(pg["watch_readings"], 5);
    assert_eq!(pg["watcher"]["state"], "started");
    assert!(pg["note"].is_null(), "{pg}");

    // Started and every reading failed (the mount is gone): the start
    // line, ONE failure line for five failed readings, and the receipt
    // says partial with the watcher's own words. Zero stays zero.
    let failed = dir.join("failed.jsonl");
    ok(
        collector(&["sample", failed.to_str().unwrap(), "runner-start"])
            .env("BOSS_GATE_PGDATA", &volume)
            .output()
            .unwrap(),
    );
    ok(collector(&["watch", failed.to_str().unwrap(), "0", "5"])
        .env("BOSS_GATE_PGDATA", dir.join("not-mounted"))
        .output()
        .unwrap());
    let said = std::fs::read_to_string(watch_log(&failed)).unwrap();
    assert_eq!(said.lines().count(), 2, "{said}");
    assert!(
        said.lines().nth(1).unwrap().contains("reading 1 failed"),
        "{said}"
    );
    let pg = &report(&failed)["pgdata"];
    assert_eq!(pg["state"], "partial", "{pg}");
    assert_eq!(pg["watch_readings"], 0, "a failed reading is not a reading");
    assert_eq!(pg["errors"], 5);
    assert_eq!(pg["watcher"]["state"], "started");
    let note = pg["note"].as_str().unwrap();
    assert!(
        note.contains("The watcher started and recorded no reading") && note.contains("failed"),
        "{note}"
    );
}

// THE POSTGRES SIDECAR'S OWN MEMORY PEAK, READ THROUGH ITS OWN SERVER
// (backlog 4d3550a8; design f9cad6eb D3). The gate container cannot see
// the sidecar's cgroup and holds no Pod API token, but a Postgres
// backend runs IN the sidecar's cgroup, and pg_read_file of
// /sys/fs/cgroup/memory.peak there is the kernel's own lifetime peak of
// that container. These tests never reach a server: the collector runs
// the psql that BOSS_GATE_SIDECAR_PSQL names, a script written here.

// No credential in it: the fake psql only records the URL it was given.
const SIDECAR_URL: &str = "postgres://127.0.0.1:5432/postgres";

/// A stand-in for psql: writes its argv beside itself, prints `out` on
/// stdout and `err` on stderr, and exits `code`.
fn fake_psql(dir: &Path, name: &str, out: &str, err: &str, code: i32) -> PathBuf {
    let path = dir.join(name);
    boss_testing::write_exec(
        &path,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$0.args\"\nprintf '%s' '{out}'\n\
             printf '%s' '{err}' >&2\nexit {code}\n"
        ),
    );
    path
}

/// What psql prints for the collector's one query: the server's JSON,
/// each cgroup file's text verbatim, its newline included.
fn sidecar_answer(peak: u64, max: &str) -> String {
    format!(
        "{{\"memory.peak\" : \"{peak}\\n\", \"memory.max\" : \"{max}\\n\", \
         \"postmaster_started_at\" : \"2026-10-08T00:00:01.000000Z\"}}\n"
    )
}

fn sampled_sidecar(journal: &Path, label: &str, psql: &Path) {
    ok(collector(&["sample", journal.to_str().unwrap(), label])
        .env("BOSS_TEST_POSTGRES_ADMIN_URL", SIDECAR_URL)
        .env("BOSS_GATE_SIDECAR_PSQL", psql)
        .env("GATE_RUN_JOB_ID", GATE_RUN)
        .env("POD_UID", POD_UID)
        .output()
        .unwrap());
}

/// The `runner-finish` sample — after every check, while the sidecar still
/// runs — reads the sidecar's memory.peak and memory.max through the
/// server the gate's tests used, and the receipt carries them verbatim
/// beside the numbers, the identity of the run, and when it was read.
#[test]
fn the_runner_finish_sample_reads_the_sidecars_own_cgroup_through_its_server() {
    let dir = scratch_dir("sidecar-evidence-read");
    let journal = dir.join("samples.jsonl");
    let psql = fake_psql(
        &dir,
        "psql",
        &sidecar_answer(SIDECAR_PEAK, &SIDECAR_LIMIT.to_string()),
        "",
        0,
    );
    let args = dir.join("psql.args");

    // A check boundary is not the end of the tests: no server is asked.
    sampled_sidecar(&journal, "check-finish:test", &psql);
    assert!(!args.exists(), "a check boundary asked the sidecar");

    sampled_sidecar(&journal, "runner-finish", &psql);
    let asked = std::fs::read_to_string(&args).expect("runner-finish asked the sidecar");
    assert!(asked.lines().any(|l| l == SIDECAR_URL), "{asked}");
    for file in ["/sys/fs/cgroup/memory.peak", "/sys/fs/cgroup/memory.max"] {
        assert!(asked.contains(file), "the query reads {file}: {asked}");
    }

    let sidecar = &report(&journal)["postgres_sidecar"];
    assert_eq!(sidecar["state"], "measured", "{sidecar}");
    assert_eq!(sidecar["container"], "postgres");
    assert_eq!(sidecar["gate_run"], GATE_RUN);
    assert_eq!(sidecar["pod_uid"], POD_UID);
    assert_eq!(sidecar["label"], "runner-finish");
    assert_eq!(sidecar["peak_bytes"], SIDECAR_PEAK);
    assert_eq!(sidecar["limit_bytes"], SIDECAR_LIMIT);
    assert_eq!(sidecar["headroom_bytes"], GIB);
    assert_eq!(
        sidecar["cgroup"]["memory.peak"],
        format!("{SIDECAR_PEAK}\n")
    );
    assert_eq!(
        sidecar["cgroup"]["memory.max"],
        format!("{SIDECAR_LIMIT}\n")
    );
    assert_eq!(
        sidecar["postmaster_started_at"],
        "2026-10-08T00:00:01.000000Z"
    );
    // RFC 3339 in UTC with a Z, the shape postgres-sidecar-evidence.py
    // compares against the test check's finish.
    let at = sidecar["captured_at"].as_str().unwrap();
    assert!(at.ends_with('Z') && at.len() == 27, "{at}");

    // It rides the merged receipt, and the verdict is untouched.
    let value = merged(&journal, &dir.join("receipt.json"), "green");
    assert_only_evidence_was_added(&value, "green", "sidecar reading");
    assert_eq!(
        value["runtime_evidence"]["postgres_sidecar"]["peak_bytes"],
        SIDECAR_PEAK
    );

    // An unlimited container is a peak with no limit, never a zero limit.
    let open = dir.join("open.jsonl");
    let unlimited = fake_psql(&dir, "psql-open", &sidecar_answer(GIB, "max"), "", 0);
    sampled_sidecar(&open, "runner-finish", &unlimited);
    let sidecar = &report(&open)["postgres_sidecar"];
    assert_eq!(sidecar["state"], "measured", "{sidecar}");
    assert_eq!(sidecar["peak_bytes"], GIB);
    assert!(sidecar["limit_bytes"].is_null(), "{sidecar}");
    assert!(sidecar["headroom_bytes"].is_null(), "{sidecar}");
}

/// ABSENT IS NOT ZERO, for the sidecar too: every way the reading can be
/// missing says which, in the words of whatever failed, and carries no
/// number.
#[test]
fn a_sidecar_reading_that_cannot_be_taken_is_unavailable_never_zero() {
    let dir = scratch_dir("sidecar-evidence-absent");
    let unavailable = |journal: &Path, said: &str| {
        let sidecar = report(journal)["postgres_sidecar"].clone();
        assert_eq!(sidecar["state"], "unavailable", "{said}: {sidecar}");
        assert!(sidecar["peak_bytes"].is_null(), "{said}: {sidecar}");
        let reason = sidecar["reason"].as_str().unwrap_or_default();
        assert!(reason.contains(said), "{said}: {sidecar}");
    };

    // No runner-finish sample ran at all.
    let never = dir.join("never.jsonl");
    ok(
        collector(&["sample", never.to_str().unwrap(), "runner-start"])
            .output()
            .unwrap(),
    );
    unavailable(&never, "runner-finish");

    // A process that names no gate Postgres.
    let unnamed = dir.join("unnamed.jsonl");
    ok(
        collector(&["sample", unnamed.to_str().unwrap(), "runner-finish"])
            .output()
            .unwrap(),
    );
    unavailable(&unnamed, "BOSS_TEST_POSTGRES_ADMIN_URL");

    // psql failed: its exit and its own words.
    let refused = dir.join("refused.jsonl");
    let psql = fake_psql(&dir, "psql-refused", "", "connection refused", 2);
    sampled_sidecar(&refused, "runner-finish", &psql);
    unavailable(&refused, "exited 2");
    unavailable(&refused, "connection refused");

    // No psql at all.
    let missing = dir.join("missing.jsonl");
    sampled_sidecar(&missing, "runner-finish", &dir.join("no-such-psql"));
    unavailable(&missing, "psql");

    // An answer that is not the reading.
    let garbled = dir.join("garbled.jsonl");
    let psql = fake_psql(&dir, "psql-garbled", "not json", "", 0);
    sampled_sidecar(&garbled, "runner-finish", &psql);
    unavailable(&garbled, "malformed");

    // A peak that is not a counter is no peak.
    let wrong = dir.join("wrong.jsonl");
    let answer = "{\"memory.peak\" : \"lots\", \"memory.max\" : \"max\\n\"}";
    let psql = fake_psql(&dir, "psql-wrong", answer, "", 0);
    sampled_sidecar(&wrong, "runner-finish", &psql);
    unavailable(&wrong, "memory.peak");
}

/// THE TWO HALVES OF ONE SAMPLE. The gate's reading names its pod from
/// the downward API; the conductor's `recorded_by` names the pod and the
/// sidecar's container incarnation from the kubelet. `sample` joins them
/// into the shape the qualifier reads, and refuses when they name two
/// different pods.
fn projected(receipt: &Value, expected_exit: i32) -> Value {
    let mut child = Command::new("python3")
        .args(["-I", "-B"])
        .arg(repo_root().join("infra/gate-runner/postgres-sidecar-evidence.py"))
        .arg("sample")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    feed_stdin(&mut child, receipt.to_string().as_bytes());
    let output = child.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(expected_exit),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn recorded_receipt(gate_pod: &str, restarts: u64) -> Value {
    json!({
        "verdict": "green",
        "runtime_evidence": {"postgres_sidecar": {
            "state": "measured", "container": "postgres",
            "gate_run": GATE_RUN, "pod_uid": gate_pod, "label": "runner-finish",
            "captured_at": "2026-10-08T00:00:59.100002Z",
            "cgroup": {
                "memory.peak": format!("{SIDECAR_PEAK}\n"),
                "memory.max": format!("{SIDECAR_LIMIT}\n"),
            },
            "peak_bytes": SIDECAR_PEAK, "limit_bytes": SIDECAR_LIMIT,
        }},
        "recorded_by": {
            "pod_uid": POD_UID,
            "containers": {"postgres": {
                "container_id": CONTAINER, "restart_count": restarts,
                "started_at": "2026-10-08T00:00:00Z",
            }},
        },
    })
}

#[test]
fn a_recorded_receipt_projects_the_sample_the_qualifier_reads() {
    let sample = projected(&recorded_receipt(POD_UID, 0), 0);
    assert_eq!(sample["gate_run"], GATE_RUN);
    assert_eq!(sample["pod_uid"], POD_UID);
    assert_eq!(sample["container"], "postgres");
    assert_eq!(sample["container_id"], CONTAINER);
    assert_eq!(sample["restart_count"], 0);
    assert_eq!(sample["cgroup"]["memory.peak"], format!("{SIDECAR_PEAK}\n"));
    let measured = sidecar_report(&sample.to_string(), 0);
    assert_eq!(measured["state"], "measured", "{measured}");
    assert_eq!(measured["peak_bytes"], SIDECAR_PEAK);
    assert_eq!(measured["container_id"], CONTAINER);

    // A restart is projected as the kubelet recorded it; the qualifier
    // refuses it, since the peak then covers only the last incarnation.
    let restarted = projected(&recorded_receipt(POD_UID, 1), 0);
    let report = sidecar_report(&restarted.to_string(), 75);
    assert!(
        report["reason"].as_str().unwrap().contains("restart count"),
        "{report}"
    );

    let refused = |receipt: Value, said: &str| {
        let report = projected(&receipt, 75);
        assert_eq!(report["state"], "unavailable", "{said}: {report}");
        assert!(
            report["reason"].as_str().unwrap().contains(said),
            "{said}: {report}"
        );
        assert!(report.get("cgroup").is_none(), "{said}: {report}");
    };
    // The gate read one pod and the recorder another.
    refused(recorded_receipt(GATE_RUN, 0), "different pods");
    // No reading, or the gate's own account of why there is none.
    let mut none = recorded_receipt(POD_UID, 0);
    none["runtime_evidence"]
        .as_object_mut()
        .unwrap()
        .remove("postgres_sidecar");
    refused(none, "runtime_evidence.postgres_sidecar");
    let mut failed = recorded_receipt(POD_UID, 0);
    failed["runtime_evidence"]["postgres_sidecar"] =
        json!({"state": "unavailable", "reason": "psql exited 2: connection refused"});
    refused(failed, "connection refused");
    // No recorder's account of the sidecar's container.
    let mut unrecorded = recorded_receipt(POD_UID, 0);
    unrecorded["recorded_by"]
        .as_object_mut()
        .unwrap()
        .remove("containers");
    refused(unrecorded, "recorded_by");
    refused(json!([]), "receipt");
}
