//! `infra/forge/arp-sysctl.sh ensure` — the forge answers ARP only for an
//! address on the interface the request arrived on (backlog 0258a5a3).
//!
//! THE INCIDENT. On 2026-12-04 the forge's Wi-Fi (wlp4s0) shared one
//! broadcast domain with the cluster LAN on enp3s0, and with
//! `net.ipv4.conf.all.arp_ignore = 0` the Wi-Fi answered "who has
//! 10.20.0.15" too. At 04:16:43Z NetworkManager on enp3s0 took that
//! answer for an address conflict with "host 50:C2:E8:D5:FF:2B" — the
//! forge's own Wi-Fi — and the connected route 10.20.0.0/24 dev enp3s0
//! disappeared for 25 minutes, taking the ops runner, the converge and
//! boss-gcp's tunnel with it. Nothing in the tree held the forge's ARP
//! behaviour, so a hand repair was all there was.
//!
//! WHAT IS HELD, each by effect against a stub `sysctl` that models the
//! kernel's table: the drop-in's exact keys and values; the apply touches
//! ONLY that file (`sysctl -p <file>`, never `--system`, which would
//! re-apply every other file on a host whose WireGuard spoke was set up
//! by hand); a second run with nothing to change writes and applies
//! nothing; a live value that drifted is put back; and a value the
//! kernel does not take, or cannot be read back, is a loud refusal and
//! never a pass. install.sh runs the step on a scratch converge and
//! carries its verdict onto the run summary.
//!
//! What runs nowhere but on the forge: the kernel itself. The car's
//! recorded probe reads the converged tree; the forge's own
//! /proc/sys/net/ipv4/conf/all/arp_ignore reading 1 after the converge
//! is the host's proof.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use boss_testing::{create_dir, repo_root, scratch_dir, write_exec, write_file};

/// The two lines the drop-in must carry, and nothing else that is not a
/// comment. Spelled here independently of the script: this is the value
/// a reviewer signs, so a change to it must change this test too.
const WANT: &[&str] = &[
    "net.ipv4.conf.all.arp_ignore = 1",
    "net.ipv4.conf.all.arp_announce = 2",
];
const DROP_IN: &str = "90-boss-forge-arp.conf";

fn infra() -> PathBuf {
    repo_root().join("infra")
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// A stub `sysctl` that models the kernel's table: one file per key under
/// `$STUB_KERNEL`. `-p FILE` sets every `key = value` line of FILE (unless
/// `$STUB_KERNEL_FROZEN` is set: a kernel that does not take the value),
/// `-n KEY` prints a key or fails the way procps does for one it cannot
/// stat, and every call is logged. Anything else — `--system` among
/// them — is logged and refused, so a test sees it.
fn stub_sysctl(dir: &Path) -> PathBuf {
    let p = dir.join("bin/sysctl");
    create_dir(p.parent().unwrap());
    write_exec(
        &p,
        r#"#!/bin/sh
echo "sysctl $*" >> "$STUB_LOG"
case "$1" in
    -p)
        [ -n "${STUB_KERNEL_FROZEN:-}" ] && exit 0
        sed -n 's/^[[:space:]]*\([a-z0-9._]*\)[[:space:]]*=[[:space:]]*\([^[:space:]]*\)[[:space:]]*$/\1 \2/p' "$2" |
            while read -r k v; do
                printf '%s\n' "$v" > "$STUB_KERNEL/$k"
                echo "$k = $v"
            done
        ;;
    -n)
        if [ ! -f "$STUB_KERNEL/$2" ]; then
            echo "sysctl: cannot stat /proc/sys/$2: No such file or directory" >&2
            exit 255
        fi
        cat "$STUB_KERNEL/$2"
        ;;
    *) echo "stub sysctl: refused $*" >&2; exit 2 ;;
esac
"#,
    );
    p
}

struct Forge {
    dir: PathBuf,
}

impl Forge {
    /// A scratch forge whose kernel starts where the real one stood on
    /// 2026-12-04: both keys 0.
    fn new(name: &str) -> Self {
        let dir = scratch_dir(name);
        create_dir(&dir.join("kernel"));
        for k in [
            "net.ipv4.conf.all.arp_ignore",
            "net.ipv4.conf.all.arp_announce",
        ] {
            write_file(&dir.join("kernel").join(k), "0\n");
        }
        stub_sysctl(&dir);
        Forge { dir }
    }

    fn sysctl_d(&self) -> PathBuf {
        self.dir.join("sysctl.d")
    }

    fn drop_in(&self) -> PathBuf {
        self.sysctl_d().join(DROP_IN)
    }

