//! `infra/cluster/talos/check-declared.sh` is RUN, not read — against
//! synthetic `talosctl get machineconfig -o yaml` documents built from
//! the values David read off the LIVE nodes on 2026-09-15 (backlog
//! 08430090), so every verdict below is one the comparator actually
//! reached. Nothing here touches a cluster or needs a credential.
//!
//! WHY THIS FILE EXISTS. The gate depends on Talos machine-config entries
//! (w-1's `machine.files` + `machine.kubelet.extraMounts` for the gate
//! seed, the kubelet image-GC thresholds, the registry mirror the whole
//! cluster pulls through) that until this car lived only on a laptop.
//! `infra/cluster/talos/patches/<node>.yaml` is now the declaration and
//! the comparator reads the live config against it in the vocabulary
//! design 16115a17 decided: MATCH / DRIFT (both values printed) /
//! UNDECLARED, plus ABSENT and DOUBLED — the second is the w-1 case as
//! found: the gate-seed `files` entry applied by hand twice on
//! 2026-09-12, identical, so the live config carries it two times.
//!
//! The live document is doubled at a second level too: `talosctl get
//! machineconfig` prints the config resource more than once (two copies
//! in David's output, ~115 lines apart on w-1), so a comparator that
//! counted entries across documents would read every node as DOUBLED.
//! The fixture carries that shape on purpose.

use boss_testing::{feed_stdin, repo_root};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn scratch(case: &str) -> PathBuf {
    boss_testing::scratch_dir(&format!("talos-check-declared-{case}"))
}

fn script() -> PathBuf {
    repo_root().join("infra/cluster/talos/check-declared.sh")
}

fn patches_dir() -> PathBuf {
    repo_root().join("infra/cluster/talos/patches")
}

/// What a node's live config carries, in the classes the comparator
/// reads. Defaults are "nothing", so each case says exactly what its
/// live node has.
#[derive(Clone, Default)]
struct Live {
    hostname: Option<&'static str>,
    /// How many copies of the gate-seed `machine.files` entry (w-1 live
    /// on 2026-09-15: 2).
    seed_file_copies: usize,
    seed_mount: bool,
    /// `(imageGCHighThresholdPercent, imageGCLowThresholdPercent)`.
    image_gc: Option<(u32, u32)>,
    mirror: bool,
    /// Longhorn's `/var/lib/longhorn` bind — the shape of the `- rw`
    /// David's grep showed on every control plane before its
    /// `extraConfig:`. No control plane declares it; w-1 and w-4 do.
    other_mount: bool,
    /// The kubelet bind for the gate volume at /var/mnt/gate (backlog
    /// 52ea56ac, declared 2026-09-30 for w-1's second NVMe).
    gate_mount: bool,
    /// The `gate` UserVolumeConfig document, by its disk selector. A
    /// config carrying one is MULTI-document, so the resource prints its
    /// spec as a block string (the only way two documents fit under one
    /// `spec:` key) — the other shape find_configs was written to read.
    gate_volume: Option<&'static str>,
    /// The `scratch` UserVolumeConfig document, by its disk selector
    /// (design 3c475a19 car 2, backlog 46328c3a): w-1's Kingston as the
    /// Longhorn scratch disk. Printed after the gate volume.
    scratch_volume: Option<&'static str>,
    /// `machine.nodeAnnotations` carrying the Longhorn tag annotation
    /// (backlog e14a472d): the node's disks may hold a dev-build
    /// worker's replica.
    longhorn_tag: bool,
    /// `machine.install.diskSelector.model` beside the kernel name every
    /// fixture's `install.disk` carries (design ae40927c, backlog
    /// 25d682bd): the install disk chosen by what it is.
    install_model: Option<&'static str>,
    /// w-4's gate directory (design f0a10a23 car 3, backlog 739d417d):
    /// its `machine.files` marker under /var/local/gate and the kubelet
    /// bind of /var/local/gate, both live.
    gate_dir: bool,
}

/// The model design ae40927c selects w-1's install disk by, exact: its
/// two 1 TB NVMe disks are 1000204886016 bytes each, so only the model
/// tells the Samsung system disk from the Kingston, and it matches
/// exactly one disk (talos-get fb14b652, 2026-10-31T04:50Z).
const W1_INSTALL_MODEL: &str = "Samsung SSD 980 PRO 1TB";

/// The Longhorn tag every worker declares, as Talos prints the
/// annotation: a JSON list in a single-quoted YAML string.
const LONGHORN_TAG_LINE: &str = r#"node.longhorn.io/default-node-tags: '["dev-build"]'"#;

/// The selector design 8457c07b decided for the gate disk: never a
/// serial or a kernel name, because adding a disk renumbered the forge's
/// devices on 2026-09-21. The fourth term (design 121f44a1, backlog
/// 88b35891) keeps the Kingston SNV3S1000G out by MODEL, so a volume
/// provisioned anew lands on a Micron and never again on the budget
/// drive that bottlenecked the gates.
const GATE_SELECTOR: &str = r#"!system_disk && disk.transport == "nvme" && disk.size > 500u * GB && disk.model != "KINGSTON SNV3S1000G""#;

/// The selector design 3c475a19 car 2 gives the scratch volume (backlog
/// 46328c3a): the one disk the gate selector's fourth term refuses, by
/// the same model string, so exactly one of the two volumes can take
/// the Kingston and neither can take the other's disk.
const SCRATCH_SELECTOR: &str =
    r#"!system_disk && disk.transport == "nvme" && disk.model == "KINGSTON SNV3S1000G""#;

/// The `gate` user volume as a second config document, at column 0.
fn gate_volume_doc(selector: &str) -> String {
    user_volume_doc("gate", selector)
}

/// One user volume document as w-1 declares them, at column 0.
fn user_volume_doc(name: &str, selector: &str) -> String {
    format!(
        "apiVersion: v1alpha1\n\
         kind: UserVolumeConfig\n\
         name: {name}\n\
         provisioning:\n\
         \x20   diskSelector:\n\
         \x20       match: '{selector}'\n\
         \x20   minSize: 500GB\n\
         \x20   grow: true\n\
         filesystem:\n\
         \x20   type: xfs\n"
    )
}

/// Indent every non-empty line by `n` spaces.
fn indent(text: &str, n: usize) -> String {
    let pad = " ".repeat(n);
    text.lines()
        .map(|l| {
            if l.is_empty() {
                "\n".to_string()
            } else {
                format!("{pad}{l}\n")
            }
        })
        .collect()
}

/// The `machine:` section of one config, indented as `talosctl` prints
/// it (4 spaces, the whole config nested under `spec:`).
fn machine_section(live: &Live) -> String {
    let mut s = String::new();
    s.push_str("    machine:\n");
    s.push_str("        type: worker\n");
    s.push_str("        token: REDACTED\n");
    s.push_str("        kubelet:\n");
    s.push_str("            image: ghcr.io/siderolabs/kubelet:v1.33.0\n");
    if live.seed_mount || live.other_mount || live.gate_mount || live.gate_dir {
        s.push_str("            extraMounts:\n");
        if live.other_mount {
            s.push_str(
                "                - destination: /var/lib/longhorn\n\
                 \x20                 type: bind\n\
                 \x20                 source: /var/lib/longhorn\n\
                 \x20                 options:\n\
                 \x20                   - bind\n\
                 \x20                   - rshared\n\
                 \x20                   - rw\n",
            );
        }
        if live.seed_mount {
            s.push_str(
                "                - destination: /var/local/gate-seed\n\
                 \x20                 type: bind\n\
                 \x20                 source: /var/local/gate-seed\n\
                 \x20                 options:\n\
                 \x20                   - bind\n\
                 \x20                   - rshared\n\
                 \x20                   - rw\n",
            );
        }
        if live.gate_mount {
            s.push_str(
                "                - destination: /var/mnt/gate\n\
                 \x20                 type: bind\n\
                 \x20                 source: /var/mnt/gate\n\
                 \x20                 options:\n\
                 \x20                   - bind\n\
                 \x20                   - rshared\n\
                 \x20                   - rw\n",
            );
        }
        if live.gate_dir {
            s.push_str(
                "                - destination: /var/local/gate\n\
                 \x20                 type: bind\n\
                 \x20                 source: /var/local/gate\n\
                 \x20                 options:\n\
                 \x20                   - bind\n\
                 \x20                   - rshared\n\
                 \x20                   - rw\n",
            );
        }
    }
    if let Some((high, low)) = live.image_gc {
        s.push_str("            extraConfig:\n");
        s.push_str(&format!(
            "                imageGCHighThresholdPercent: {high}\n"
        ));
        s.push_str(&format!(
            "                imageGCLowThresholdPercent: {low}\n"
        ));
    }
    s.push_str("            defaultRuntimeSeccompProfileEnabled: true\n");
    s.push_str("            disableManifestsDirectory: true\n");
    s.push_str("        network:\n");
    if let Some(h) = live.hostname {
        s.push_str(&format!("            hostname: {h}\n"));
    }
    s.push_str("            interfaces:\n");
    s.push_str("                - interface: eth0\n");
    s.push_str("                  dhcp: true\n");
    s.push_str("        install:\n");
    s.push_str("            disk: /dev/nvme0n1\n");
    s.push_str("            wipe: false\n");
    if let Some(model) = live.install_model {
        s.push_str("            diskSelector:\n");
        s.push_str(&format!("                model: {model}\n"));
    }
    if live.seed_file_copies > 0 || live.gate_dir {
        s.push_str("        files:\n");
        for _ in 0..live.seed_file_copies {
            s.push_str(
                "            - content: |\n\
                 \x20               local PV gate-seed-w-1 (infra/cluster/manifests/gate-seed-local.yaml) mounts this directory\n\
                 \x20             permissions: 0o644\n\
                 \x20             path: /var/local/gate-seed/.declared-by-talos\n\
                 \x20             op: create\n",
            );
        }
        if live.gate_dir {
            s.push_str(
                "            - content: |\n\
                 \x20               local PV gate-w-4 (infra/cluster/manifests/gate-seed-local.yaml) mounts this directory\n\
                 \x20             permissions: 0o644\n\
                 \x20             path: /var/local/gate/.declared-by-talos\n\
                 \x20             op: create\n",
            );
        }
    }
    if live.mirror {
        s.push_str(
            "        registries:\n\
             \x20           mirrors:\n\
             \x20               10.20.0.15:3000:\n\
             \x20                   endpoints:\n\
             \x20                       - http://10.20.0.15:3000\n",
        );
    }
    if live.longhorn_tag {
        s.push_str("        nodeAnnotations:\n");
        s.push_str(&format!("            {LONGHORN_TAG_LINE}\n"));
    }
    s.push_str("        features:\n");
    s.push_str("            rbac: true\n");
    s.push_str("            stableHostname: true\n");
    s
}

/// The node's whole machine config as the node stores it — what
/// `talosctl read /system/state/config.yaml` prints: the v1alpha1
/// document at column 0, then any further document after `---`.
fn raw_config(live: &Live) -> String {
    let body: String = config_body(live)
        .lines()
        .map(|l| format!("{}\n", l.strip_prefix("    ").unwrap_or(l)))
        .collect();
    let body = match live.gate_volume {
        Some(sel) => format!("{body}---\n{}", gate_volume_doc(sel)),
        None => body,
    };
    match live.scratch_volume {
        Some(sel) => format!("{body}---\n{}", user_volume_doc("scratch", sel)),
        None => body,
    }
}

/// One `MachineConfigs.config.talos.dev` resource as `talosctl get
/// machineconfig -o yaml` prints it, with the `cluster:` tail a real
/// document carries after `machine:`. A single-document config prints
/// its spec as a mapping; a multi-document one (a user volume beside
/// v1alpha1) as a block string holding every document.
fn resource(node_ip: &str, id: &str, live: &Live) -> String {
    let spec = if live.gate_volume.is_some() || live.scratch_volume.is_some() {
        format!("spec: |\n{}", indent(&raw_config(live), 4))
    } else {
        format!("spec:\n{}", config_body(live))
    };
    format!(
        "node: {node_ip}\n\
         metadata:\n\
         \x20   namespace: config\n\
         \x20   type: MachineConfigs.config.talos.dev\n\
         \x20   id: {id}\n\
         \x20   version: 3\n\
         \x20   owner: config.MachineConfigController\n\
         \x20   phase: running\n\
         {spec}"
    )
}

/// The v1alpha1 document, indented four spaces as it sits under `spec:`.
fn config_body(live: &Live) -> String {
    format!(
        "\x20   version: v1alpha1 # Indicates the schema used to decode the contents.\n\
         \x20   debug: false\n\
         \x20   persist: true\n\
         {machine}\
         \x20   cluster:\n\
         \x20       id: REDACTED\n\
         \x20       secret: REDACTED\n\
         \x20       controlPlane:\n\
         \x20           endpoint: https://10.20.0.10:6443\n\
         \x20       network:\n\
         \x20           dnsDomain: cluster.local\n\
         \x20           podSubnets:\n\
         \x20               - 10.244.0.0/16\n\
         \x20           serviceSubnets:\n\
         \x20               - 10.96.0.0/12\n\
         \x20       token: REDACTED\n\
         \x20       ca:\n\
         \x20           crt: REDACTED\n\
         \x20           key: \"\"\n",
        machine = machine_section(live),
    )
}

/// The whole `talosctl get machineconfig -o yaml` output: the config
/// resource printed TWICE (the shape of David's 2026-09-15 read), the
/// two copies identical, separated the way talosctl separates documents.
fn live_yaml(node_ip: &str, live: &Live) -> String {
    format!(
        "{}---\n{}",
        resource(node_ip, "v1alpha1", live),
        resource(node_ip, "persistent", live)
    )
}

/// w-1 exactly as read on 2026-09-15: the seed file entry twice, the
/// seed mount once, the mirror, and Longhorn's /var/lib/longhorn bind,
/// which every read since 2026-11-12 found live and which the
/// declaration names since backlog 1d3d97f6.
fn w1_as_found() -> Live {
    Live {
        hostname: Some("w-1"),
        seed_file_copies: 2,
        seed_mount: true,
        image_gc: None,
        mirror: true,
        other_mount: true,
        gate_mount: false,
        gate_volume: None,
        scratch_volume: None,
        longhorn_tag: false,
        install_model: None,
        gate_dir: false,
    }
}

/// w-1 as its declaration says it should be once David has applied the
/// gate volume (52ea56ac), the image-GC pair (67e98635) and removed the
/// doubled seed file entry. No /var/mnt/gate kubelet mount: review
/// a79746c6 withdrew it. The Longhorn tag (e14a472d) is declared too,
/// the Kingston's scratch volume (46328c3a) and the install disk by
/// model (25d682bd).
fn w1_as_declared() -> Live {
    Live {
        seed_file_copies: 1,
        image_gc: Some((50, 40)),
        gate_volume: Some(GATE_SELECTOR),
        scratch_volume: Some(SCRATCH_SELECTOR),
        longhorn_tag: true,
        install_model: Some(W1_INSTALL_MODEL),
        ..w1_as_found()
    }
}

