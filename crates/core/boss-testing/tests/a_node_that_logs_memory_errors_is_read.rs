//! `infra/estate/observe-memory.sh` is RUN, not read, against a stub
//! `sudo` that plays kubectl and talosctl and a stub `curl` that plays
//! the estate door (backlog a954fcb4; the shape of
//! `the_node_disk_is_read_from_outside_the_cluster.rs`).
//!
//! What each case pins: the kernel's two ways of writing a memory error
//! are each counted, by module, corrected apart from uncorrected, and
//! one fault written both ways is counted once; only the last hour
//! counts; and a node whose log could not be read, or no longer holds
//! the minutes this pass was to read, is UNREAD with the reason and
//! never zero.

use boss_testing::{create_dir, repo_root, scratch_dir, write_exec, write_file};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Output};

const SCRIPT: &str = "infra/estate/observe-memory.sh";
const DIMM: &str = "CPU_SrcID#0_MC#1_Chan#0_DIMM#1";

/// `minutes` ago, as Talos writes a kernel line's time.
fn ago(minutes: u32) -> String {
    let out = Command::new("date")
        .args(["-u", "-d", &format!("{minutes} minutes ago")])
        .arg("+%Y-%m-%dT%H:%M:%S.594444383Z")
        .output()
        .expect("date");
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// One kernel line as `talosctl dmesg` prints it.
fn line(minutes: u32, msg: &str) -> String {
    format!("10.20.0.17: kern: warning: [{}]: {msg}\n", ago(minutes))
}

/// The line w-3 wrote on 2026-12-27, with its count and kind.
fn edac(minutes: u32, n: u32, kind: &str) -> String {
    line(
        minutes,
        &format!(
            "EDAC MC1: {n} {kind} memory read error on {DIMM} (channel:0 slot:1 page:0xa377c9 \
             offset:0x180 grain:32 syndrome:0x0 -  err_code:0x0101:0x0090 ProcessorSocketId:0x0)"
        ),
    )
}

/// One firmware record; `tag` is `{78}`, or empty as BERT replays it.
fn record(minutes: u32, tag: &str, severity: &str, section: &str) -> String {
    [
        format!("event severity: {severity}"),
        format!(" Error 0, type: {severity}"),
        format!("  section_type: {section}"),
        "  DIMM location: CPU1 DIMM_A1 ".to_string(),
    ]
    .iter()
    .map(|m| line(minutes, &format!("{tag}[Hardware Error]: {m}")))
    .collect()
}

struct World {
    dir: PathBuf,
    bin: PathBuf,
}

impl World {
    /// One node per `(id, address, log)`; no log means its Talos API
    /// refuses the call.
    fn new(tag: &str, nodes: &[(&str, &str, Option<String>)]) -> Self {
        let dir = scratch_dir(tag);
        let bin = dir.join("bin");
        create_dir(&bin);
        let items: Vec<Value> = nodes
            .iter()
            .map(|(id, address, _)| {
                json!({"metadata": {"name": id}, "status": {"addresses": [
                    {"type": "InternalIP", "address": address}]}})
            })
            .collect();
        write_file(
            &dir.join("nodes.json"),
            &json!({ "items": items }).to_string(),
        );
        for (_, address, log) in nodes {
            if let Some(log) = log {
                write_file(&dir.join(format!("dmesg-{address}.txt")), log);
            }
        }
        write_exec(
            &bin.join("sudo"),
            "#!/usr/bin/env bash\n\
             printf '%s\\n' \"$*\" >> \"$STUB_DIR/sudo.calls\"\n\
             case \" $* \" in\n\
             \x20 *' kubectl '*)\n\
             \x20   if [ -n \"${STUB_NODES_FAIL:-}\" ]; then echo 'bind source path does not exist: /x/kubeconfig' >&2; exit 125; fi\n\
             \x20   cat \"$STUB_DIR/nodes.json\"; exit 0 ;;\n\
             \x20 *' /talosctl '*' dmesg ')\n\
             \x20   ip=''; prev=''; for a in \"$@\"; do [ \"$prev\" = -n ] && ip=\"$a\"; prev=\"$a\"; done\n\
             \x20   if [ -f \"$STUB_DIR/dmesg-$ip.txt\" ]; then cat \"$STUB_DIR/dmesg-$ip.txt\"; exit 0; fi\n\
             \x20   echo 'rpc error: code = Unavailable desc = connection refused' >&2; exit 1 ;;\n\
             esac\n\
             echo \"sudo stub: unexpected: $*\" >&2; exit 99\n",
        );
        write_exec(
            &bin.join("curl"),
            "#!/bin/sh\ncat > \"$STUB_DIR/posted.json\"\n\
             printf '%s\\n%s' '{\"recorded\":true}' \"${STUB_STATUS:-202}\"\n",
        );
        World { dir, bin }
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let path = format!(
            "{}:{}",
            self.bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut cmd = Command::new("bash");
        cmd.arg(repo_root().join(SCRIPT))
            .args(args)
            .env("PATH", path)
            .env("STUB_DIR", &self.dir)
            .env("BOSS_OPS_DIR", self.dir.join("ops"))
            .env("BOSS_TALOSCTL", self.dir.join("talosctl-pinned"))
            .env("BOSS_TALOS_TIMEOUT_S", "7")
            .env("BOSS_FORGE_REGISTRY_HOST", "reg.test")
            .env("BOSS_OBSERVE_WORK", self.dir.join("work"))
            .env_remove("JOBS_API")
            .env_remove("STUB_NODES_FAIL");
        for (k, v) in env {
            cmd.env(k, v);
        }
        cmd.output().expect("run observe-memory.sh")
    }

    fn observe(&self) -> Value {
        let out = self.run(&["--print"], &[]);
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        assert!(
            out.status.success(),
            "{stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let json = stdout
            .lines()
            .find(|l| l.starts_with('{'))
            .unwrap_or_else(|| panic!("no observation printed: {stdout}"));
        serde_json::from_str(json).unwrap_or_else(|e| panic!("{e}: {json}"))
    }
}

/// The reading of one node whose kernel log is `log`.
fn read(tag: &str, log: String) -> Value {
    World::new(tag, &[("w-3", "10.20.0.17", Some(log))]).observe()["nodes"][0].clone()
}

/// A line old enough that the log spans the whole window.
fn old() -> String {
    line(90, "usb 1-1: new device")
}

#[test]
fn edac_errors_are_counted_by_module_and_kind_over_the_last_hour() {
    let other = line(
        5,
        "EDAC MC0: 0 CE memory scrubbing error on CPU_SrcID#0_MC#0_Chan#1_DIMM#0 (channel:1)",
    );
    let n = read(
        "memory-edac",
        [
            edac(80, 9, "CE"),
            edac(40, 1, "CE"),
            line(39, "EDAC skx MC1: HANDLING MCE MEMORY ERROR"),
            line(39, "mce: [Hardware Error]: Machine check events logged"),
            edac(30, 3, "CE"),
            other,
            edac(4, 1, "UE"),
        ]
        .concat(),
    );
    assert_eq!(n["corrected"], 5, "80 minutes ago is outside the hour: {n}");
    assert_eq!(n["uncorrected"], 1, "{n}");
    assert_eq!(
        n["modules"],
        json!([
            {"module": DIMM, "corrected": 4, "uncorrected": 1},
            {"module": "CPU_SrcID#0_MC#0_Chan#1_DIMM#0", "corrected": 1, "uncorrected": 0},
        ]),
        "a line that says 0 still stands for one error: {n}"
    );
    assert!(n.get("unread").is_none(), "{n}");
}

#[test]
fn a_firmware_record_counts_only_for_memory_and_never_twice() {
    let n = read(
        "memory-apei",
        [
            old(),
            record(30, "{77}", "corrected", "memory error"),
            record(20, "{78}", "recoverable", "memory error"),
            record(10, "{79}", "fatal", "PCIe error"),
            record(9, "{80}", "info", "memory error"),
        ]
        .concat(),
    );
    assert_eq!(n["corrected"], 1, "{n}");
    assert_eq!(n["uncorrected"], 1, "a PCIe record is not memory: {n}");
    assert_eq!(n["modules"][0]["module"], "CPU1 DIMM_A1", "{n}");

    let both = read(
        "memory-both",
        [
            old(),
            edac(30, 1, "CE"),
            record(30, "{77}", "corrected", "memory error"),
            record(20, "{78}", "fatal", "memory error"),
        ]
        .concat(),
    );
    assert_eq!(both["corrected"], 1, "one fault, written twice: {both}");
    assert_eq!(both["uncorrected"], 1, "EDAC wrote no UE: {both}");
}

/// An EDAC line of one uncorrected error on `label`.
fn edac_on(minutes: u32, label: &str) -> String {
    line(
        minutes,
        &format!("EDAC MC1: 1 UE memory read error on {label} (channel:0 slot:1)"),
    )
}

/// Only the evidence that ties a firmware record to an EDAC line makes the
/// two one fault: the same severity at the same time, on modules not known
/// to differ (review aacabf22 F1).
#[test]
fn a_firmware_record_of_another_fault_is_counted_and_its_module_named() {
    let fatal = |minutes, tag| record(minutes, tag, "fatal", "memory error");
    for (tag, log, count, modules) in [
        // The driver's label cannot be compared with the firmware's name.
        ("same", edac_on(7, DIMM) + &fatal(7, "{1}"), 1, vec![DIMM]),
        (
            "apart",
            edac_on(42, DIMM) + &fatal(7, "{1}"),
            2,
            vec!["CPU1 DIMM_A1", DIMM],
        ),
        // Both names are the firmware's.
        (
            "same-name",
            edac_on(7, "CPU1 DIMM_A1") + &fatal(7, "{1}"),
            1,
            vec!["CPU1 DIMM_A1"],
        ),
        (
            "other-name",
            edac_on(7, "CPU1 DIMM_B1") + &fatal(7, "{1}"),
            2,
            vec!["CPU1 DIMM_A1", "CPU1 DIMM_B1"],
        ),
        // One line of one error answers for one record.
        (
            "two-records",
            edac_on(7, DIMM) + &fatal(7, "{1}") + &fatal(7, "{2}"),
            2,
            vec!["CPU1 DIMM_A1", DIMM],
        ),
        // Of another severity, it is another fault.
        (
            "other-severity",
            edac(7, 1, "CE") + &fatal(7, "{1}"),
            1,
            vec!["CPU1 DIMM_A1"],
        ),
    ] {
        let n = read(&format!("memory-twin-{tag}"), old() + &log);
        assert_eq!(n["uncorrected"], count, "{tag}: {n}");
        let mut named: Vec<&str> = n["modules"]
            .as_array()
            .expect("modules")
            .iter()
            .filter(|m| m["uncorrected"].as_u64() > Some(0))
            .filter_map(|m| m["module"].as_str())
            .collect();
        named.sort_unstable();
        assert_eq!(named, modules, "{tag}: {n}");
    }
}

/// A log too short to show a zero shows the errors it holds, and is unread
/// for the kind it holds none of (review aacabf22 F2).
#[test]
fn a_short_log_shows_the_errors_it_holds_and_no_zero() {
    for (kind, held, none) in [
        ("CE", "corrected", "uncorrected"),
        ("UE", "uncorrected", "corrected"),
    ] {
        let n = read(&format!("memory-short-{kind}"), edac(4, 1, kind));
        assert_eq!(n[held], 1, "{n}");
        assert!(n[none].is_null(), "{n}");
        assert!(
            n["unread"]
                .as_str()
                .is_some_and(|u| u.contains("reaches back only to")),
            "{n}"
        );

        // Its boot is in it, so it holds all there was.
        let booted = line(5, "Linux version 6.18.42-talos") + &edac(4, 1, kind);
        let n = read(&format!("memory-booted-{kind}"), booted);
        assert_eq!(n[none], 0, "{n}");
        assert!(n.get("unread").is_none(), "{n}");
    }
}

#[test]
fn a_fatal_record_replayed_from_the_boot_before_is_counted() {
    let n = read(
        "memory-bert",
        [
            line(3, "Linux version 6.18.42-talos"),
            line(3, "BERT: Error records from previous boot:"),
            record(3, "", "fatal", "memory error"),
        ]
        .concat(),
    );
    assert_eq!(n["uncorrected"], 1, "{n}");
}

#[test]
fn a_node_that_was_not_read_is_unread_and_never_zero() {
    let quiet = || line(5, "usb 1-1: new device");
    let w = World::new(
        "memory-unread",
        &[
            ("cp-1", "10.20.0.11", Some(old())),
            ("cp-2", "10.20.0.12", None),
            ("cp-3", "10.20.0.13", Some(String::new())),
            ("w-1", "10.20.0.21", Some(quiet())),
            (
                "w-2",
                "10.20.0.22",
                Some(line(5, "Linux version 6.18.42-talos") + &quiet()),
            ),
            ("w-4", "10.20.0.24,10.20.0.21", Some(old())),
        ],
    );
    let obs = w.observe();
    let node = |id: &str| {
        obs["nodes"]
            .as_array()
            .and_then(|a| a.iter().find(|n| n["id"] == id))
            .unwrap_or_else(|| panic!("no {id}: {obs}"))
    };
    for id in ["cp-1", "w-2"] {
        assert_eq!(node(id)["corrected"], 0, "{obs}");
        assert_eq!(node(id)["uncorrected"], 0, "{obs}");
    }
    for (id, why) in [
        ("cp-2", "connection refused"),
        ("cp-3", "no line with a time"),
        ("w-1", "reaches back only to"),
        ("w-4", "not one IPv4 or IPv6 address literal"),
    ] {
        let n = node(id);
        assert!(
            n["corrected"].is_null() && n["uncorrected"].is_null(),
            "{id}: {n}"
        );
        assert!(
            n["unread"].as_str().is_some_and(|u| u.contains(why)),
            "{id} must say `{why}`: {n}"
        );
    }
    let calls = std::fs::read_to_string(w.dir.join("sudo.calls")).expect("calls");
    assert!(
        !calls.contains("10.20.0.24,"),
        "an address list never reaches talosctl: {calls}"
    );
    assert!(
        calls
            .lines()
            .filter(|l| l.contains("/talosctl"))
            .all(|l| l.contains("timeout 7 /talosctl --talosconfig=/tc -n ")
                && l.ends_with(" dmesg")),
        "bounded, and dmesg is the one call: {calls}"
    );
}

#[test]
fn the_reading_is_posted_and_no_node_list_posts_nothing() {
    let w = World::new(
        "memory-post",
        &[("w-3", "10.20.0.17", Some(old() + &edac(5, 2, "CE")))],
    );
    let posted = w.dir.join("posted.json");
    let out = w.run(
        &[],
        &[("JOBS_API", "http://stub"), ("STUB_NODES_FAIL", "1")],
    );
    assert!(
        !out.status.success(),
        "a reading of nothing is a failed run"
    );
    assert!(!posted.exists(), "nothing may be posted for no node list");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("bind source path does not exist"),
        "docker's own words"
    );

    let out = w.run(&[], &[("JOBS_API", "http://stub")]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let body: Value =
        serde_json::from_str(&std::fs::read_to_string(&posted).expect("posted")).expect("json");
    assert_eq!(body["scope"], "node-memory");
    assert_eq!(body["window_minutes"], 60);
    assert_eq!(body["nodes"][0]["corrected"], 2);

    let refused = w.run(&[], &[("JOBS_API", "http://stub"), ("STUB_STATUS", "503")]);
    assert!(
        !refused.status.success(),
        "a reading not recorded is a failed run"
    );
}