    fn kernel(&self, key: &str) -> String {
        read(&self.dir.join("kernel").join(key)).trim().to_string()
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("stub.log")).unwrap_or_default()
    }

    fn clear_log(&self) {
        let _ = std::fs::remove_file(self.dir.join("stub.log"));
    }

    fn env(&self, c: &mut Command) {
        c.env("INSTALL_SYSCTL_D", self.sysctl_d())
            .env("INSTALL_SYSCTL", self.dir.join("bin/sysctl"))
            .env("STUB_LOG", self.dir.join("stub.log"))
            .env("STUB_KERNEL", self.dir.join("kernel"))
            .env("BOSS_RUN_SUMMARY_FILE", self.dir.join("summary.json"))
            .env_remove("STUB_KERNEL_FROZEN")
            .env_remove("BOSS_FIRST_INSTALL_AS")
            .env_remove("BOSS_HOST_CHECK_ESTATE");
    }

    fn ensure(&self) -> Command {
        let mut c = Command::new("bash");
        c.arg(infra().join("forge/arp-sysctl.sh")).arg("ensure");
        self.env(&mut c);
        c
    }

    fn summary(&self) -> String {
        std::fs::read_to_string(self.dir.join("summary.json")).unwrap_or_default()
    }
}

#[test]
fn ensure_installs_the_drop_in_applies_only_it_and_reads_the_values_back() {
    let f = Forge::new("forge-arp-sysctl-first");
    let o = f.ensure().output().unwrap();
    let out = text(&o);
    assert_eq!(o.status.code(), Some(0), "{out}");

    // The drop-in: exactly the two settings, every other line a comment.
    let body = read(&f.drop_in());
    let settings: Vec<&str> = body
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    assert_eq!(settings, WANT, "{body}");
    assert!(
        body.contains("infra/forge/arp-sysctl.sh"),
        "the file names what writes it: {body}"
    );
    let mode = std::fs::metadata(f.drop_in()).unwrap().mode() & 0o7777;
    assert_eq!(mode, 0o644, "readable by systemd-sysctl, writable by root");

    // Applied from that file alone, then read back.
    let log = f.log();
    assert!(
        log.contains(&format!("sysctl -p {}", f.drop_in().display())),
        "{log}"
    );
    assert!(!log.contains("--system"), "nothing else re-applied: {log}");
    assert!(
        log.contains("sysctl -n net.ipv4.conf.all.arp_ignore"),
        "{log}"
    );
    assert!(
        log.contains("sysctl -n net.ipv4.conf.all.arp_announce"),
        "{log}"
    );
    assert_eq!(f.kernel("net.ipv4.conf.all.arp_ignore"), "1");
    assert_eq!(f.kernel("net.ipv4.conf.all.arp_announce"), "2");
    assert!(
        out.contains(
            "arp-sysctl: applied; read back net.ipv4.conf.all.arp_ignore=1 \
             net.ipv4.conf.all.arp_announce=2"
        ),
        "{out}"
    );
    assert!(f.summary().contains("arp_sysctl"), "{}", f.summary());
    assert!(
        f.summary().contains("arp_ignore=1"),
        "the packet carries what was read back: {}",
        f.summary()
    );
}

#[test]
fn a_second_run_with_nothing_to_change_writes_and_applies_nothing() {
    let f = Forge::new("forge-arp-sysctl-idempotent");
    let o = f.ensure().output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let before = std::fs::metadata(f.drop_in()).unwrap();
    f.clear_log();

    let o = f.ensure().output().unwrap();
    let out = text(&o);
    assert_eq!(o.status.code(), Some(0), "{out}");
    let after = std::fs::metadata(f.drop_in()).unwrap();
    assert_eq!(before.ino(), after.ino(), "the file was not replaced");
    assert_eq!(before.mtime_nsec(), after.mtime_nsec());
    let log = f.log();
    assert!(!log.contains("sysctl -p"), "nothing applied: {log}");
    assert!(log.contains("sysctl -n"), "but still read back: {log}");
    assert!(out.contains("arp-sysctl: kept"), "{out}");
}

#[test]
fn a_live_value_that_drifted_is_put_back_and_said() {
    let f = Forge::new("forge-arp-sysctl-drift");
    let o = f.ensure().output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    // Someone (or something) set it back at runtime; the file still holds.
    write_file(&f.dir.join("kernel/net.ipv4.conf.all.arp_ignore"), "0\n");
    f.clear_log();
    let o = f.ensure().output().unwrap();
    let out = text(&o);
    assert_eq!(o.status.code(), Some(0), "{out}");
    assert!(f.log().contains("sysctl -p"), "{}", f.log());
    assert_eq!(f.kernel("net.ipv4.conf.all.arp_ignore"), "1");
    assert!(
        out.contains("net.ipv4.conf.all.arp_ignore was 0"),
        "the drift is named: {out}"
    );
}

#[test]
fn a_hand_edited_drop_in_is_rewritten_and_applied() {
    let f = Forge::new("forge-arp-sysctl-edited");
    create_dir(&f.sysctl_d());
    write_file(&f.drop_in(), "net.ipv4.conf.all.arp_ignore = 0\n");
    let o = f.ensure().output().unwrap();
    let out = text(&o);
    assert_eq!(o.status.code(), Some(0), "{out}");
    assert!(read(&f.drop_in()).contains(WANT[0]));
    assert!(f.log().contains("sysctl -p"), "{}", f.log());
    assert_eq!(f.kernel("net.ipv4.conf.all.arp_ignore"), "1");
}