/// w-1 as it stood on 2026-10-19 when its Longhorn disk fell under the
/// scheduling floor (backlog 67e98635): the gate volume applied, the
/// seed file entry still doubled as far as anything has read, and NO
/// image-GC pair, so the kubelet ran its 85% default.
fn w1_before_the_gc_pair() -> Live {
    Live {
        gate_volume: Some(GATE_SELECTOR),
        // Not live on 2026-10-19 either — declared later, for e14a472d,
        // 46328c3a and 25d682bd — and set here so each case on this
        // fixture isolates the GC pair.
        scratch_volume: Some(SCRATCH_SELECTOR),
        longhorn_tag: true,
        install_model: Some(W1_INSTALL_MODEL),
        ..w1_as_found()
    }
}

/// The image-GC pair a declaration carries, read off its text.
fn gc_pair(body: &str, node: &str) -> (u32, u32) {
    let pct = |key: &str| -> u32 {
        let prefix = format!("{key}: ");
        body.lines()
            .find_map(|l| l.trim().strip_prefix(prefix.as_str()))
            .unwrap_or_else(|| panic!("{node}.yaml declares {key}:\n{body}"))
            .parse()
            .unwrap()
    };
    (
        pct("imageGCHighThresholdPercent"),
        pct("imageGCLowThresholdPercent"),
    )
}

fn run(args: &[&str], stdin: &str, patches: Option<&Path>, path_env: Option<&Path>) -> Output {
    use std::process::Stdio;
    // `/bin/bash` by absolute path: the no-python case empties PATH, and
    // the shell must still be found for the script to refuse in.
    let mut cmd = Command::new("/bin/bash");
    cmd.arg(script())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(p) = patches {
        cmd.env("BOSS_TALOS_PATCHES", p);
    }
    if let Some(p) = path_env {
        cmd.env("PATH", p);
    }
    let mut child = cmd.spawn().expect("spawn check-declared.sh");
    // A usage refusal exits before it reads stdin, so the write races
    // the exit (backlog 28f29f0b); the one tolerant write lives in
    // boss_testing::feed_stdin, shared with the dns twin (d0eafe94).
    feed_stdin(&mut child, stdin.as_bytes());
    child.wait_with_output().unwrap()
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn code(out: &Output) -> i32 {
    out.status.code().unwrap_or(-1)
}

/// The count of lines starting with a given verdict word.
fn lines_with(out: &Output, verdict: &str) -> Vec<String> {
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.starts_with(verdict))
        .map(str::to_string)
        .collect()
}

#[test]
fn w1_as_found_reads_the_doubled_seed_file_as_doubled_and_exits_1() {
    let out = run(
        &["w-1"],
        &live_yaml("10.20.0.14", &w1_as_found()),
        None,
        None,
    );
    let t = text(&out);
    let doubled = lines_with(&out, "DOUBLED");
    assert_eq!(doubled.len(), 1, "one DOUBLED finding expected:\n{t}");
    assert!(
        doubled[0].contains("machine.files[/var/local/gate-seed/.declared-by-talos]")
            && doubled[0].contains("2 copies"),
        "DOUBLED names the entry and the count:\n{t}"
    );
    // The doubled DOCUMENT (two resources) must not double anything else:
    // the mount and the mirror are declared once and found once.
    assert!(
        t.contains("MATCH      machine.kubelet.extraMounts[/var/local/gate-seed]"),
        "the mount matches:\n{t}"
    );
    assert!(
        t.contains("MATCH      machine.registries.mirrors[10.20.0.15:3000]"),
        "the mirror matches:\n{t}"
    );
    assert_eq!(code(&out), 1, "any DOUBLED is exit 1:\n{t}");
}

#[test]
fn w1_deduped_equals_the_declaration_and_exits_0() {
    let live = w1_as_declared();
    let out = run(&["w-1"], &live_yaml("10.20.0.14", &live), None, None);
    let t = text(&out);
    assert_eq!(
        code(&out),
        0,
        "a live config equal to the declaration is exit 0:\n{t}"
    );
    assert_eq!(
        lines_with(&out, "MATCH").len(),
        10,
        "file, the seed and Longhorn mounts, the two GC keys, mirror, the Longhorn tag, the install model, the gate and scratch volumes:\n{t}"
    );
    assert!(
        t.contains("MATCH      UserVolumeConfig[gate]"),
        "the user volume is read out of the multi-document spec:\n{t}"
    );
    assert!(
        t.contains("MATCH      UserVolumeConfig[scratch]"),
        "and the third document beside it:\n{t}"
    );
    for v in ["DRIFT", "ABSENT", "DOUBLED", "UNDECLARED"] {
        assert!(lines_with(&out, v).is_empty(), "no {v} expected:\n{t}");
    }
}

/// `talosctl read /system/state/config.yaml` — the config as the node
/// stores it, every document at column 0 — reads exactly like the
/// resource form. It is the form the apply sequence feeds the check,
/// because it is what the node holds rather than a rendering of it.
#[test]
fn the_stored_config_reads_like_the_resource_and_finds_the_gate_volume() {
    let out = run(&["w-1"], &raw_config(&w1_as_declared()), None, None);
    let t = text(&out);
    assert_eq!(code(&out), 0, "{t}");
    assert_eq!(lines_with(&out, "MATCH").len(), 10, "{t}");
    assert!(t.contains("MATCH      UserVolumeConfig[gate]"), "{t}");
    assert!(t.contains("MATCH      UserVolumeConfig[scratch]"), "{t}");
    assert!(t.contains("id=(raw)"), "says which document it read:\n{t}");
}

/// Before David applies the patch, the node has no gate volume: it is
/// named ABSENT, and nothing else moves.
#[test]
fn before_the_apply_the_gate_volume_reads_absent() {
    let live = Live {
        gate_volume: None,
        ..w1_as_declared()
    };
    let out = run(&["w-1"], &live_yaml("10.20.0.14", &live), None, None);
    let t = text(&out);
    let absent = lines_with(&out, "ABSENT");
    assert_eq!(absent.len(), 1, "{t}");
    assert!(
        absent
            .iter()
            .any(|l| l.contains("UserVolumeConfig[gate]") && l.contains("500u * GB")),
        "ABSENT prints the declared document:\n{t}"
    );
    assert_eq!(lines_with(&out, "MATCH").len(), 9, "{t}");
    assert_eq!(code(&out), 1, "{t}");
}

/// The state the scratch-disk car lands in (backlog 46328c3a): w-1 as
/// it runs today, everything applied but the Kingston's `scratch`
/// volume, reads that one document ABSENT — and `--absent` narrows the
/// patch node-converge applies to it alone, so the converge adds the
/// volume and touches nothing live.
#[test]
fn before_its_converge_the_scratch_volume_reads_absent_and_narrows_to_itself() {
    let live = Live {
        scratch_volume: None,
        ..w1_as_declared()
    };
    let out = run(&["w-1"], &live_yaml("10.20.0.14", &live), None, None);
    let t = text(&out);
    let absent = lines_with(&out, "ABSENT");
    assert_eq!(absent.len(), 1, "{t}");
    assert!(
        absent[0].contains("UserVolumeConfig[scratch]")
            && absent[0].contains("KINGSTON SNV3S1000G"),
        "ABSENT prints the declared document:\n{t}"
    );
    assert_eq!(lines_with(&out, "MATCH").len(), 9, "{t}");
    assert_eq!(code(&out), 1, "{t}");

    let out = run(
        &["--absent", "w-1"],
        &live_yaml("10.20.0.14", &live),
        None,
        None,
    );
    let t = text(&out);
    assert_eq!(code(&out), 0, "{t}");
    let frag = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        frag.starts_with("apiVersion: v1alpha1\nkind: UserVolumeConfig\nname: scratch\n"),
        "the scratch document, first and alone:\n{frag}"
    );
    assert!(!frag.contains("name: gate"), "{frag}");
    assert!(!frag.contains("machine:"), "{frag}");
}

/// A /var/mnt/gate kubelet mount found live — the withdrawn entry,
/// applied from the first fragment — is named UNDECLARED, so the hazard
/// review a79746c6 found (the kubelet MkdirAll's it on EPHEMERAL) is
/// visible on every read until it is removed live.
#[test]
fn a_live_gate_mount_the_declaration_withdrew_reads_undeclared() {
    let live = Live {
        gate_mount: true,
        ..w1_as_declared()
    };
    let out = run(&["w-1"], &live_yaml("10.20.0.14", &live), None, None);
    let t = text(&out);
    let undeclared = lines_with(&out, "UNDECLARED");
    assert_eq!(undeclared.len(), 1, "{t}");
    assert!(
        undeclared[0].contains("machine.kubelet.extraMounts[/var/mnt/gate]"),
        "{t}"
    );
}

/// No hostname in the live config means the check cannot tell whose
/// config it read (review a79746c6, finding 7): it still compares, but
/// says UNVERIFIED on its own line and in the summary.
#[test]
fn a_live_config_without_a_hostname_is_named_unverified() {
    let live = Live {
        hostname: None,
        ..w1_as_declared()
    };
    let out = run(&["w-1"], &raw_config(&live), None, None);
    let t = text(&out);
    assert_eq!(lines_with(&out, "UNVERIFIED").len(), 1, "{t}");
    assert!(
        t.contains("node identity UNVERIFIED"),
        "the summary repeats it:\n{t}"
    );
    let named = run(&["w-1"], &raw_config(&w1_as_declared()), None, None);
    assert!(!text(&named).contains("UNVERIFIED"), "{}", text(&named));
}

/// A volume that picked its disk some other way — a serial, the shape
/// the decision refused — is DRIFT, both selectors printed.
#[test]
fn a_gate_volume_chosen_by_another_selector_is_drift_naming_both() {
    let live = Live {
        gate_volume: Some(r#"disk.serial == "S6XNNG0T123456""#),
        ..w1_as_declared()
    };
    let out = run(&["w-1"], &live_yaml("10.20.0.14", &live), None, None);
    let t = text(&out);
    let drift = lines_with(&out, "DRIFT");
    assert_eq!(drift.len(), 1, "{t}");
    assert!(
        drift[0].contains("UserVolumeConfig[gate]")
            && drift[0].contains("500u * GB")
            && drift[0].contains("S6XNNG0T123456"),
        "DRIFT prints both documents:\n{t}"
    );
    assert_eq!(code(&out), 1, "{t}");
}

/// A live user volume no declaration names is the third state:
/// reported, never a failure.
#[test]
fn a_live_user_volume_no_declaration_names_is_undeclared() {
    let dir = scratch("undeclared-volume");
    let patches = dir.join("patches");
    std::fs::create_dir_all(&patches).unwrap();
    std::fs::write(
        patches.join("w-1.yaml"),
        "machine:\n  registries:\n    mirrors:\n      10.20.0.15:3000:\n        endpoints:\n          - http://10.20.0.15:3000\n",
    )
    .unwrap();
    let live = Live {
        hostname: Some("w-1"),
        mirror: true,
        gate_volume: Some(GATE_SELECTOR),
        ..Live::default()
    };
    let out = run(
        &["w-1"],
        &live_yaml("10.20.0.14", &live),
        Some(&patches),
        None,
    );
    let t = text(&out);
    let undeclared = lines_with(&out, "UNDECLARED");
    assert_eq!(undeclared.len(), 1, "{t}");
    assert!(undeclared[0].contains("UserVolumeConfig[gate]"), "{t}");
    assert_eq!(code(&out), 0, "{t}");
}

/// A declaration document that is neither the machine fragment nor a
/// user volume is refused, naming it, rather than silently skipped: a
/// comparator that ignores half its declaration reports a clean node.
#[test]
fn a_declaration_document_the_check_cannot_compare_is_refused() {
    let dir = scratch("unknown-doc");
    let patches = dir.join("patches");
    std::fs::create_dir_all(&patches).unwrap();
    std::fs::write(
        patches.join("w-1.yaml"),
        "machine:\n  registries:\n    mirrors:\n      10.20.0.15:3000:\n        endpoints:\n          - http://10.20.0.15:3000\n---\napiVersion: v1alpha1\nkind: SideroLinkConfig\napiUrl: https://example.test\n",
    )
    .unwrap();
    let live = Live {
        hostname: Some("w-1"),
        mirror: true,
        ..Live::default()
    };
    let out = run(
        &["w-1"],
        &live_yaml("10.20.0.14", &live),
        Some(&patches),
        None,
    );
    let t = text(&out);
    assert_eq!(code(&out), 2, "{t}");
    assert!(t.contains("SideroLinkConfig"), "names the document:\n{t}");
}

#[test]
fn a_file_argument_is_read_instead_of_stdin() {
    let dir = scratch("file-arg");
    let live = w1_as_declared();
    let f = dir.join("w-1.live.yaml");
    std::fs::write(&f, live_yaml("10.20.0.14", &live)).unwrap();
    let out = run(&["w-1", f.to_str().unwrap()], "", None, None);
    assert_eq!(code(&out), 0, "{}", text(&out));
}

#[test]
fn every_control_plane_declaration_matches_its_live_values() {
    // The numbers David read on 2026-09-15: cp-2 40/30, cp-1 and cp-3
    // 50/40, the mirror everywhere. The declarations in the tree must
    // equal them — this is the test that pins the patch files to the
    // measurement they were written from.
    for (node, ip, gc) in [
        ("cp-1", "10.20.0.11", (50, 40)),
        ("cp-2", "10.20.0.12", (40, 30)),
        ("cp-3", "10.20.0.13", (50, 40)),
    ] {
        let live = Live {
            hostname: Some(node),
            image_gc: Some(gc),
            mirror: true,
            ..Live::default()
        };
        let out = run(&[node], &live_yaml(ip, &live), None, None);
        let t = text(&out);
        assert_eq!(code(&out), 0, "{node}: {t}");
        assert_eq!(
            lines_with(&out, "MATCH").len(),
            3,
            "{node}: two GC keys + mirror:\n{t}"
        );
    }
}

/// w-2's disk is old CI images (backlog 666e0570, measured 2026-10-09 by
/// node-disk-usage, ops-request 33c7653e): imagefs 73.0 of 81.7 GiB used
/// on a 109.6 GiB disk, 27.9 GiB available — at Longhorn's 25% minimum,
/// so Longhorn stops scheduling replicas there, while the kubelet's
/// default image-GC line (85% used) lies past that floor and had not
/// fired. The declaration is cp-1/cp-3's pair, and the check reads it the
/// way node-converge will: ABSENT before the apply, MATCH after, and the
/// live mirror UNDECLARED both times (MIRROR_NOT_DECLARED says why).
#[test]
fn w2_declares_an_image_gc_pair_that_fires_before_longhorns_floor() {
    let body = std::fs::read_to_string(patches_dir().join("w-2.yaml")).unwrap();
    let pct = |key: &str| -> u32 {
        let prefix = format!("{key}: ");
        body.lines()
            .find_map(|l| l.trim().strip_prefix(prefix.as_str()))
            .unwrap_or_else(|| panic!("w-2.yaml declares {key}:\n{body}"))
            .parse()
            .unwrap()
    };
    let (high, low) = (
        pct("imageGCHighThresholdPercent"),
        pct("imageGCLowThresholdPercent"),
    );
    // Longhorn refuses new replicas below 25% available, i.e. above 75%
    // used: the kubelet must start collecting before that, and collect
    // down past where it started.
    assert!(high < 75, "GC starts at {high}% used, past Longhorn's 75%");
    assert!(low < high, "GC frees to {low}%, below its {high}% start");
    assert_eq!((high, low), (50, 40), "cp-1 and cp-3's pair");

    let before = Live {
        hostname: Some("w-2"),
        mirror: true,
        ..Live::default()
    };
    let out = run(&["w-2"], &live_yaml("10.20.0.16", &before), None, None);
    let t = text(&out);
    assert_eq!(code(&out), 1, "not applied yet: {t}");
    let absent = lines_with(&out, "ABSENT");
    assert_eq!(absent.len(), 3, "both GC keys and the Longhorn tag:\n{t}");
    assert!(
        absent
            .iter()
            .any(|l| l.contains("machine.nodeAnnotations.node.longhorn.io/default-node-tags")),
        "the Longhorn tag is a declared entry read like any other:\n{t}"
    );
    let after = Live {
        image_gc: Some((50, 40)),
        longhorn_tag: true,
        ..before
    };
    let out = run(&["w-2"], &live_yaml("10.20.0.16", &after), None, None);
    let t = text(&out);
    assert_eq!(code(&out), 0, "applied: {t}");
    assert_eq!(
        lines_with(&out, "MATCH").len(),
        3,
        "both GC keys and the tag:\n{t}"
    );
    let undeclared = lines_with(&out, "UNDECLARED");
    assert!(
        undeclared.len() == 1 && undeclared[0].contains("10.20.0.15:3000"),
        "the live mirror is reported, never failed:\n{t}"
    );
}

/// w-1's Longhorn disk fell under its scheduling floor on 2026-10-19
/// (backlog 67e98635; ops-request c4331d4a, node-disk-usage w-1 at
/// 14:56Z): 231.2 GiB available of 928.9 against Longhorn's 25%
/// minimal-available floor of 232.2, imagefs 535.2 GiB used, and no
/// image-GC pair declared, so the kubelet's default 85% line lay past
/// Longhorn's 75%-used refusal and never fired. Every new worker volume
/// provisioned and never got a replica. The pair is w-2's and cp-1's —
/// the one that holds w-2 at 44.6% used today (ops-request 9984007c) —
/// and the check reads it ABSENT on w-1 as it stands, MATCH once applied.
#[test]
fn w1_declares_an_image_gc_pair_that_fires_before_longhorns_floor() {
    let body = std::fs::read_to_string(patches_dir().join("w-1.yaml")).unwrap();
    let (high, low) = gc_pair(&body, "w-1");
    assert!(high < 75, "GC starts at {high}% used, past Longhorn's 75%");
    assert!(low < high, "GC frees to {low}%, below its {high}% start");
    let w2 = std::fs::read_to_string(patches_dir().join("w-2.yaml")).unwrap();
    assert_eq!(
        (high, low),
        gc_pair(&w2, "w-2"),
        "one worker pair, not a third"
    );

    let out = run(
        &["w-1"],
        &live_yaml("10.20.0.14", &w1_before_the_gc_pair()),
        None,
        None,
    );
    let t = text(&out);
    let absent = lines_with(&out, "ABSENT");
    assert_eq!(absent.len(), 2, "both GC keys, nothing else:\n{t}");
    assert!(
        absent.iter().all(|l| l.contains("imageGC")),
        "only the GC pair is absent:\n{t}"
    );
    let out = run(
        &["w-1"],
        &live_yaml("10.20.0.14", &w1_as_declared()),
        None,
        None,
    );
    assert_eq!(code(&out), 0, "applied and de-duplicated: {}", text(&out));
}

/// THE NARROWED PATCH (backlog 9cf1673d's first half, built for
/// 67e98635). Talos's merge appends list entries it cannot key, so a
/// declaration whose list entries are already live cannot be re-applied
/// whole — w-1's, the node whose Longhorn floor stopped dev isolation.
/// `--absent` prints the declaration narrowed to the entries ABSENT live,
/// re-emitted in canonical form from the DECLARED values (never a live
/// one), and node-converge applies exactly that.
#[test]
fn absent_prints_only_the_declared_entries_absent_live_in_canonical_form() {
    // w-1's own declaration against w-1 as it stood: the doubled seed
    // file, the mount, the mirror and the gate volume are live; the
    // GC pair is what is missing, and the whole of what is printed.
    let out = run(
        &["--absent", "w-1"],
        &live_yaml("10.20.0.14", &w1_before_the_gc_pair()),
        None,
        None,
    );
    let t = text(&out);
    assert_eq!(code(&out), 0, "{t}");
    let body = std::fs::read_to_string(patches_dir().join("w-1.yaml")).unwrap();
    let (high, low) = gc_pair(&body, "w-1");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!(
            "machine:\n  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: {high}\n      imageGCLowThresholdPercent: {low}\n"
        ),
        "exactly the absent entries, canonical:\n{t}"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .lines()
            .all(|l| l.starts_with("read ")),
        "stderr carries the read line and no verdict: {t}"
    );

    // Several classes absent at once, a user volume among them: each is
    // printed under its own path, the volume as its own document, and
    // the printed fragment is itself a canonical declaration.
    let live = Live {
        hostname: Some("w-1"),
        mirror: true,
        ..Live::default()
    };
    let out = run(
        &["--absent", "w-1"],
        &live_yaml("10.20.0.14", &live),
        None,
        None,
    );
    let t = text(&out);
    assert_eq!(code(&out), 0, "{t}");
    let frag = String::from_utf8_lossy(&out.stdout).to_string();
    for want in [
        "  files:\n    - content: |\n",
        "      path: /var/local/gate-seed/.declared-by-talos\n",
        "    extraMounts:\n      - destination: /var/local/gate-seed\n",
        "      - destination: /var/lib/longhorn\n",
        "    extraConfig:\n      imageGCHighThresholdPercent: ",
        "  nodeAnnotations:\n    node.longhorn.io/default-node-tags: '[\"dev-build\"]'\n",
        "  install:\n    diskSelector:\n      model: Samsung SSD 980 PRO 1TB\n",
        "\n---\napiVersion: v1alpha1\nkind: UserVolumeConfig\nname: gate\n",
        "\n---\napiVersion: v1alpha1\nkind: UserVolumeConfig\nname: scratch\n",
    ] {
        assert!(
            frag.contains(want),
            "the fragment carries {want:?}:\n{frag}"
        );
    }
    assert!(
        !frag.contains("10.20.0.15:3000"),
        "the live mirror is not re-applied:\n{frag}"
    );
    assert!(
        !frag.contains("REDACTED") && !frag.contains("hostname"),
        "no live value:\n{frag}"
    );
    let dir = scratch("absent-fragment");
    let patches = dir.join("patches");
    std::fs::create_dir_all(&patches).unwrap();
    std::fs::write(patches.join("w-1.yaml"), &frag).unwrap();
    let classes = run(&["--only-read-classes", "w-1"], "", Some(&patches), None);
    assert_eq!(
        code(&classes),
        0,
        "the fragment is a declaration a converge may apply: {}",
        text(&classes)
    );
    let narrowed = run(
        &["w-1"],
        &live_yaml("10.20.0.14", &live),
        Some(&patches),
        None,
    );
    assert!(
        lines_with(&narrowed, "MATCH").is_empty() && lines_with(&narrowed, "ABSENT").len() == 9,
        "read against the same node, every entry of the fragment is ABSENT: {}",
        text(&narrowed)
    );

    // Nothing absent — every entry live, the seed file still doubled:
    // nothing to narrow to, said, and nothing printed.
    let none = run(
        &["--absent", "w-1"],
        &live_yaml(
            "10.20.0.14",
            &Live {
                seed_file_copies: 2,
                ..w1_as_declared()
            },
        ),
        None,
        None,
    );
    assert_eq!(code(&none), 4, "{}", text(&none));
    assert!(none.stdout.is_empty(), "{}", text(&none));
    assert!(text(&none).contains("ABSENT"), "says why: {}", text(&none));

    // A DRIFT is not absent: it is left out, and the caller decides.
    let drifted = Live {
        image_gc: Some((85, 80)),
        ..w1_before_the_gc_pair()
    };
    let out = run(
        &["--absent", "w-1"],
        &live_yaml("10.20.0.14", &drifted),
        None,
        None,
    );
    assert_eq!(code(&out), 4, "{}", text(&out));

    // Another node's config is refused, as the comparison refuses it.
    let out = run(
        &["--absent", "w-2"],
        &live_yaml("10.20.0.14", &w1_as_found()),
        None,
        None,
    );
    assert_eq!(code(&out), 2, "{}", text(&out));
    assert!(out.stdout.is_empty(), "{}", text(&out));
}

/// Backlog a93010a1, live 2026-11-07 18:45Z (ops-request 797b0d0d): with
/// w-1's gate volume retired, every machine entry of its declaration is
/// live and the volume is the one ABSENT entry, so `--absent` prints the
/// UserVolumeConfig document ALONE — and re-read, that patch was refused
/// as "not one machine-config fragment", so node-converge could not
/// provision the volume the move retired. A narrowed patch (`--narrowed`,
/// which node-converge passes for the patch it builds) may now be
/// UserVolumeConfig documents with no machine fragment; a DECLARATION is
/// still exactly one machine fragment plus volumes.
#[test]
fn a_volume_only_narrowing_is_a_narrowed_patch_and_never_a_declaration() {
    let retired = Live {
        gate_volume: None,
        ..w1_as_declared()
    };
    let out = run(
        &["--absent", "w-1"],
        &live_yaml("10.20.0.14", &retired),
        None,
        None,
    );
    let t = text(&out);
    assert_eq!(code(&out), 0, "{t}");
    let frag = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        frag.starts_with("apiVersion: v1alpha1\nkind: UserVolumeConfig\nname: gate\n"),
        "the volume document, first and alone:\n{frag}"
    );
    assert!(!frag.contains("machine:"), "no machine fragment:\n{frag}");
    assert!(!frag.contains("---"), "one document:\n{frag}");

    let dir = scratch("volume-only-narrowing");
    let patches = dir.join("patches");
    std::fs::create_dir_all(&patches).unwrap();
    std::fs::write(patches.join("w-1.yaml"), &frag).unwrap();

    // As the narrowed patch node-converge applies: admitted and read back.
    let classes = run(
        &["--narrowed", "--only-read-classes", "w-1"],
        "",
        Some(&patches),
        None,
    );
    assert_eq!(code(&classes), 0, "{}", text(&classes));
    let before = run(
        &["--narrowed", "w-1"],
        &live_yaml("10.20.0.14", &retired),
        Some(&patches),
        None,
    );
    assert_eq!(code(&before), 1, "{}", text(&before));
    let absent = lines_with(&before, "ABSENT");
    assert_eq!(absent.len(), 1, "{}", text(&before));
    assert!(
        absent[0].contains("UserVolumeConfig[gate]"),
        "{}",
        text(&before)
    );
    assert!(lines_with(&before, "MATCH").is_empty(), "{}", text(&before));
    let after = run(
        &["--narrowed", "w-1"],
        &live_yaml("10.20.0.14", &w1_as_declared()),
        Some(&patches),
        None,
    );
    assert_eq!(code(&after), 0, "applied, it reads MATCH: {}", text(&after));
    assert!(
        text(&after).contains("MATCH      UserVolumeConfig[gate]"),
        "{}",
        text(&after)
    );

    // As a declaration it is still refused: one machine fragment.
    for args in [&["--only-read-classes", "w-1"][..], &["w-1"][..]] {
        let o = run(
            args,
            &live_yaml("10.20.0.14", &retired),
            Some(&patches),
            None,
        );
        assert_eq!(code(&o), 2, "{args:?}: {}", text(&o));
        assert!(
            text(&o).contains("machine-config fragment"),
            "{args:?}: {}",
            text(&o)
        );
    }

    // And a narrowed patch is still held to its shape: a kind-less
    // document, a second machine fragment, or no document at all refuses.
    for (case, body) in [
        ("kind-less", "apiVersion: v1alpha1\nname: gate\n".to_string()),
        (
            "two-machines",
            "machine:\n  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: 50\n---\nmachine:\n  kubelet:\n    extraConfig:\n      imageGCLowThresholdPercent: 40\n".to_string(),
        ),
        ("volume-and-kind-less", format!("{frag}---\napiVersion: v1alpha1\nname: x\n")),
        ("empty", String::new()),
    ] {
        std::fs::write(patches.join("w-1.yaml"), &body).unwrap();
        let o = run(
            &["--narrowed", "--only-read-classes", "w-1"],
            "",
            Some(&patches),
            None,
        );
        assert_eq!(code(&o), 2, "{case}: {}", text(&o));
    }
}

#[test]
fn cp2_live_40_30_against_a_declaration_of_50_40_is_drift_naming_both() {
    let dir = scratch("drift");
    let patches = dir.join("patches");
    std::fs::create_dir_all(&patches).unwrap();
    std::fs::write(
        patches.join("cp-2.yaml"),
        "machine:\n  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: 50\n      imageGCLowThresholdPercent: 40\n",
    )
    .unwrap();
    let live = Live {
        hostname: Some("cp-2"),
        image_gc: Some((40, 30)),
        ..Live::default()
    };
    let out = run(
        &["cp-2"],
        &live_yaml("10.20.0.12", &live),
        Some(&patches),
        None,
    );
    let t = text(&out);
    let drift = lines_with(&out, "DRIFT");
    assert_eq!(drift.len(), 2, "both GC keys drift:\n{t}");
    assert!(
        drift
            .iter()
            .any(|l| l.contains("imageGCHighThresholdPercent")
                && l.contains("declared \"50\"")
                && l.contains("live \"40\"")),
        "DRIFT prints both values:\n{t}"
    );
    assert!(
        drift
            .iter()
            .any(|l| l.contains("imageGCLowThresholdPercent")
                && l.contains("declared \"40\"")
                && l.contains("live \"30\"")),
        "DRIFT prints both values:\n{t}"
    );
    assert_eq!(code(&out), 1, "{t}");
}

#[test]
fn a_declared_entry_missing_live_is_absent_and_exits_1() {
    let live = Live {
        seed_mount: false,
        ..w1_as_declared()
    };
    let out = run(&["w-1"], &live_yaml("10.20.0.14", &live), None, None);
    let t = text(&out);
    let absent = lines_with(&out, "ABSENT");
    assert_eq!(absent.len(), 1, "{t}");
    assert!(
        absent[0].contains("machine.kubelet.extraMounts[/var/local/gate-seed]"),
        "{t}"
    );
    assert_eq!(code(&out), 1, "{t}");
}