#[test]
fn a_value_the_kernel_does_not_take_is_refused_loudly() {
    let f = Forge::new("forge-arp-sysctl-frozen");
    let o = f.ensure().env("STUB_KERNEL_FROZEN", "1").output().unwrap();
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(out.contains("arp-sysctl: REFUSED"), "{out}");
    assert!(
        out.contains("net.ipv4.conf.all.arp_ignore reads 0, not 1"),
        "names the key, what it reads and what was wanted: {out}"
    );
    assert!(f.summary().contains("REFUSED"), "{}", f.summary());
}

#[test]
fn a_value_that_cannot_be_read_back_is_a_refusal_not_a_pass() {
    let f = Forge::new("forge-arp-sysctl-unreadable");
    std::fs::remove_file(f.dir.join("kernel/net.ipv4.conf.all.arp_announce")).unwrap();
    // A kernel that applies nothing, so the key stays absent after -p.
    let o = f.ensure().env("STUB_KERNEL_FROZEN", "1").output().unwrap();
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(out.contains("arp-sysctl: REFUSED"), "{out}");
    assert!(
        out.contains("net.ipv4.conf.all.arp_announce cannot be read"),
        "{out}"
    );
}

#[test]
fn an_unknown_mode_is_a_usage_error() {
    let f = Forge::new("forge-arp-sysctl-usage");
    let mut c = Command::new("bash");
    c.arg(infra().join("forge/arp-sysctl.sh")).arg("apply");
    f.env(&mut c);
    let o = c.output().unwrap();
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    assert!(!f.drop_in().exists());
}

/// install.sh runs the step on a scratch converge that names the two
/// seams, and carries its read-back onto the run summary; one that names
/// neither (every lint that drives install.sh) leaves it alone.
#[test]
fn the_forge_installer_runs_the_step_when_its_seams_are_named() {
    let f = Forge::new("forge-arp-sysctl-install");
    let d = &f.dir;
    create_dir(&d.join("etc"));
    write_exec(
        &d.join("bin/systemctl"),
        "#!/bin/sh\necho \"systemctl $*\" >> \"$STUB_LOG\"\ncase \"$1\" in is-active) echo active ;; esac\nexit 0\n",
    );
    write_exec(
        &d.join("bin/apt-get"),
        "#!/bin/sh\necho \"apt-get $*\" >> \"$STUB_LOG\"\nexit 0\n",
    );
    create_dir(&d.join("unit-lib"));
    write_file(
        &d.join("unit-lib/systemd-journal-gatewayd.socket"),
        "[Socket]\n",
    );
    // `named`: the two seams this step reads; `frozen`: a kernel that
    // does not take the value.
    let install = |named: bool, frozen: bool| {
        let mut c = Command::new("bash");
        c.arg(infra().join("forge/install.sh"));
        f.env(&mut c);
        c.env("INSTALL_ETC", d.join("etc"))
            .env("INSTALL_SYSTEMCTL", d.join("bin/systemctl"))
            .env("INSTALL_SOR_ENV", d.join("sor.env"))
            .env("BOSS_SOR_ENV", d.join("sor.env"))
            .env("INSTALL_KUBECTL", "0")
            .env("INSTALL_APT_GET", d.join("bin/apt-get"))
            .env("INSTALL_UNIT_LIB", d.join("unit-lib"))
            .env("BOSS_OPS_RUNNER_RETIRED", d.join("ops-runner.retired"))
            .env_remove("INSTALL_ROOT_TREE")
            .env_remove("BOSS_CONVERGE_HOLD")
            .env_remove("INSTALL_KIT_LIBEXEC")
            .env_remove("INSTALL_PROBE_LIBEXEC")
            .env_remove("INSTALL_NETBOOT_ROOT")
            .env_remove("BOSS_NODE_ROLES")
            .env_remove("BOSS_INSTALL_FROM_TREE");
        if !named {
            c.env_remove("INSTALL_SYSCTL_D")
                .env_remove("INSTALL_SYSCTL");
        }
        if frozen {
            c.env("STUB_KERNEL_FROZEN", "1");
        }
        c.output().unwrap()
    };

    let o = install(false, false);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert!(!f.drop_in().exists(), "no seam named, no step");
    assert!(!f.log().contains("sysctl -"), "{}", f.log());

    let o = install(true, false);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(0), "{out}");
    assert!(f.drop_in().is_file(), "{out}");
    assert_eq!(f.kernel("net.ipv4.conf.all.arp_ignore"), "1");
    assert!(f.summary().contains("arp_sysctl"), "{}", f.summary());

    // A refused read-back reds the converge — after the units are in.
    write_file(&d.join("kernel/net.ipv4.conf.all.arp_ignore"), "0\n");
    let o = install(true, true);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(d.join("etc/forge-converge.service").is_file(), "{out}");
    assert!(out.contains("arp-sysctl: REFUSED"), "{out}");
    assert!(
        out.contains("install.sh: the forge's ARP settings did NOT read back"),
        "{out}"
    );
}