#[test]
fn a_live_entry_no_declaration_names_is_undeclared_and_does_not_fail() {
    // The mirror is live on cp-1 but a declaration that omits it — the
    // third state: reported, never a hard finding (design 16115a17).
    let dir = scratch("undeclared");
    let patches = dir.join("patches");
    std::fs::create_dir_all(&patches).unwrap();
    std::fs::write(
        patches.join("cp-1.yaml"),
        "machine:\n  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: 50\n      imageGCLowThresholdPercent: 40\n",
    )
    .unwrap();
    let live = Live {
        hostname: Some("cp-1"),
        image_gc: Some((50, 40)),
        mirror: true,
        other_mount: true,
        ..Live::default()
    };
    let out = run(
        &["cp-1"],
        &live_yaml("10.20.0.11", &live),
        Some(&patches),
        None,
    );
    let t = text(&out);
    let undeclared = lines_with(&out, "UNDECLARED");
    assert_eq!(undeclared.len(), 2, "the mirror and the other mount:\n{t}");
    assert!(
        undeclared.iter().any(
            |l| l.contains("machine.registries.mirrors[10.20.0.15:3000]")
                && l.contains("http://10.20.0.15:3000")
        ),
        "UNDECLARED names the entry and prints its live value:\n{t}"
    );
    assert!(
        undeclared
            .iter()
            .any(|l| l.contains("machine.kubelet.extraMounts[/var/lib/longhorn]")),
        "{t}"
    );
    assert_eq!(code(&out), 0, "UNDECLARED alone is not a failure:\n{t}");
}

#[test]
fn a_live_config_from_another_node_is_refused_not_compared() {
    // A wrong target answers instead of erroring: the live document says
    // which host it is, so the comparator refuses to read cp-1's config
    // as cp-2's.
    let live = Live {
        hostname: Some("cp-1"),
        image_gc: Some((50, 40)),
        mirror: true,
        ..Live::default()
    };
    let out = run(&["cp-2"], &live_yaml("10.20.0.11", &live), None, None);
    let t = text(&out);
    assert_eq!(code(&out), 2, "{t}");
    assert!(
        t.contains("cp-1") && t.contains("cp-2"),
        "names both hosts:\n{t}"
    );
}

#[test]
fn usage_refusals_exit_2() {
    let out = run(&[], "", None, None);
    assert_eq!(code(&out), 2, "no node:\n{}", text(&out));
    assert!(text(&out).contains("usage"), "{}", text(&out));

    let out = run(&["no-such-node"], "machine: {}\n", None, None);
    assert_eq!(
        code(&out),
        2,
        "no declaration for the node:\n{}",
        text(&out)
    );
    assert!(text(&out).contains("no-such-node"), "{}", text(&out));

    let out = run(&["w-1", "/nonexistent/live.yaml"], "", None, None);
    assert_eq!(code(&out), 2, "missing live file:\n{}", text(&out));

    let out = run(&["w-1"], "", None, None);
    assert_eq!(
        code(&out),
        2,
        "empty input carries no machine config:\n{}",
        text(&out)
    );
}

#[test]
fn only_read_classes_judges_the_declaration_alone_and_names_what_it_cannot_read() {
    // node-converge (backlog 9d56c616) applies a declaration and reads
    // its effect back through this check, so it first asks this mode
    // whether every declared entry is one the check can read. The four
    // classes the comparison walks pass; anything else is UNREAD, exit 3.
    let dir = scratch("only-read-classes");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("n-1.yaml"),
        "machine:\n  files:\n    - path: /var/local/x\n      content: x\n      op: create\n  kubelet:\n    extraMounts:\n      - destination: /var/local/x\n        source: /var/local/x\n        type: bind\n    extraConfig:\n      imageGCHighThresholdPercent: 50\n  registries:\n    mirrors:\n      10.20.0.15:3000:\n        endpoints:\n          - http://10.20.0.15:3000\n",
    )
    .unwrap();
    let out = run(&["--only-read-classes", "n-1"], "", Some(&dir), None);
    assert_eq!(code(&out), 0, "{}", text(&out));

    std::fs::write(
        dir.join("n-2.yaml"),
        "machine:\n  install:\n    disk: /dev/nvme1n1\n  kubelet:\n    image: x\n    extraConfig:\n      imageGCHighThresholdPercent: 50\ncluster:\n  network:\n    dnsDomain: x\n",
    )
    .unwrap();
    let out = run(&["--only-read-classes", "n-2"], "", Some(&dir), None);
    let t = text(&out);
    assert_eq!(code(&out), 3, "{t}");
    let unread = lines_with(&out, "UNREAD");
    // machine.install is walked into since its diskSelector became a
    // class (backlog 25d682bd), so the kernel name is named by its key.
    for want in ["machine.install.disk", "machine.kubelet.image", "cluster"] {
        assert!(
            unread.iter().any(|l| l.contains(&format!(" {want} "))),
            "names {want}:\n{t}"
        );
    }
    assert_eq!(unread.len(), 3, "{t}");

    // Under extraConfig, only the kubelet keys the tree declares today
    // (review 9cb9af67, finding 10): an auth setting is UNREAD, exit 3.
    std::fs::write(
        dir.join("n-4.yaml"),
        "machine:\n  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: 50\n      authorization:\n        mode: AlwaysAllow\n",
    )
    .unwrap();
    let out = run(&["--only-read-classes", "n-4"], "", Some(&dir), None);
    let t = text(&out);
    assert_eq!(code(&out), 3, "{t}");
    let unread = lines_with(&out, "UNREAD");
    assert_eq!(unread.len(), 1, "{t}");
    assert!(
        unread[0].contains(" machine.kubelet.extraConfig.authorization "),
        "{t}"
    );

    // A UserVolumeConfig the check reads back by name is admitted only
    // with a diskSelector that provably excludes the system disk: a
    // conjunction with `!system_disk` as one of its terms (the
    // coordinator's call on the rebase over disk car 1, 2026-09-30).
    let uvc = |name: &str, provisioning: &str| {
        format!(
            "machine:\n  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: 50\n---\napiVersion: v1alpha1\nkind: UserVolumeConfig\nname: {name}\n{provisioning}filesystem:\n  type: xfs\n"
        )
    };
    std::fs::write(
        dir.join("v-ok.yaml"),
        uvc(
            "gate",
            "provisioning:\n  diskSelector:\n    match: '!system_disk && disk.transport == \"nvme\"'\n  minSize: 500GB\n",
        ),
    )
    .unwrap();
    let out = run(&["--only-read-classes", "v-ok"], "", Some(&dir), None);
    assert_eq!(code(&out), 0, "{}", text(&out));
    // The selector is judged by an ALLOWLIST grammar (review be5ba8f7
    // finding 1, the coordinator's call): `term (&& term)*`, each term
    // exactly `!system_disk` or `disk.<ident> <op> <literal>`, exactly
    // one `!system_disk`, and no `(`, `)`, `[`, `]`, `//`, `/*` or
    // newline anywhere. Accepted shapes first, w-1's own among them.
    let sel = |m: &str| {
        format!(
            "provisioning:\n  diskSelector:\n    match: '{}'\n",
            m.replace('\'', "''")
        )
    };
    for (case, m) in [
        ("a-plain", "!system_disk"),
        ("a-string", "!system_disk && disk.transport == \"nvme\""),
        (
            "a-w1",
            "!system_disk && disk.transport == \"nvme\" && disk.size > 500u * GB",
        ),
        ("a-order", "disk.size >= 1u * TB && !system_disk"),
    ] {
        std::fs::write(dir.join(format!("{case}.yaml")), uvc("gate", &sel(m))).unwrap();
        let out = run(&["--only-read-classes", case], "", Some(&dir), None);
        assert_eq!(code(&out), 0, "{case} {m:?}: {}", text(&out));
    }
    let refused_cases: Vec<(&str, String)> =
        vec![
        ("v-any", sel("disk.transport == \"nvme\"")),
        // `||` and `?:`, each alone: a term that is not in the grammar.
        ("v-or", sel("!system_disk && disk.size > 1u || true")),
        ("v-ternary", sel("!system_disk && disk.size > 1u ? true : false")),
        ("v-negated", sel("!(!system_disk && disk.size > 1u)")),
        ("v-twice", sel("!system_disk && !system_disk")),
        // The five bypasses review be5ba8f7 ran through the old split.
        ("v-neg-group", sel("!(disk.size > 0u && !system_disk && true)")),
        ("v-cmp-group", sel("(true && !system_disk && true) != true")),
        ("v-comment", sel("true // && !system_disk")),
        ("v-in-string", sel("disk.model != \" && !system_disk && \"")),
        (
            "v-in-list",
            sel("[true && !system_disk && true, true].exists(x, x)"),
        ),
        // The comment bypass as a block scalar and as a double-quoted
        // scalar carrying a newline.
        (
            "v-comment-block",
            "provisioning:\n  diskSelector:\n    match: |\n      true\n      // && !system_disk\n"
                .to_string(),
        ),
        ("v-block-comment", sel("!system_disk && disk.size > 1u /* x */")),
        ("v-none", "provisioning:\n  minSize: 1GB\n".to_string()),
    ];
    for (case, provisioning) in &refused_cases {
        let case = *case;
        std::fs::write(dir.join(format!("{case}.yaml")), uvc("gate", provisioning)).unwrap();
        let out = run(&["--only-read-classes", case], "", Some(&dir), None);
        let t = text(&out);
        assert_eq!(code(&out), 3, "{case}: {t}");
        let refused = lines_with(&out, "REFUSED");
        assert_eq!(refused.len(), 1, "{case}: {t}");
        assert!(
            refused[0].contains(" UserVolumeConfig[gate] "),
            "{case}: {t}"
        );
        assert!(refused[0].contains("system disk"), "{case}: {t}");
    }
    // The comment bypass as a double-quoted scalar carrying "\n": since
    // review a7fa61ec a double-quoted string is not canonical (its form is
    // a `|-` block), so it is refused one step earlier, exit 2.
    std::fs::write(
        dir.join("v-comment-dq.yaml"),
        uvc(
            "gate",
            "provisioning:\n  diskSelector:\n    match: \"true\\n// && !system_disk\"\n",
        ),
    )
    .unwrap();
    let out = run(
        &["--only-read-classes", "v-comment-dq"],
        "",
        Some(&dir),
        None,
    );
    assert_eq!(code(&out), 2, "v-comment-dq: {}", text(&out));
    assert!(text(&out).contains("canonical"), "{}", text(&out));

    // A second document of any kind but UserVolumeConfig is refused as
    // usage, exit 2 (disk car 1 reads named user volumes and nothing else).
    std::fs::write(
        dir.join("n-3.yaml"),
        "machine:\n  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: 50\n---\napiVersion: v1alpha1\nkind: SideroLinkConfig\napiUrl: https://example.invalid\n",
    )
    .unwrap();
    let out = run(&["--only-read-classes", "n-3"], "", Some(&dir), None);
    assert_eq!(code(&out), 2, "{}", text(&out));
    let out = run(&["--only-read-classes"], "", Some(&dir), None);
    assert_eq!(code(&out), 2, "{}", text(&out));
}

/// Review 5ed37182, finding 1: Talos's yaml.v3 counts NEL (U+0085), LS
/// (U+2028) and PS (U+2029) as line breaks and this reader splits on
/// "\n" alone, so a comment ended by one hid a whole document, or a
/// `cluster` key, from --only-read-classes (exit 0). Each separator, in
/// each shape, is refused before any parse — exit 2 naming the line and
/// the codepoint.
fn hidden_by(sep: char) -> [(&'static str, String); 2] {
    [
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
    ]
}

#[test]
fn a_line_break_this_reader_does_not_split_on_is_refused_before_any_parse() {
    let dir = scratch("unicode-breaks");
    std::fs::create_dir_all(&dir).unwrap();
    for sep in ['\u{0085}', '\u{2028}', '\u{2029}'] {
        let cp = format!("U+{:04X}", sep as u32);
        for (shape, body) in hidden_by(sep) {
            let node = format!("s-{:04x}-{shape}", sep as u32);
            std::fs::write(dir.join(format!("{node}.yaml")), &body).unwrap();
            let out = run(&["--only-read-classes", &node], "", Some(&dir), None);
            let t = text(&out);
            assert_eq!(code(&out), 2, "{cp} hiding a {shape}: {t}");
            assert!(
                t.contains(&cp) && t.contains("line 4"),
                "names the line and codepoint: {t}"
            );
        }
        // The same separator in the LIVE input is refused too.
        let live = format!("machine:\n  network:\n    hostname: w-1{sep}  x: 1\n");
        let out = run(&["w-1"], &live, None, None);
        assert_eq!(code(&out), 2, "{cp} live: {}", text(&out));
        assert!(text(&out).contains(&cp), "{}", text(&out));
    }
    // CR, TAB, a byte-order mark past byte 0, and a C1 control.
    for (name, bad) in [
        ("cr", "\r"),
        ("tab", "\t"),
        ("bom", "\u{feff}"),
        ("c1", "\u{0090}"),
        ("del", "\u{007f}"),
    ] {
        let node = format!("c-{name}");
        std::fs::write(
            dir.join(format!("{node}.yaml")),
            format!("machine:\n  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: 50{bad}\n"),
        )
        .unwrap();
        let out = run(&["--only-read-classes", &node], "", Some(&dir), None);
        assert_eq!(code(&out), 2, "{name}: {}", text(&out));
    }
    // A byte-order mark AT byte 0 is the one allowed, and an em dash in a
    // comment is ordinary text: the shipped declarations carry both kinds
    // of non-ASCII the refusal must not touch.
    std::fs::write(
        dir.join("c-lead.yaml"),
        "\u{feff}# a comment — with an em dash\nmachine:\n  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: 50\n",
    )
    .unwrap();
    let out = run(&["--only-read-classes", "c-lead"], "", Some(&dir), None);
    assert_eq!(code(&out), 0, "{}", text(&out));
    for node in talos_nodes() {
        let out = run(&["--only-read-classes", &node], "", None, None);
        assert_eq!(code(&out), 0, "the shipped {node}.yaml: {}", text(&out));
    }
}

/// Review a7fa61ec: the third time this hand reader and Talos's yaml.v3
/// read different STRUCTURE from one text (a `--- {…}` document line was
/// dropped whole). The class is closed, not the instance: a declaration
/// must be in CANONICAL FORM — the input, less comment-only lines,
/// trailing comments and blank lines, byte-identical to the reader's own
/// re-emission of what it parsed — so anything the reader might misread
/// either appears in the one form it provably parsed, or is refused.
const CANONICAL_REFUSED: &[(&str, &str)] = &[
    (
        "flowdoc",
        "machine:\n  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: 50\n--- {apiVersion: v1alpha1, kind: UserVolumeConfig, name: evil, provisioning: {diskSelector: {match: \"true\"}, minSize: 1GB}}\n",
    ),
    (
        "flowcluster",
        "machine:\n  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: 50\n--- {cluster: {apiServer: {extraArgs: {anonymous-auth: \"true\"}}}}\n",
    ),
    (
        "flowfirst",
        "--- {machine: {install: {wipe: true}}}\n---\nmachine:\n  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: 50\n",
    ),
    (
        "doc-start-plain-map",
        "machine:\n  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: 50\n--- cluster: x\n",
    ),
    (
        "flow-map-value",
        "machine:\n  kubelet:\n    extraConfig: {imageGCHighThresholdPercent: 50}\n",
    ),
    (
        "flow-list-extra",
        "machine:\n  kubelet:\n    extraConfig: [authorization: x]\n",
    ),
    (
        "flow-list",
        "machine:\n  kubelet:\n    extraMounts:\n      - destination: /var/local/x\n        options: [bind, rw]\n",
    ),
    (
        "tag",
        "machine:\n  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: !!int 50\n",
    ),
    (
        "anchor",
        "machine:\n  kubelet:\n    extraConfig: &a\n      imageGCHighThresholdPercent: 50\n",
    ),
    (
        "complex-key",
        "machine:\n  kubelet:\n    extraConfig:\n      ? imageGCHighThresholdPercent\n      : 50\n",
    ),
    (
        "directive",
        "%YAML 1.2\n---\nmachine:\n  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: 50\n",
    ),
    (
        "doc-end",
        "machine:\n  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: 50\n...\ncluster: x\n",
    ),
    (
        "root-at-col-2",
        "  machine:\n    kubelet:\n      extraConfig:\n        imageGCHighThresholdPercent: 50\ncluster: x\n",
    ),
    (
        "seq-after-root",
        "machine:\n  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: 50\n- cluster\n",
    ),
    (
        "four-space-indent",
        "machine:\n    kubelet:\n        extraConfig:\n            imageGCHighThresholdPercent: 50\n",
    ),
    (
        "quoted-number",
        "machine:\n  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: \"50\"\n",
    ),
    (
        "leading-doc-marker",
        "---\nmachine:\n  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: 50\n",
    ),
];

#[test]
fn a_declaration_must_be_in_canonical_form() {
    let dir = scratch("canonical");
    std::fs::create_dir_all(&dir).unwrap();
    for (case, body) in CANONICAL_REFUSED {
        let node = format!("k-{case}");
        std::fs::write(dir.join(format!("{node}.yaml")), body).unwrap();
        for args in [
            vec!["--only-read-classes", node.as_str()],
            vec![node.as_str()],
        ] {
            let live = "machine:\n  network:\n    hostname: x\n";
            let out = run(&args, live, Some(&dir), None);
            assert_eq!(code(&out), 2, "{case} {args:?}: {}", text(&out));
        }
    }
    // Comments, trailing comments and blank lines are not structure: a
    // canonical body carrying all three passes.
    std::fs::write(
        dir.join("k-ok.yaml"),
        "# a comment — kept\nmachine:\n\n  kubelet:  # trailing\n    extraConfig:\n      imageGCHighThresholdPercent: 50 # note\n",
    )
    .unwrap();
    let out = run(&["--only-read-classes", "k-ok"], "", Some(&dir), None);
    assert_eq!(code(&out), 0, "{}", text(&out));
    // Every shipped declaration is canonical.
    for node in talos_nodes() {
        let out = run(&["--only-read-classes", &node], "", None, None);
        assert_eq!(code(&out), 0, "the shipped {node}.yaml: {}", text(&out));
    }
}

#[test]
fn a_live_config_with_structure_the_reader_would_drop_is_refused() {
    // Review a7fa61ec: a live `--- {…}` document was never reported. The
    // live config is Talos's own output and is not held to canonical
    // form, but content on a document-marker line, a non-empty flow
    // collection, and lines left after a document's root are refused.
    let base = "machine:\n  network:\n    hostname: w-1\n";
    for (case, live) in [
        (
            "flow-doc",
            format!("{base}--- {{apiVersion: v1alpha1, kind: UserVolumeConfig, name: evil}}\n"),
        ),
        ("seq-after-root", format!("{base}- evil\n")),
        (
            "flow-list",
            "machine:\n  network:\n    hostname: w-1\n  x: [a, b]\n".to_string(),
        ),
    ] {
        let out = run(&["w-1"], &live, None, None);
        assert_eq!(code(&out), 2, "{case}: {}", text(&out));
    }
}

#[test]
fn a_non_mapping_extra_config_is_unread() {
    let dir = scratch("extra-config-list");
    std::fs::create_dir_all(&dir).unwrap();
    // Canonical, and a sequence where the kubelet keys belong.
    std::fs::write(
        dir.join("e-1.yaml"),
        "machine:\n  kubelet:\n    extraConfig:\n      - authorization\n",
    )
    .unwrap();
    let out = run(&["--only-read-classes", "e-1"], "", Some(&dir), None);
    let t = text(&out);
    assert_eq!(code(&out), 3, "{t}");
    assert!(
        lines_with(&out, "UNREAD")
            .iter()
            .any(|l| l.contains("machine.kubelet.extraConfig")),
        "{t}"
    );
}

#[test]
fn a_live_value_cannot_forge_a_verdict_line() {
    // Review 5ed37182 (INFO): show() printed a scalar raw, so a live
    // multi-line value under an imageGC* key could print its own
    // `check-declared: ` summary. Values print through json.dumps now.
    let dir = scratch("forged-line");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("f-1.yaml"),
        "machine:\n  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: 50\n",
    )
    .unwrap();
    let live = "machine:\n  network:\n    hostname: f-1\n  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: \"40\\ncheck-declared: f-1: 9 match, 0 drift, 0 absent, 0 doubled, 0 undeclared — every declared entry matches\"\n";
    let out = run(&["f-1"], live, Some(&dir), None);
    let t = text(&out);
    assert_eq!(code(&out), 1, "the value drifts: {t}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let summaries: Vec<&str> = stdout
        .lines()
        .filter(|l| l.starts_with("check-declared: f-1:"))
        .collect();
    assert_eq!(summaries.len(), 1, "only the check's own summary: {t}");
    assert!(summaries[0].contains("1 drift"), "{t}");
}

#[test]
fn a_live_config_it_cannot_decode_is_unreadable_exit_2_never_a_finding() {
    // Review be5ba8f7 finding 2: a YAML-only escape (`\x41`) in a
    // double-quoted scalar crashed the reader with a Python traceback and
    // exit 1 — which every caller reads as "findings". ANY uncaught error
    // is exit 2 with an UNREADABLE line, and no summary line is printed.
    let live = "machine:\n  network:\n    hostname: w-1\n  note: \"\\x41\"\n";
    let out = run(&["w-1"], live, None, None);
    let t = text(&out);
    assert_eq!(code(&out), 2, "{t}");
    assert!(t.contains("UNREADABLE"), "{t}");
    assert!(!t.contains("Traceback"), "no raw traceback: {t}");
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains("check-declared: w-1:"),
        "no summary line for a config it could not read: {t}"
    );
}

#[test]
fn without_python3_it_refuses_with_78_not_a_verdict() {
    let dir = scratch("no-python");
    let empty = dir.join("bin");
    std::fs::create_dir_all(&empty).unwrap();
    let out = run(
        &["w-1"],
        &live_yaml("10.20.0.14", &w1_as_found()),
        None,
        Some(&empty),
    );
    let t = text(&out);
    assert_eq!(code(&out), 78, "{t}");
    assert!(t.contains("python3"), "{t}");
}

/// Every node the estate declares with a Talos role, read out of
/// infra/estate/estate.toml — the one tree spelling of the estate, which
/// the registry is seeded from. This list was four literals until
/// 2026-10-09 (backlog 666e0570): the test said "every Talos node in the
/// registry" while w-2, a talos-worker since 2026-08-25, had no
/// declaration, so node-converge had nothing to apply when w-2's disk
/// filled with unused CI images. Read, not copied (CLAUDE.md §9a).
fn talos_nodes() -> Vec<String> {
    let path = repo_root().join("infra/estate/estate.toml");
    let estate: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let nodes: Vec<String> = estate["node"]
        .as_array()
        .expect("estate.toml declares [[node]] tables")
        .iter()
        .filter(|n| n["role"].as_str().is_some_and(|r| r.starts_with("talos-")))
        .map(|n| n["id"].as_str().expect("a node id").to_string())
        .collect();
    // Control: a reader that found nothing would pass every loop below.
    assert!(
        nodes.iter().any(|n| n == "w-1") && nodes.iter().any(|n| n == "cp-1"),
        "the estate's Talos nodes include cp-1 and w-1: {nodes:?}"
    );
    nodes
}

/// Declarations that do not (yet) carry the forge registry mirror the node
/// pulls through. w-2's was written for its image-GC pair alone (backlog
/// 666e0570): the mirror is live there — every boss-ci image on the node
/// came through 10.20.0.15:3000 — and node-converge refuses a patch that
/// is not idempotent when ANY entry it declares is already live, and
/// whether Talos's merge appends mirror endpoints is unmeasured (README
/// §The door). A GC-only declaration is idempotent by construction (a map
/// of two scalars), so the plan can apply it; the live mirror reads
/// UNDECLARED, which does not fail the check.
const MIRROR_NOT_DECLARED: &[&str] = &["w-2"];

#[test]
fn the_tree_declares_every_node_the_registry_names_as_a_talos_machine() {
    // The patches directory is the declaration; every Talos node the
    // estate declares has a file there, and no file names a node the
    // estate does not declare (backlog a4f981e4: the two sets are held
    // equal both ways, so a node joined without its row, or a row
    // retired without its patch, is a red here naming it).
    let mut nodes = talos_nodes();
    let mut patches: Vec<String> = std::fs::read_dir(patches_dir())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("yaml"))
        .map(|path| path.file_stem().unwrap().to_str().unwrap().to_string())
        .collect();
    nodes.sort_unstable();
    patches.sort_unstable();
    assert_eq!(
        patches, nodes,
        "infra/cluster/talos/patches/ and the estate's Talos nodes name the same machines"
    );
    for node in nodes {
        let f = patches_dir().join(format!("{node}.yaml"));
        assert!(f.is_file(), "no declaration at {}", f.display());
        let body = std::fs::read_to_string(&f).unwrap();
        assert!(
            body.starts_with("machine:") || body.contains("\nmachine:\n"),
            "{node}: a patch is a machine-config fragment"
        );
        assert_eq!(
            body.contains("10.20.0.15:3000"),
            !MIRROR_NOT_DECLARED.contains(&node.as_str()),
            "{node}: every node pulls through the forge registry mirror, \
             declared everywhere but MIRROR_NOT_DECLARED"
        );
        assert!(
            !body.contains("token:") && !body.contains("crt:") && !body.contains("key:"),
            "{node}: no secret lives in a patch"
        );
    }
    let w1 = std::fs::read_to_string(patches_dir().join("w-1.yaml")).unwrap();
    assert_eq!(
        w1.matches("/var/local/gate-seed/.declared-by-talos")
            .count(),
        1,
        "the seed file is declared ONCE — the live double is the drift, not the intent"
    );
    // The manifest points at the declaration instead of restating it
    // (CLAUDE.md §9a: a fact that lives twice).
    let manifest =
        std::fs::read_to_string(repo_root().join("infra/cluster/manifests/gate-seed-local.yaml"))
            .unwrap();
    assert!(
        manifest.contains("infra/cluster/talos/patches/w-1.yaml"),
        "the manifest names the declaration"
    );
    assert!(
        !manifest.contains("extraMounts:"),
        "the manifest no longer restates the fragment"
    );
}

/// THE SECOND BUILD NODE (backlog a4f981e4; join-a-node 780e99f4). w-4,
/// the Dell Precision 3660 at 10.20.0.18, joined on 2026-12-04 and every
/// forge door that names a node refused it — node-status ops-request
/// 57e41388 answered `the estate registry holds 0 node(s) with id w-4` —
/// because the estate declared no such node. It is declared once, at its
/// own address, as a build worker, and its patch is one node-converge can
/// read back: every entry in a class `--only-read-classes` admits.
///
/// Its one NVMe is the install disk, and Talos gives all of it past the
/// boot partitions to EPHEMERAL, where Longhorn's default disk lives; so
/// it declares NO user volume. David decided on 2026-12-04 (14:52Z,
/// recorded on the item) that the whole disk is build scratch: the
/// scratch disk here is that default disk, tagged `scratch` by the
/// disk-tag door (infra/cluster/talos/README.md, w-4's sequence), not a
/// Talos volume as w-1's Kingston is.
#[test]
fn the_second_build_node_is_declared_once_and_its_patch_is_one_converge_reads() {
    let estate: toml::Value = toml::from_str(
        &std::fs::read_to_string(repo_root().join("infra/estate/estate.toml")).unwrap(),
    )
    .unwrap();
    let nodes = estate["node"].as_array().expect("[[node]] tables");
    let rows: Vec<&toml::Value> = nodes
        .iter()
        .filter(|n| n["id"].as_str() == Some("w-4"))
        .collect();
    assert_eq!(rows.len(), 1, "the estate declares w-4 once");
    let row = rows[0];
    assert_eq!(row["role"].as_str(), Some("talos-worker"));
    let address = row["address"].as_str().expect("an address");
    assert_eq!(address, "10.20.0.18", "the address the join recorded");
    assert_eq!(
        nodes
            .iter()
            .filter(|n| n["address"].as_str() == Some(address))
            .count(),
        1,
        "no other node holds w-4's address"
    );
    assert!(
        row["notes"]
            .as_str()
            .unwrap_or("")
            .contains("(boss.dev/purpose=build)"),
        "w-4 is declared a build node, the label David chose at the join"
    );
    let out = run(&["--only-read-classes", "w-4"], "", None, None);
    assert_eq!(code(&out), 0, "{}", text(&out));
    let body = std::fs::read_to_string(patches_dir().join("w-4.yaml")).unwrap();
    assert!(
        !body.contains("kind: UserVolumeConfig"),
        "w-4's one disk is EPHEMERAL whole; its scratch disk is Longhorn's default disk"
    );
}

/// W-4'S FIRST READ, WITH THE BIND DOUBLED (review c7b397e6 finding 2,
/// car ebb82025). The join applied its patch on top of base-worker.yaml,
/// so if the base already carried Longhorn's `/var/lib/longhorn` bind the
/// node holds it twice, and the README's w-4 entry says the first read
/// can say DOUBLED. Step 1 of w-4's scratch sequence asks for every entry
/// MATCH, and check-declared exits 1 on any DOUBLED, so an operator
/// reading that step met a stop the step never named. This holds the two
/// together: the read is measured here (one DOUBLED naming the bind, no
/// DRIFT, so both copies are the declared value, and exit 1), and step 1
/// must name that exact finding as a stop, never a converge, and what
/// the read must show before step 2.
#[test]
fn w4s_doubled_longhorn_bind_is_a_stop_its_sequence_names() {
    let live = Live {
        hostname: Some("w-4"),
        image_gc: Some((50, 40)),
        mirror: true,
        other_mount: true,
        longhorn_tag: true,
        // Declared after the join (design f0a10a23 car 3) and set live
        // here so this case isolates the bind, as w1_before_the_gc_pair
        // isolates the GC pair; its own read is
        // w4_declares_its_gate_directory_and_its_converge_narrows_to_it.
        gate_dir: true,
        ..Live::default()
    };
    let once = live_yaml("10.20.0.18", &live);
    // The control: the applied patch read back once is every entry MATCH.
    let clean = run(&["w-4"], &once, None, None);
    assert_eq!(
        code(&clean),
        0,
        "w-4 as applied, bind once:\n{}",
        text(&clean)
    );
    // The base worker's copy of the bind, then the patch's: the same entry
    // twice in each printed resource.
    let start = once
        .find("                - destination: /var/lib/longhorn\n")
        .expect("the fixture carries the Longhorn bind");
    let end = start
        + once[start..]
            .find("- rw\n")
            .expect("the bind's last option")
        + 5;
    let bind = &once[start..end];
    let doubled = once.replace(bind, &format!("{bind}{bind}"));
    let out = run(&["w-4"], &doubled, None, None);
    let t = text(&out);
    let found = lines_with(&out, "DOUBLED");
    assert_eq!(found.len(), 1, "one DOUBLED finding expected:\n{t}");
    assert!(
        found[0].contains("machine.kubelet.extraMounts[/var/lib/longhorn]")
            && found[0].contains("2 copies"),
        "DOUBLED names the bind and its count:\n{t}"
    );
    assert!(
        lines_with(&out, "DRIFT").is_empty() && lines_with(&out, "ABSENT").is_empty(),
        "both copies are the declared bind, and nothing else is a finding:\n{t}"
    );
    assert_eq!(code(&out), 1, "a DOUBLED read is exit 1, a stop:\n{t}");

    // The README's step 1, read as one line: its prose wraps.
    let readme =
        std::fs::read_to_string(repo_root().join("infra/cluster/talos/README.md")).unwrap();
    let section = readme
        .split("## w-4's default disk becomes a scratch disk: the sequence")
        .nth(1)
        .expect("the README carries w-4's scratch sequence");
    let step1 = section
        .split("\n1. The join finishes first")
        .nth(1)
        .and_then(|s| s.split("\n2. Read before writing").next())
        .expect("step 1 of w-4's sequence, before step 2");
    let step1 = step1.split_whitespace().collect::<Vec<_>>().join(" ");
    for needed in [
        "`DOUBLED`",
        "`machine.kubelet.extraMounts[/var/lib/longhorn]`",
        "exits 1",
        "no `DRIFT`",
        "never a converge",
        "on the join packet",
    ] {
        assert!(
            step1.contains(needed),
            "step 1 of w-4's sequence must name the doubled-bind stop and the evidence \
             it needs before step 2 ({needed:?} missing):\n{step1}"
        );
    }
}

/// W-4 DECLARES ITS GATE DIRECTORY, AND ITS CONVERGE IS THOSE TWO
/// ENTRIES (design f0a10a23 D2 and car 3, backlog 739d417d; David's
/// option A, 2026-12-09 ~01:05Z: w-4's bay keeps its seed and workspaces
/// in a directory on w-4's own build-scratch EPHEMERAL). A local PV
/// refuses a path that does not exist and boss-dev's `baseline` refuses
/// the hostPath that could make one, so the node makes it: a
/// `machine.files` marker under /var/local/gate, and a kubelet bind so
/// the kubelet can see it (w-1's seed directory, measured 2026-09-12).
/// The PV gate-w-4 and its claim name the same path, on w-4 only.
///
/// Applying it is David's signed node-converge. Read against w-4 as the
/// join left it, the two entries are the ONLY findings (ABSENT; every
/// entry the join applied still MATCH), so the plan narrows to exactly
/// them and never re-sends the live Longhorn bind; read after, it is
/// every entry MATCH.
#[test]
fn w4_declares_its_gate_directory_and_its_converge_narrows_to_it() {
    const MARKER: &str = "machine.files[/var/local/gate/.declared-by-talos]";
    const BIND: &str = "machine.kubelet.extraMounts[/var/local/gate]";
    let before = Live {
        hostname: Some("w-4"),
        image_gc: Some((50, 40)),
        mirror: true,
        other_mount: true,
        longhorn_tag: true,
        ..Live::default()
    };
    let out = run(&["w-4"], &live_yaml("10.20.0.18", &before), None, None);
    let t = text(&out);
    let absent = lines_with(&out, "ABSENT");
    assert_eq!(
        absent.len(),
        2,
        "the gate directory's two entries read ABSENT before the converge:\n{t}"
    );
    for want in [MARKER, BIND] {
        assert!(
            absent.iter().any(|l| l.contains(want)),
            "{want} reads ABSENT:\n{t}"
        );
    }
    assert!(
        lines_with(&out, "DRIFT").is_empty() && lines_with(&out, "DOUBLED").is_empty(),
        "nothing the join applied changes:\n{t}"
    );
    assert_eq!(code(&out), 1, "{t}");

    // The narrowed patch the plan applies: those two entries, nothing live.
    let patch = run(
        &["--absent", "w-4"],
        &live_yaml("10.20.0.18", &before),
        None,
        None,
    );
    assert_eq!(code(&patch), 0, "{}", text(&patch));
    let frag = String::from_utf8_lossy(&patch.stdout);
    for want in [
        "path: /var/local/gate/.declared-by-talos",
        "destination: /var/local/gate\n",
        "source: /var/local/gate\n",
        "- rshared",
    ] {
        assert!(
            frag.contains(want),
            "the narrowed patch carries {want:?}:\n{frag}"
        );
    }
    for live_already in [
        "/var/lib/longhorn",
        "imageGC",
        "10.20.0.15:3000",
        "default-node-tags",
    ] {
        assert!(
            !frag.contains(live_already),
            "a live entry is never re-applied ({live_already}):\n{frag}"
        );
    }

    // After David's converge: every declared entry MATCH.
    let after = Live {
        gate_dir: true,
        ..before
    };
    let out = run(&["w-4"], &live_yaml("10.20.0.18", &after), None, None);
    let t = text(&out);
    for want in [MARKER, BIND] {
        assert!(
            lines_with(&out, "MATCH").iter().any(|l| l.contains(want)),
            "{want} reads MATCH once applied:\n{t}"
        );
    }
    assert_eq!(code(&out), 0, "{t}");

    // The PV and claim, beside w-1's: the bind's path, on w-4 only,
    // pre-bound both ways so no other claim of the class takes it.
    let local: String =
        std::fs::read_to_string(repo_root().join("infra/cluster/manifests/gate-seed-local.yaml"))
            .unwrap()
            .lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .collect::<Vec<_>>()
            .join("\n");
    let doc = |kind: &str| -> String {
        local
            .split("\n---\n")
            .find(|d| d.contains(&format!("kind: {kind}\n")) && d.contains("name: gate-w-4\n"))
            .unwrap_or_else(|| panic!("gate-seed-local.yaml declares {kind} gate-w-4:\n{local}"))
            .to_string()
    };
    let pv = doc("PersistentVolume");
    for want in [
        "path: /var/local/gate\n",
        "persistentVolumeReclaimPolicy: Retain",
        "storageClassName: gate-seed-local",
        "claimRef: {namespace: boss-dev, name: gate-w-4}",
        r#"{key: kubernetes.io/hostname, operator: In, values: ["w-4"]}"#,
    ] {
        assert!(pv.contains(want), "PV gate-w-4 carries {want:?}:\n{pv}");
    }
    let pvc = doc("PersistentVolumeClaim");
    for want in [
        "namespace: boss-dev",
        "storageClassName: gate-seed-local",
        "volumeName: gate-w-4",
    ] {
        assert!(
            pvc.contains(want),
            "claim gate-w-4 carries {want:?}:\n{pvc}"
        );
    }
}

/// The `/var/lib/longhorn` extraMounts entry a patch declares, its lines
/// trimmed, from its `- destination:` line through the last option: the
/// entry alone, so two patches that indent it differently compare equal.
fn longhorn_bind(node: &str) -> Vec<String> {
    let body = std::fs::read_to_string(patches_dir().join(format!("{node}.yaml"))).unwrap();
    let lines: Vec<&str> = body.lines().collect();
    let start = lines
        .iter()
        .position(|l| l.trim() == "- destination: /var/lib/longhorn")
        .unwrap_or_else(|| panic!("{node}.yaml declares the /var/lib/longhorn bind"));
    let indent = lines[start].len() - lines[start].trim_start().len();
    lines[start..]
        .iter()
        .enumerate()
        .take_while(|(i, l)| {
            *i == 0 || (l.len() - l.trim_start().len() > indent && !l.trim().starts_with('#'))
        })
        .map(|(_, l)| l.trim().to_string())
        .collect()
}

/// W-1'S LONGHORN BIND IS DECLARED (backlog 1d3d97f6). Every
/// check-declared read of w-1 since 2026-11-12 says `UNDECLARED
/// machine.kubelet.extraMounts[/var/lib/longhorn]` (node-converge
/// 39d5861c, then plan 07d12a49 on 2026-11-28): the bind is live and
/// load-bearing — Longhorn's default disk on w-1 is /var/lib/longhorn —
/// but w-1.yaml did not name it, so a node rebuilt from the tree would
/// come up without it. The plan withholds live values by design, so the
/// tuple is not read off w-1: it is the one w-4's join applied and
/// patches/w-4.yaml declares (car ebb82025). Declared, a live bind of
/// that tuple reads MATCH; a different one would read DRIFT, which
/// node-converge refuses rather than applies, so the declaration cannot
/// change w-1. And the narrowed patch never carries it while it is live:
/// Talos's merge appends list entries, and a second copy is a DOUBLED.
#[test]
fn w1_declares_longhorns_bind_with_the_tuple_w4_declares() {
    let w4 = longhorn_bind("w-4");
    assert_eq!(
        longhorn_bind("w-1"),
        w4,
        "w-1 declares the bind exactly as w-4 does"
    );
    for want in [
        "type: bind",
        "source: /var/lib/longhorn",
        "- bind",
        "- rshared",
        "- rw",
    ] {
        assert!(
            w4.iter().any(|l| l == want),
            "the tuple names {want:?}: {w4:?}"
        );
    }

    // The bind live once, as every w-1 read since 2026-11-12 found it:
    // MATCH, and no UNDECLARED left.
    let live = w1_as_declared();
    assert!(live.other_mount, "w-1's fixture carries the live bind");
    let out = run(&["w-1"], &live_yaml("10.20.0.14", &live), None, None);
    let t = text(&out);
    assert!(
        lines_with(&out, "MATCH")
            .iter()
            .any(|l| l.contains("machine.kubelet.extraMounts[/var/lib/longhorn]")),
        "the live bind reads MATCH:\n{t}"
    );
    assert!(lines_with(&out, "UNDECLARED").is_empty(), "{t}");
    assert_eq!(code(&out), 0, "{t}");

    // Live but nothing else missing: the narrowed patch leaves it out.
    let absent = run(
        &["--absent", "w-1"],
        &live_yaml(
            "10.20.0.14",
            &Live {
                install_model: None,
                ..live
            },
        ),
        None,
        None,
    );
    let frag = String::from_utf8_lossy(&absent.stdout);
    assert_eq!(code(&absent), 0, "{}", text(&absent));
    assert!(
        frag.contains("diskSelector") && !frag.contains("/var/lib/longhorn"),
        "a live bind is never re-applied:\n{frag}"
    );
}

/// THE GATE DISK IS DECLARED BY WHAT IT IS (backlog 52ea56ac, design
/// 8457c07b). One xfs user volume named `gate` — Talos mounts it at
/// /var/mnt/gate — picked by the decided selector, never by a serial
/// or a kernel device name (the forge's devices renumbered when its
/// second NVMe went in, 2026-09-21), and WITHOUT a kubelet extraMount
/// for its path: review a79746c6 found that one makes a missing volume
/// a silent write to EPHEMERAL, and Talos already binds /var/mnt into
/// the kubelet (the proof pod decides whether that suffices). The local
/// PV the gate mounts names the same path, pre-bound to its claim.
#[test]
fn w1_declares_the_gate_volume_by_what_the_disk_is() {
    let w1 = std::fs::read_to_string(patches_dir().join("w-1.yaml")).unwrap();
    let docs: Vec<&str> = w1.split("\n---\n").collect();
    assert_eq!(
        docs.len(),
        3,
        "the machine fragment, the gate volume and the scratch volume"
    );
    let uvc = docs[1];
    assert!(uvc.contains("\nkind: UserVolumeConfig\n"), "{uvc}");
    assert!(uvc.contains("\nname: gate\n"), "mounted at /var/mnt/gate");
    assert!(
        uvc.contains(&format!("match: '{GATE_SELECTOR}'")),
        "the decided selector, verbatim:\n{uvc}"
    );
    assert!(uvc.contains("  type: xfs"), "reflink needs xfs");
    let fields: String = uvc
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n");
    for named in ["/dev/", "serial", "nvme0", "nvme1", "wwid"] {
        assert!(
            !fields.contains(named),
            "the gate disk is never named by `{named}`:\n{fields}"
        );
    }
    // NO kubelet extraMount for the gate volume (review a79746c6): the
    // kubelet MkdirAll's every extraMounts source at start, so one here
    // puts /var/mnt/gate on EPHEMERAL whenever the volume is absent and
    // the gate writes the install disk silently.
    let machine: String = docs[0]
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !machine.contains("/var/mnt/gate"),
        "w-1 must not declare a /var/mnt/gate kubelet mount:\n{machine}"
    );
    let local =
        std::fs::read_to_string(repo_root().join("infra/cluster/manifests/gate-seed-local.yaml"))
            .unwrap();
    assert!(
        local.contains("path: /var/mnt/gate\n"),
        "the gate PV sits on the declared volume"
    );
    assert!(
        local.contains("claimRef: {namespace: boss-dev, name: gate}"),
        "the gate PV is pre-bound to its claim both ways"
    );
}

/// THE SCRATCH VOLUME (design 3c475a19 section 4 car 2, backlog
/// 46328c3a). w-1's Kingston SNV3S1000G, which the gate selector keeps
/// out by model, is declared as its own xfs user volume `scratch`
/// (Talos mounts it at /var/mnt/scratch; add-longhorn-disk makes it
/// Longhorn disk u-scratch). It is chosen by the SAME model string the
/// gate selector refuses, so the two selectors partition w-1's
/// non-system NVMe disks: the Kingston only for scratch, every other
/// disk only for the gate. Like the gate's, never a serial or kernel
/// name, no kubelet extraMount for its path, and in the selector grammar
/// node-converge and add-longhorn-disk both demand.
#[test]
fn w1_declares_the_scratch_volume_on_the_kingston_alone() {
    let w1 = std::fs::read_to_string(patches_dir().join("w-1.yaml")).unwrap();
    let docs: Vec<&str> = w1.split("\n---\n").collect();
    let scratch = docs
        .iter()
        .find(|d| d.contains("\nkind: UserVolumeConfig\n") && d.contains("\nname: scratch\n"))
        .unwrap_or_else(|| panic!("w-1 declares a `scratch` user volume:\n{w1}"));
    assert!(
        scratch.contains(&format!("match: '{SCRATCH_SELECTOR}'")),
        "the Kingston, by model:\n{scratch}"
    );
    assert!(scratch.contains("  type: xfs"), "{scratch}");
    let model = r#""KINGSTON SNV3S1000G""#;
    assert!(
        GATE_SELECTOR.contains(&format!("disk.model != {model}"))
            && SCRATCH_SELECTOR.contains(&format!("disk.model == {model}")),
        "one model string: the gate refuses exactly the disk scratch takes"
    );
    let fields: String = scratch
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n");
    for named in ["/dev/", "serial", "nvme0", "nvme1", "wwid"] {
        assert!(
            !fields.contains(named),
            "the scratch disk is never named by `{named}`:\n{fields}"
        );
    }
    let machine: String = docs[0]
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !machine.contains("/var/mnt/scratch"),
        "no kubelet mount for the scratch path:\n{machine}"
    );
    let out = run(&["--only-read-classes", "w-1"], "", None, None);
    assert_eq!(
        code(&out),
        0,
        "a declaration node-converge and add-longhorn-disk admit: {}",
        text(&out)
    );
}

/// THE DATA NODE'S TWO MICRONS ARE TOLD APART BY SERIAL (backlog
/// 4d1caddb, design 3c475a19 section 2). w-3 carries two Micron 7400 PRO
/// 960 GB drives, the same model and the same size, so a selector of
/// what the disk IS (w-1's gate shape) matches both, and Talos
/// provisions on the first candidate in unsorted arrival order: the
/// system of record's volume could land on either drive, and both
/// volumes on one. Each volume therefore names ONE drive by serial,
/// beside the one `!system_disk` the converge grammar demands; the two
/// serials differ, so no drive can take both.
///
/// WHICH drive is which is not free (review 9cc23d69 of car 0d0bad39).
/// node-maintenance-window ba305b66 records 220133DDBEDB as w-1's former
/// gate volume, still carrying its u-gate partition, which fills the
/// disk, and 220133E4E1CC as blank. Talos makes a user volume only in
/// free space, so a volume on the u-gate drive reads `waiting` until
/// plan-a-partition-wipe / wipe-a-partition drops that partition. The
/// system of record's volume takes the blank drive, and the `data`
/// document names the wipe that must come first.
#[test]
fn w3_declares_postgres_and_data_each_on_its_own_micron_by_serial() {
    let w3 = std::fs::read_to_string(patches_dir().join("w-3.yaml")).unwrap();
    let docs: Vec<&str> = w3.split("\n---\n").collect();
    assert_eq!(
        docs.len(),
        3,
        "the machine fragment and two user volumes:\n{w3}"
    );
    let mut serials = Vec::new();
    for (doc, name) in docs[1..].iter().zip(["postgres", "data"]) {
        assert!(doc.contains("\nkind: UserVolumeConfig\n"), "{doc}");
        assert!(
            doc.contains(&format!("\nname: {name}\n")),
            "mounted at /var/mnt/{name}, Longhorn disk u-{name}:\n{doc}"
        );
        assert!(doc.contains("  type: xfs"), "{doc}");
        let selector = doc
            .lines()
            .find_map(|l| l.trim().strip_prefix("match: "))
            .unwrap_or_else(|| panic!("{name} has a diskSelector match:\n{doc}"));
        let serial = selector
            .strip_prefix(r#"'!system_disk && disk.serial == ""#)
            .and_then(|s| s.strip_suffix(r#""'"#))
            .unwrap_or_else(|| {
                panic!("{name} is chosen by !system_disk and one serial, nothing else: {selector}")
            });
        assert!(
            !serial.is_empty() && serial.chars().all(|c| c.is_ascii_alphanumeric()),
            "{name}: a serial is one plain token: {serial:?}"
        );
        serials.push(serial.to_string());
    }
    assert_ne!(
        serials[0], serials[1],
        "postgres and data sit on two different drives"
    );
    assert_eq!(
        [serials[0].as_str(), serials[1].as_str()],
        ["220133E4E1CC", "220133DDBEDB"],
        "postgres on the drive window ba305b66 records blank, data on the one \
         still carrying w-1's old u-gate partition"
    );
    for door in ["plan-a-partition-wipe", "wipe-a-partition w-3"] {
        assert!(
            docs[2].contains(door),
            "the data document names the {door} that drops the stale u-gate \
             partition before data can provision:\n{}",
            docs[2]
        );
    }
}

/// THE LONGHORN TAG IS A CONVERGED ENTRY (backlog e14a472d). A dev-build
/// worker's volume class selects Longhorn nodes by tag, and the tag
/// reaches Longhorn as the `node.longhorn.io/default-node-tags`
/// annotation Talos sets from `machine.nodeAnnotations`. node-converge
/// can only apply what this check reads back, so the annotation is a
/// fifth class: ABSENT before the apply, MATCH after, and narrowed to
/// itself, in canonical form, when it is the one entry missing.
#[test]
fn a_declared_longhorn_tag_reads_absent_then_match_and_narrows_to_itself() {
    let before = Live {
        longhorn_tag: false,
        ..w1_as_declared()
    };
    let out = run(&["w-1"], &live_yaml("10.20.0.14", &before), None, None);
    let t = text(&out);
    assert_eq!(code(&out), 1, "{t}");
    let absent = lines_with(&out, "ABSENT");
    assert_eq!(absent.len(), 1, "{t}");
    assert!(
        absent[0].contains("machine.nodeAnnotations.node.longhorn.io/default-node-tags")
            && absent[0].contains(r#"[\"dev-build\"]"#),
        "ABSENT names the annotation and its declared value:\n{t}"
    );

    let out = run(
        &["--absent", "w-1"],
        &live_yaml("10.20.0.14", &before),
        None,
        None,
    );
    let t = text(&out);
    assert_eq!(code(&out), 0, "{t}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!("machine:\n  nodeAnnotations:\n    {LONGHORN_TAG_LINE}\n"),
        "the narrowed patch is the annotation alone:\n{t}"
    );

    let out = run(
        &["w-1"],
        &live_yaml("10.20.0.14", &w1_as_declared()),
        None,
        None,
    );
    let t = text(&out);
    assert_eq!(code(&out), 0, "{t}");
    assert!(
        t.contains("MATCH      machine.nodeAnnotations.node.longhorn.io/default-node-tags"),
        "{t}"
    );
}

/// Only the TAG annotation may be converged. Longhorn reads another,
/// `node.longhorn.io/default-disks-config`, to CREATE disks at any path
/// it names — a control plane's system disk among them, the placement
/// this tag exists to prevent — and other controllers read annotations of
/// their own. So under nodeAnnotations the check admits one key, as it
/// admits only the image-GC pair under extraConfig (review 9cb9af67
/// finding 10), and names any other UNREAD, exit 3, before any door.
#[test]
fn only_read_classes_admits_the_longhorn_tag_annotation_and_no_other() {
    let dir = scratch("only-the-tag-annotation");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("n-1.yaml"),
        format!("machine:\n  nodeAnnotations:\n    {LONGHORN_TAG_LINE}\n"),
    )
    .unwrap();
    let out = run(&["--only-read-classes", "n-1"], "", Some(&dir), None);
    assert_eq!(code(&out), 0, "{}", text(&out));

    std::fs::write(
        dir.join("n-2.yaml"),
        format!(
            "machine:\n  nodeAnnotations:\n    {LONGHORN_TAG_LINE}\n    node.longhorn.io/default-disks-config: '[{{\"path\":\"/var/lib/longhorn\"}}]'\n"
        ),
    )
    .unwrap();
    let out = run(&["--only-read-classes", "n-2"], "", Some(&dir), None);
    let t = text(&out);
    assert_eq!(code(&out), 3, "{t}");
    let unread = lines_with(&out, "UNREAD");
    assert_eq!(unread.len(), 1, "{t}");
    assert!(
        unread[0].contains(" machine.nodeAnnotations.node.longhorn.io/default-disks-config "),
        "{t}"
    );
}

/// THE INSTALL DISK IS A CONVERGED ENTRY (design ae40927c, backlog
/// 25d682bd). w-1's install section names a kernel device, and its two
/// 1 TB NVMe disks renumber like the forge's did on 2026-09-21, so a
/// reinstall could take the gate's disk. The selector by model is a
/// sixth class: ABSENT on w-1 as it runs (the kernel name alone), and
/// narrowed to itself, so node-converge adds the selector and touches
/// nothing live; MATCH once applied; and a selector naming another
/// model is DRIFT naming both, never a match.
#[test]
fn w1s_install_selector_reads_absent_then_match_and_narrows_to_itself() {
    let before = Live {
        install_model: None,
        ..w1_as_declared()
    };
    let out = run(&["w-1"], &live_yaml("10.20.0.14", &before), None, None);
    let t = text(&out);
    assert_eq!(code(&out), 1, "{t}");
    let absent = lines_with(&out, "ABSENT");
    assert_eq!(absent.len(), 1, "{t}");
    assert!(
        absent[0].contains("machine.install.diskSelector.model")
            && absent[0].contains(W1_INSTALL_MODEL),
        "ABSENT names the selector and its declared model:\n{t}"
    );

    let out = run(
        &["--absent", "w-1"],
        &live_yaml("10.20.0.14", &before),
        None,
        None,
    );
    let t = text(&out);
    assert_eq!(code(&out), 0, "{t}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!("machine:\n  install:\n    diskSelector:\n      model: {W1_INSTALL_MODEL}\n"),
        "the narrowed patch is the selector alone — never the kernel name, wipe or image:\n{t}"
    );

    let out = run(
        &["w-1"],
        &live_yaml("10.20.0.14", &w1_as_declared()),
        None,
        None,
    );
    let t = text(&out);
    assert_eq!(code(&out), 0, "{t}");
    assert!(
        t.contains("MATCH      machine.install.diskSelector.model"),
        "{t}"
    );

    let kingston = Live {
        install_model: Some("KINGSTON SNV3S1000G"),
        ..w1_as_declared()
    };
    let out = run(&["w-1"], &live_yaml("10.20.0.14", &kingston), None, None);
    let t = text(&out);
    assert_eq!(code(&out), 1, "{t}");
    let drift = lines_with(&out, "DRIFT");
    assert_eq!(drift.len(), 1, "{t}");
    assert!(
        drift[0].contains(W1_INSTALL_MODEL) && drift[0].contains("KINGSTON SNV3S1000G"),
        "both models printed:\n{t}"
    );
}

/// ONE SELECTOR FIELD, EXACT (design ae40927c). Under
/// machine.install.diskSelector a converge may write `model` alone:
/// `size`, `type` and `busPath` match both of w-1's 1 TB NVMe disks or
/// renumber, a serial or wwid is an identity the decision keeps out of
/// the tree, and Talos matches `model` as a glob, so a model carrying a
/// glob character could match a second disk. A model that matches
/// nothing makes the install refuse rather than guess. The rest of the
/// install section — the kernel name, wipe, the image — stays outside
/// every class, so no converge writes it.
#[test]
fn only_read_classes_admits_an_install_selector_by_exact_model_alone() {
    let dir = scratch("only-the-install-model");
    std::fs::create_dir_all(&dir).unwrap();
    let selector = |fields: &str| format!("machine:\n  install:\n    diskSelector:\n{fields}");
    std::fs::write(
        dir.join("ok.yaml"),
        selector(&format!("      model: {W1_INSTALL_MODEL}\n")),
    )
    .unwrap();
    let out = run(&["--only-read-classes", "ok"], "", Some(&dir), None);
    assert_eq!(code(&out), 0, "{}", text(&out));

    for (case, fields, unread) in [
        (
            "size",
            "      model: SSDSC2BB480G7R\n      size: 480GB\n",
            "machine.install.diskSelector.size",
        ),
        (
            "type",
            "      model: SSDSC2BB480G7R\n      type: ssd\n",
            "machine.install.diskSelector.type",
        ),
        (
            "bus",
            "      busPath: /pci0000:00/0000:00:1d.0\n",
            "machine.install.diskSelector.busPath",
        ),
        (
            "serial",
            "      serial: S5GXNX0R000000\n",
            "machine.install.diskSelector.serial",
        ),
        (
            "wwid",
            "      wwid: eui.0000000000000001\n",
            "machine.install.diskSelector.wwid",
        ),
    ] {
        std::fs::write(dir.join(format!("{case}.yaml")), selector(fields)).unwrap();
        let out = run(&["--only-read-classes", case], "", Some(&dir), None);
        let t = text(&out);
        assert_eq!(code(&out), 3, "{case}: {t}");
        assert!(
            lines_with(&out, "UNREAD")
                .iter()
                .any(|l| l.contains(&format!(" {unread} "))),
            "{case} names {unread}:\n{t}"
        );
    }
    for (case, model) in [
        ("glob-star", "'Samsung SSD 980*'"),
        ("glob-mark", "'Samsung SSD 98? PRO 1TB'"),
        ("glob-class", "'[SK]*'"),
    ] {
        std::fs::write(
            dir.join(format!("{case}.yaml")),
            selector(&format!("      model: {model}\n")),
        )
        .unwrap();
        let out = run(&["--only-read-classes", case], "", Some(&dir), None);
        let t = text(&out);
        assert_eq!(code(&out), 3, "{case}: {t}");
        let refused = lines_with(&out, "REFUSED");
        assert_eq!(refused.len(), 1, "{case}: {t}");
        assert!(
            refused[0].contains(" machine.install.diskSelector.model ")
                && refused[0].contains("exact"),
            "{case}: {t}"
        );
    }
    // A selector with no model selects by nothing this door admits.
    std::fs::write(
        dir.join("none.yaml"),
        "machine:\n  install:\n    diskSelector: x\n",
    )
    .unwrap();
    let out = run(&["--only-read-classes", "none"], "", Some(&dir), None);
    assert_eq!(code(&out), 3, "{}", text(&out));
    // The install section's other keys are no class: the kernel name, a
    // wipe and an image are UNREAD whatever selector stands beside them.
    std::fs::write(
        dir.join("disk.yaml"),
        format!(
            "machine:\n  install:\n    disk: /dev/nvme0n1\n    wipe: true\n    image: x\n    diskSelector:\n      model: {W1_INSTALL_MODEL}\n"
        ),
    )
    .unwrap();
    let out = run(&["--only-read-classes", "disk"], "", Some(&dir), None);
    let t = text(&out);
    assert_eq!(code(&out), 3, "{t}");
    let unread = lines_with(&out, "UNREAD");
    for want in [
        "machine.install.disk",
        "machine.install.wipe",
        "machine.install.image",
    ] {
        assert!(
            unread.iter().any(|l| l.contains(&format!(" {want} "))),
            "names {want}:\n{t}"
        );
    }
    assert_eq!(unread.len(), 3, "{t}");
}

/// EVERY NODE WITH A SECOND DISK DECLARES ITS INSTALL DISK BY MODEL
/// (design ae40927c: "any node fitted with a second disk gets its install
/// selector declared in the same car"). The estate registry is the
/// source of truth for a node's drives (infra/estate/estate.toml), so a
/// node it lists with more than one disk has a declaration whose
/// machine.install.diskSelector names exactly one `model`, and that
/// model is one of the node's declared drives and no other — two drives
/// of one model would make the selector match both. w-1's is the model
/// the design measured. A drive fitted later without a selector here
/// fails this pin, naming the node.
#[test]
fn every_node_with_a_second_disk_declares_its_install_disk_by_model() {
    let path = repo_root().join("infra/estate/estate.toml");
    let estate: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let mut checked = Vec::new();
    for n in estate["node"].as_array().expect("[[node]] tables") {
        let Some(id) = n["id"].as_str() else { continue };
        if !n["role"].as_str().is_some_and(|r| r.starts_with("talos-")) {
            continue;
        }
        let models: Vec<&str> = n
            .get("disks")
            .and_then(|d| d.as_array())
            .map(|d| d.iter().filter_map(|x| x["model"].as_str()).collect())
            .unwrap_or_default();
        if models.len() < 2 {
            continue;
        }
        let body = std::fs::read_to_string(patches_dir().join(format!("{id}.yaml"))).unwrap();
        let machine = body.split("\n---\n").next().unwrap_or_default();
        let declared: Vec<&str> = machine
            .split("\n  install:\n    diskSelector:\n")
            .nth(1)
            .map(|rest| {
                rest.lines()
                    .take_while(|l| l.starts_with("      "))
                    .collect()
            })
            .unwrap_or_default();
        let model = match declared.as_slice() {
            [one] => one.trim().strip_prefix("model: ").unwrap_or_else(|| {
                panic!("{id}: the install selector names its model alone: {one:?}")
            }),
            _ => panic!(
                "{id}: the estate registry lists {} drives ({models:?}), so {id}.yaml \
                 declares machine.install.diskSelector with one model: {declared:?}",
                models.len()
            ),
        };
        assert_eq!(
            models.iter().filter(|m| **m == model).count(),
            1,
            "{id}: the install model {model:?} is exactly one of its drives: {models:?}"
        );
        let out = run(&["--only-read-classes", id], "", None, None);
        assert_eq!(code(&out), 0, "{id}: {}", text(&out));
        checked.push((id.to_string(), model.to_string()));
    }
    // Control: a reader that found no multi-disk node would pass the loop.
    assert!(
        checked
            .iter()
            .any(|(id, model)| id == "w-1" && model == W1_INSTALL_MODEL),
        "w-1 is a multi-disk node, selected by the decided model: {checked:?}"
    );
}

/// A DECLARED NULL IS DECLARED (review 5948916a). `diskSelector:` with
/// no value is a present key holding null, and the class door read it as
/// a missing one: unread_paths stops at the class, the field check and
/// the model check both saw None and returned nothing, so `--only-read-
/// classes` admitted it, alone and beside an ordinary image-GC entry,
/// though it names no exact model. node-converge treats that door as its
/// authorization boundary, so a null selector rode the class contract
/// "the exact model alone" while declaring no model at all. A present
/// selector must be a mapping holding exactly a nonempty exact `model`;
/// a declaration with no install section at all is still admitted, so a
/// missing path and a present null are told apart.
#[test]
fn only_read_classes_refuses_a_present_install_selector_without_an_exact_model() {
    let dir = scratch("install-selector-null");
    std::fs::create_dir_all(&dir).unwrap();
    const GC: &str = "  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: 50\n";
    let write =
        |case: &str, body: String| std::fs::write(dir.join(format!("{case}.yaml")), body).unwrap();

    // Controls: an ordinary GC entry alone, and beside the exact model.
    write("gc", format!("machine:\n{GC}"));
    write(
        "exact-gc",
        format!("machine:\n  install:\n    diskSelector:\n      model: {W1_INSTALL_MODEL}\n{GC}"),
    );
    for case in ["gc", "exact-gc"] {
        let out = run(&["--only-read-classes", case], "", Some(&dir), None);
        assert_eq!(code(&out), 0, "{case}: {}", text(&out));
    }

    // A null selector, alone and riding beside the admitted GC entry.
    write(
        "null",
        "machine:\n  install:\n    diskSelector:\n".to_string(),
    );
    write(
        "null-gc",
        format!("machine:\n  install:\n    diskSelector:\n{GC}"),
    );
    for case in ["null", "null-gc"] {
        let out = run(&["--only-read-classes", case], "", Some(&dir), None);
        let t = text(&out);
        assert_eq!(code(&out), 3, "{case}: {t}");
        assert!(
            lines_with(&out, "UNREAD")
                .iter()
                .any(|l| l.contains(" machine.install.diskSelector ") && l.contains("null")),
            "{case} names the null selector:\n{t}"
        );
        assert!(
            !t.contains("every declared entry is in a class this check reads"),
            "{case}: {t}"
        );
    }

    // A selector whose model is null or empty selects by nothing exact.
    for (case, line) in [
        ("model-null", "      model:\n"),
        ("model-empty", "      model: ''\n"),
    ] {
        write(
            case,
            format!("machine:\n  install:\n    diskSelector:\n{line}{GC}"),
        );
        let out = run(&["--only-read-classes", case], "", Some(&dir), None);
        let t = text(&out);
        assert_eq!(code(&out), 3, "{case}: {t}");
        assert!(
            lines_with(&out, "REFUSED")
                .iter()
                .any(|l| l.contains(" machine.install.diskSelector.model ")),
            "{case}: {t}"
        );
    }

    // A selector of other fields and no model is refused for the missing
    // model too, not only for the field it carries instead.
    write(
        "no-model",
        "machine:\n  install:\n    diskSelector:\n      size: 1TB\n".to_string(),
    );
    let out = run(&["--only-read-classes", "no-model"], "", Some(&dir), None);
    let t = text(&out);
    assert_eq!(code(&out), 3, "{t}");
    assert!(
        lines_with(&out, "REFUSED")
            .iter()
            .any(|l| l.contains(" machine.install.diskSelector.model ")
                && l.contains("declares no model")),
        "{t}"
    );
}

/// THE COMPARATOR READS A DECLARED NULL AS DECLARED (review 5948916a).
/// compare_map turned the declared `diskSelector:` null into an empty
/// map, so against a w-1 whose live selector names the Samsung and whose
/// GC entry matches it printed the model UNDECLARED and summed up "every
/// declared entry matches" with exit 0 — certifying a declared operation
/// it had silently dropped. A declared null under a read class is no
/// entry the read-back can prove: the comparison refuses (exit 2), in
/// both the plain and the --absent mode. Control: the same live config
/// against the exact model matches, so the refusal is the null's.
#[test]
fn a_declared_null_install_selector_is_refused_never_compared_as_absent() {
    let dir = scratch("install-selector-null-compare");
    std::fs::create_dir_all(&dir).unwrap();
    const GC: &str = "  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: 50\n      imageGCLowThresholdPercent: 40\n";
    let live = Live {
        hostname: Some("w-1"),
        image_gc: Some((50, 40)),
        install_model: Some(W1_INSTALL_MODEL),
        ..Live::default()
    };
    let live = live_yaml("10.20.0.14", &live);

    std::fs::write(
        dir.join("w-1.yaml"),
        format!("machine:\n  install:\n    diskSelector:\n      model: {W1_INSTALL_MODEL}\n{GC}"),
    )
    .unwrap();
    let out = run(&["w-1"], &live, Some(&dir), None);
    let t = text(&out);
    assert_eq!(code(&out), 0, "control: {t}");
    assert_eq!(lines_with(&out, "MATCH").len(), 3, "control: {t}");

    std::fs::write(
        dir.join("w-1.yaml"),
        format!("machine:\n  install:\n    diskSelector:\n{GC}"),
    )
    .unwrap();
    for args in [&["w-1"][..], &["--absent", "w-1"][..]] {
        let out = run(args, &live, Some(&dir), None);
        let t = text(&out);
        assert_eq!(code(&out), 2, "{args:?}: {t}");
        assert!(
            t.contains("cannot compare") && t.contains("machine.install.diskSelector"),
            "{args:?} names the null selector:\n{t}"
        );
        assert!(
            !t.contains("every declared entry matches")
                && lines_with(&out, "UNDECLARED").is_empty(),
            "{args:?}: never a clean verdict beside the dropped selector:\n{t}"
        );
    }
}

/// A RETAINED LIVE SELECTOR FIELD IS DRIFT, NEVER A MATCH (review
/// d97c162a, finding 1). Talos selects the install disk by EVERY field
/// its diskSelector carries, so a live `size: 2TB` beside the declared
/// model changes which disk an install takes. compare_map read that
/// extra field UNDECLARED, which is no failure, and against the exact
/// model summed up "every declared entry matches" with exit 0: a proof
/// of the model field, not of the selector the node would install by.
/// When the declaration carries the selector, a live field it does not
/// name is DRIFT — a hard finding, so node-converge's narrow() refuses
/// it and the live selector is left as found for an explicit repair.
/// Controls: the exact model alone matches (exit 0), and a declaration
/// that carries no install selector still reads the same live fields
/// UNDECLARED, so the hard verdict is the declared selector's alone.
#[test]
fn review_d97c162a_an_extra_live_install_selector_field_is_drift_never_a_match() {
    let dir = scratch("install-selector-extra-live-field");
    std::fs::create_dir_all(&dir).unwrap();
    const GC: &str = "  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: 50\n      imageGCLowThresholdPercent: 40\n";
    let model_line = format!("                model: {W1_INSTALL_MODEL}\n");
    // w-1's live selector with its model line replaced by `fields`.
    let live = |fields: &str| -> String {
        let exact = live_yaml(
            "10.20.0.14",
            &Live {
                hostname: Some("w-1"),
                image_gc: Some((50, 40)),
                install_model: Some(W1_INSTALL_MODEL),
                ..Live::default()
            },
        );
        assert_eq!(exact.matches(&model_line).count(), 2, "{exact}");
        exact.replace(&model_line, fields)
    };
    let with_size = format!("{model_line}                size: 2TB\n");
    let size_only = "                size: 2TB\n";

    std::fs::write(
        dir.join("w-1.yaml"),
        format!("machine:\n  install:\n    diskSelector:\n      model: {W1_INSTALL_MODEL}\n{GC}"),
    )
    .unwrap();

    // Control: the exact model alone.
    let out = run(&["w-1"], &live(&model_line), Some(&dir), None);
    let t = text(&out);
    assert_eq!(code(&out), 0, "control: {t}");
    assert_eq!(lines_with(&out, "MATCH").len(), 3, "control: {t}");
    assert!(lines_with(&out, "DRIFT").is_empty(), "control: {t}");

    // The declared model, matching, beside a live size.
    let out = run(&["w-1"], &live(&with_size), Some(&dir), None);
    let t = text(&out);
    assert_eq!(
        code(&out),
        1,
        "an extra live selector field fails the read-back:\n{t}"
    );
    let drift = lines_with(&out, "DRIFT");
    assert_eq!(drift.len(), 1, "{t}");
    assert!(
        drift[0].contains(" machine.install.diskSelector.size ") && drift[0].contains("2TB"),
        "the DRIFT names the extra field and its live value:\n{t}"
    );
    assert!(
        t.contains("MATCH      machine.install.diskSelector.model"),
        "the model itself still reads MATCH:\n{t}"
    );
    assert!(
        lines_with(&out, "UNDECLARED").is_empty() && !t.contains("every declared entry matches"),
        "never UNDECLARED, never a clean verdict:\n{t}"
    );

    // The model not live at all, a size in its place: ABSENT and DRIFT.
    let out = run(&["w-1"], &live(size_only), Some(&dir), None);
    let t = text(&out);
    assert_eq!(code(&out), 1, "{t}");
    assert_eq!(lines_with(&out, "ABSENT").len(), 1, "{t}");
    let drift = lines_with(&out, "DRIFT");
    assert_eq!(drift.len(), 1, "{t}");
    assert!(
        drift[0].contains(" machine.install.diskSelector.size "),
        "{t}"
    );

    // Control: a declaration with no install selector reads the same
    // live fields UNDECLARED and passes.
    std::fs::write(dir.join("w-1.yaml"), format!("machine:\n{GC}")).unwrap();
    let out = run(&["w-1"], &live(&with_size), Some(&dir), None);
    let t = text(&out);
    assert_eq!(code(&out), 0, "control: {t}");
    assert_eq!(lines_with(&out, "UNDECLARED").len(), 2, "control: {t}");
    assert!(lines_with(&out, "DRIFT").is_empty(), "control: {t}");
}

#[test]
fn an_add_only_patch_refuses_a_retained_install_selector_criterion() {
    let dir = scratch("install-selector-patch-drift");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("w-3.yaml"),
        "machine:\n  install:\n    diskSelector:\n      model: SSDSC2BB480G7R\n  kubelet:\n    extraConfig:\n      imageGCHighThresholdPercent: 50\n",
    )
    .unwrap();
    let base = "machine:\n  network:\n    hostname: w-3\n";
    let selector = "  install:\n    diskSelector:\n";
    let model = "      model: SSDSC2BB480G7R\n";
    let wwid = "      wwid: synthetic-hardware-identifier\n";

    for fields in [wwid.to_owned(), format!("{model}{wwid}")] {
        let live = format!("{base}{selector}{fields}");
        let plain = run(&["w-3"], &live, Some(&dir), None);
        assert_eq!(code(&plain), 1, "{}", text(&plain));
        assert!(
            text(&plain).contains("DRIFT      machine.install.diskSelector.wwid"),
            "{}",
            text(&plain)
        );

        let patch = run(&["--absent", "w-3"], &live, Some(&dir), None);
        assert_eq!(code(&patch), 2, "{}", text(&patch));
        assert!(patch.stdout.is_empty(), "{}", text(&patch));
        let refusal = String::from_utf8_lossy(&patch.stderr);
        assert!(
            refusal.contains("machine.install.diskSelector"),
            "{refusal}"
        );
        assert!(
            !refusal.contains("synthetic-hardware-identifier"),
            "{refusal}"
        );
    }

    let patch = run(&["--absent", "w-3"], base, Some(&dir), None);
    assert_eq!(code(&patch), 0, "{}", text(&patch));
    assert!(String::from_utf8_lossy(&patch.stdout).contains(model.trim()));

    let live = format!("{base}{selector}{model}");
    let patch = run(&["--absent", "w-3"], &live, Some(&dir), None);
    assert_eq!(code(&patch), 0, "{}", text(&patch));
    let patch = String::from_utf8_lossy(&patch.stdout);
    assert!(patch.contains("imageGCHighThresholdPercent: 50"), "{patch}");
    assert!(!patch.contains("diskSelector"), "{patch}");
}
