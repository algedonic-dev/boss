//! A gate on a node's SHARED SCRATCH filesystem (design f0a10a23 D2
//! and D4, car 4; backlog 739d417d) — pin the runner's half.
//!
//! w-1's gates run on the node's own gate drive, and the runner refuses a
//! gate whose workspace is on EPHEMERAL: there, EPHEMERAL means the
//! drive is missing (`GATE_DISK=required`). A w-4 gate keeps its seed
//! and workspaces in `/var/local/gate` ON EPHEMERAL, shared with builds
//! (David's option A, 2026-12-09 ~01:05Z), so for `GATE_DISK=
//! shared-scratch` the device assertion is the opposite: the claim must
//! BE the node's EPHEMERAL, and a gate on any other device refuses. And
//! because the disk is shared, a w-4 gate starts only above its host
//! row's floor — `min_free_gb` plus `keep_free_pct` of the disk — read
//! from the row, never typed in the runner (backlog 33fbff95), so a gate
//! cannot push the node into disk pressure and evict the builders.

use boss_testing::repo_root;

fn run_sh() -> String {
    std::fs::read_to_string(repo_root().join("infra/gate-runner/run.sh")).expect("run.sh reads")
}

/// run.sh with comment lines dropped: the pins are about what it DOES.
fn printed_run_sh() -> String {
    run_sh()
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The gate-disk guard out of run.sh, between its markers.
fn guard_fn() -> String {
    let sh = run_sh();
    let start = sh
        .find("# --- gate-disk guard (begin) ---")
        .expect("run.sh marks its gate-disk guard");
    let end = sh
        .find("# --- gate-disk guard (end) ---")
        .expect("run.sh marks the end of its gate-disk guard");
    sh[start..end].to_string()
}

/// Run one function of the guard block with its arguments; (exit status,
/// output).
fn call(function: &str, args: &[&str]) -> (i32, String) {
    call_with_path(function, args, None)
}

/// [`call`], with `bin` put first on PATH, so a stand-in `df` there
/// answers for the disk.
fn call_with_path(function: &str, args: &[&str], bin: Option<&std::path::Path>) -> (i32, String) {
    let script = format!("set -euo pipefail\n{}\n{function} \"$@\"\n", guard_fn());
    let mut cmd = std::process::Command::new("bash");
    cmd.args(["-c", &script, "guard"]).args(args);
    if let Some(bin) = bin {
        let path = std::env::var("PATH").unwrap_or_default();
        cmd.env("PATH", format!("{}:{path}", bin.display()));
    }
    let out = cmd.output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

/// The device assertion for `shared-scratch`: seed and this pod's own
/// workspace on ONE filesystem (the seeding copy stays a reflink), and
/// that filesystem the pod's EPHEMERAL (a kubelet-made /etc/hosts lives
/// there). Off EPHEMERAL refuses — the claim is some other disk — and so
/// does a directory nobody proved (no `.gate-volume` marker: an emptyDir
/// or an unmounted stand-in is on EPHEMERAL too, so the device alone
/// cannot tell it from the host's gate directory), a missing POD_NAME,
/// and a workspace that is not `<runs>/$POD_NAME`.
#[test]
fn a_shared_scratch_gate_must_be_on_the_nodes_ephemeral() {
    let dir = boss_testing::scratch_dir("gate-shared-scratch-guard");
    let runs = dir.join("runs");
    let seed = dir.join("seed");
    let target = runs.join("gate-pod-a");
    let foreign = dir.join("some-other-volume");
    for d in [&runs, &seed, &target, &foreign] {
        std::fs::create_dir_all(d).unwrap();
    }
    let unmarked = dir.join("runs-unmarked");
    std::fs::create_dir_all(unmarked.join("gate-pod-a")).unwrap();
    std::fs::write(runs.join(".gate-volume"), b"proven\n").unwrap();
    let hosts = dir.join("hosts");
    std::fs::write(&hosts, b"127.0.0.1 localhost\n").unwrap();
    let s = |p: &std::path::Path| p.to_str().unwrap().to_string();
    let (runs, unmarked, seed, target, foreign, ephemeral) = (
        s(&runs),
        s(&unmarked),
        s(&seed),
        s(&target),
        s(&foreign),
        s(&hosts),
    );
    let pod = "gate-pod-a";
    // /proc is a filesystem of its own: a device that is not EPHEMERAL.
    let elsewhere = "/proc/version";
    let guard = |runs: &str, target: &str, eph: &str, pod: &str| {
        call(
            "gate_disk_guard",
            &["shared-scratch", runs, &seed, target, eph, pod],
        )
    };

    let (rc, out) = guard(&runs, &target, &ephemeral, pod);
    assert_eq!(
        rc, 0,
        "seed and this pod's own workspace on the node's EPHEMERAL, marked:\n{out}"
    );

    let (rc, out) = guard(&runs, &target, elsewhere, pod);
    assert_eq!(rc, 1, "a shared-scratch claim off EPHEMERAL:\n{out}");
    assert!(
        out.contains("REFUSED") && out.contains("shared-scratch") && out.contains("EPHEMERAL"),
        "the refusal says the claim is not the node's scratch filesystem:\n{out}"
    );

    let unmarked_target = format!("{unmarked}/gate-pod-a");
    let (rc, out) = guard(&unmarked, &unmarked_target, &ephemeral, pod);
    assert_eq!(rc, 1, "an unproven directory:\n{out}");
    assert!(
        out.contains("REFUSED") && out.contains(".gate-volume"),
        "{out}"
    );

    let (rc, out) = guard(&runs, &target, &ephemeral, "");
    assert_eq!(rc, 1, "no POD_NAME:\n{out}");
    assert!(out.contains("POD_NAME"), "{out}");

    let (rc, out) = guard(&runs, &foreign, &ephemeral, pod);
    assert_eq!(rc, 1, "a workspace that is not runs/$POD_NAME:\n{out}");
    assert!(out.contains("own directory"), "{out}");

    let missing = format!("{runs}-absent");
    let (rc, out) = guard(&missing, &target, &ephemeral, pod);
    assert_eq!(rc, 1, "shared-scratch with no runs mount:\n{out}");
    assert!(out.contains("REFUSED"), "{out}");

    // The dedicated drive's assertion is untouched: on EPHEMERAL it refuses.
    let (rc, out) = call(
        "gate_disk_guard",
        &["required", &runs, &seed, &target, &ephemeral, pod],
    );
    assert_eq!(rc, 1, "GATE_DISK=required on EPHEMERAL:\n{out}");
    assert!(out.contains("install disk"), "{out}");
}

/// The start check: free space on the claim's filesystem must be at
/// least `min_free_gb` GiB plus `keep_free_pct` percent of the disk. Both
/// come from the host row through the Job's env; a missing or malformed
/// value refuses (fail closed — the runner holds no default of its own).
#[test]
fn a_shared_scratch_gate_starts_only_above_its_hosts_floor() {
    let dir = boss_testing::scratch_dir("gate-shared-scratch-floor");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.to_str().unwrap();
    let floor = |min: &str, pct: &str| call("gate_scratch_floor", &[min, pct, path]);

    let (rc, out) = floor("0", "0");
    assert_eq!(rc, 0, "a zero floor always passes:\n{out}");

    // A billion GiB is more than any disk holds.
    let (rc, out) = floor("1000000000", "0");
    assert_eq!(rc, 1, "under min_free_gb:\n{out}");
    assert!(
        out.contains("REFUSED") && out.contains("min_free_gb") && out.contains("keep_free_pct"),
        "the refusal names the host row's two fields:\n{out}"
    );

    for (min, pct) in [
        ("", "50"),
        ("12", ""),
        ("twelve", "50"),
        ("12", "100"),
        ("-1", "50"),
        // Review 097ecdd5 F2: bash arithmetic wraps at 2^63, so each of
        // these made the floor's need negative and passed every disk.
        ("99999999999999999999", "0"),
        ("9223372036854775807", "0"),
        ("8796093022208", "0"),
        ("0", "99999999999999999999"),
        // Ten digits is u32's width, the seed loader's bound: judged, and
        // more than any disk holds.
        ("4294967295", "0"),
    ] {
        let (rc, out) = floor(min, pct);
        assert_eq!(rc, 1, "min {min:?} pct {pct:?} refuses:\n{out}");
        assert!(out.contains("REFUSED"), "{out}");
    }
}

/// BOTH HALVES OF THE FLOOR DECIDE, AND THEY ADD (review 04c0bcca F3: a
/// runner that dropped the percent term passed every case above, whose
/// only values were a zero floor and a billion GiB). A stand-in `df`
/// answers for a 100 GiB disk with 30 GiB free, so each case below is on
/// a known disk rather than whatever the test host's happens to hold:
/// the percent alone refuses 31% and passes 29%, min_free_gb alone does
/// the same at 31 and 29 GiB, and 15 GiB plus 16% (31) refuses where
/// 15 GiB plus 14% (29) passes. The refusal says what happens now: this
/// gate is refused, and nothing waits or retries (F4).
#[test]
fn the_floors_percent_and_gib_each_decide_and_add() {
    let dir = boss_testing::scratch_dir("gate-shared-scratch-floor-halves");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let df = bin.join("df");
    // 1024-blocks: 100 GiB in all, 30 GiB available.
    boss_testing::write_exec(
        &df,
        "#!/bin/sh\necho 'Filesystem 1024-blocks Used Available Capacity Mounted on'\n\
         echo 'scratch 104857600 73400320 31457280 70% /'\n",
    );
    let path = dir.to_str().unwrap();
    let floor =
        |min: &str, pct: &str| call_with_path("gate_scratch_floor", &[min, pct, path], Some(&bin));

    for (min, pct, rc_want, why) in [
        ("0", "29", 0, "the percent alone, under the free 30%"),
        ("0", "31", 1, "the percent alone, over the free 30%"),
        ("29", "0", 0, "min_free_gb alone, under the free 30 GiB"),
        ("31", "0", 1, "min_free_gb alone, over the free 30 GiB"),
        ("15", "14", 0, "15 GiB plus 14 GiB of percent is 29 GiB"),
        ("15", "16", 1, "15 GiB plus 16 GiB of percent is 31 GiB"),
    ] {
        let (rc, out) = floor(min, pct);
        assert_eq!(rc, rc_want, "min {min} pct {pct} ({why}):\n{out}");
        if rc_want == 1 {
            assert!(
                out.contains("REFUSED")
                    && out.contains("30 GiB free of 100 GiB")
                    && out.contains("floor of 31 GiB"),
                "the refusal reads the disk and names the floor it judged:\n{out}"
            );
            assert!(
                out.contains("this gate is refused; re-gate when the disk has room")
                    && !out.contains("waits"),
                "the refusal says what happens now, not a wait nothing does:\n{out}"
            );
        }
    }
}

/// The wiring: a `shared-scratch` gate runs the floor check on its own
/// runs directory with the host row's two values, refuses with the same
/// structured receipt as the device guard, and empties its workspace at
/// exit as a dedicated-drive gate does. The order is pinned (review
/// 097ecdd5 F1): the device guard, then the EXIT trap, then the sweep of
/// dead workspaces, then the floor, then the seed copy. A floor judged
/// before the sweep counted a killed gate's workspace as used, refused,
/// and so never swept it: one dead gate refused every later gate on the
/// host.
#[test]
fn run_sh_checks_the_floor_before_it_seeds_and_empties_a_scratch_workspace() {
    let sh = printed_run_sh();
    let key = sh
        .find("if [ \"${GATE_DISK:-}\" = shared-scratch ]; then")
        .expect("run.sh keys the scratch floor on GATE_DISK=shared-scratch");
    let block_end = sh[key..]
        .find("\nfi")
        .map(|i| i + key)
        .expect("the block ends");
    let block = &sh[key..block_end];
    assert!(
        block.contains(
            "gate_scratch_floor \"${GATE_HOST_MIN_FREE_GB:-}\" \"${GATE_HOST_KEEP_FREE_PCT:-}\" /gate-runs"
        ),
        "the floor reads the host row's values from the env, on the claim:\n{block}"
    );
    assert!(
        block.contains(
            r#"jq -nc --arg w "gate disk: $GATE_DISK_REFUSAL" '{verdict:"refused",refused_because:$w}'"#
        ) && block.contains("settle_early refused \"$GATE_DISK_RECEIPT\" \"$GATE_DISK_RECEIPT\""),
        "a floor refusal is delivered as the structured `refused` receipt:\n{block}"
    );
    let trap = sh
        .find("trap 'retain_runtime_raw; empty_workspace' EXIT")
        .expect("a scratch workspace is emptied at exit");
    let guard = sh
        .find("GATE_DISK_REFUSAL=$(gate_disk_guard ")
        .expect("the device guard");
    let sweep = sh
        .find("sweep_dead_workspaces /gate-runs \"${POD_NAME:-}\"")
        .expect("the sweep of dead workspaces");
    let seed = sh.find("seed_target /gate-target/target").expect("seeding");
    assert!(
        guard < trap && trap < sweep && sweep < key && key < seed,
        "device guard, then the exit trap, then the sweep, then the floor, then the seed copy"
    );
}

/// THE SWEEP RUNS BEFORE THE FLOOR, executed (review 097ecdd5 F1). The
/// text from run.sh's sweep call through the end of its floor block is
/// run as it stands, on a stand-in runs directory and a stand-in `df`
/// whose free space is 10 GiB of 100 while a dead gate's workspace is
/// there and 50 GiB once it is gone. With a 20 GiB floor, the dead
/// workspace (idle two hours, its lock free) is swept and the gate
/// proceeds; a live run's directory (touched now) is never swept, so the
/// same floor refuses with the structured receipt.
#[test]
fn a_dead_workspace_under_the_floor_is_swept_and_the_gate_proceeds() {
    let sh = printed_run_sh();
    let sweep_fn = {
        let raw = run_sh();
        let start = raw
            .find("# --- workspace-sweep (begin) ---")
            .expect("run.sh marks its workspace sweep");
        let end = raw
            .find("# --- workspace-sweep (end) ---")
            .expect("run.sh marks the end of its workspace sweep");
        raw[start..end].to_string()
    };
    let call = sh
        .find("sweep_dead_workspaces /gate-runs \"${POD_NAME:-}\"")
        .expect("the sweep call");
    let key = sh[call..]
        .find("if [ \"${GATE_DISK:-}\" = shared-scratch ]; then")
        .map(|i| i + call)
        .expect("the floor block follows the sweep");
    let end = sh[key..]
        .find("\nfi")
        .map(|i| i + key + "\nfi".len())
        .expect("the floor block ends");

    let dir = boss_testing::scratch_dir("gate-shared-scratch-sweep-then-floor");
    let runs = dir.join("runs");
    let bin = dir.join("bin");
    std::fs::create_dir_all(runs.join("own")).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let dead = runs.join("gate-pod-dead");
    // 1024-blocks: 100 GiB in all; 10 GiB free with the dead workspace,
    // 50 GiB without it.
    boss_testing::write_exec(
        &bin.join("df"),
        &format!(
            "#!/bin/sh\necho 'Filesystem 1024-blocks Used Available Capacity Mounted on'\n\
             if [ -d '{}' ]; then echo 'scratch 104857600 94371840 10485760 90% /'; \
             else echo 'scratch 104857600 52428800 52428800 50% /'; fi\n",
            dead.display()
        ),
    );
    let section = sh[call..end].replace("/gate-runs", runs.to_str().unwrap());
    let script = format!(
        "set -euo pipefail\n{sweep_fn}\n{}\n\
         settle_early() {{ echo \"settled $1: $3\"; }}\n\
         {section}\necho 'gate-runner: proceeds to the seed copy'\n",
        guard_fn()
    );
    let path = std::env::var("PATH").unwrap_or_default();
    let run = || {
        let out = std::process::Command::new("bash")
            .args(["-c", &script])
            .env("PATH", format!("{}:{path}", bin.display()))
            .env("GATE_DISK", "shared-scratch")
            .env("POD_NAME", "own")
            .env("GATE_HOST_MIN_FREE_GB", "20")
            .env("GATE_HOST_KEEP_FREE_PCT", "0")
            .output()
            .unwrap();
        (
            out.status.code().unwrap_or(-1),
            format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
        )
    };

    // A live run's directory: touched now, so the sweep spares it and the
    // floor refuses on the disk it leaves.
    std::fs::create_dir_all(&dead).unwrap();
    std::fs::write(dead.join(".alive"), b"").unwrap();
    std::fs::write(dead.join("gate.log"), b"building\n").unwrap();
    let (rc, out) = run();
    assert_eq!(
        rc, 2,
        "a live workspace is not swept; the floor refuses:\n{out}"
    );
    assert!(dead.is_dir(), "a live run's directory survives:\n{out}");
    assert!(
        out.contains("settled refused")
            && out.contains("refused_because")
            && out.contains("10 GiB free of 100 GiB"),
        "the refusal is the structured receipt, judged on the disk as it stands:\n{out}"
    );

    // The same directory, idle two hours: a dead gate's. Swept, then the
    // floor is judged on the reclaimed disk and the gate proceeds.
    let touched = std::process::Command::new("touch")
        .args(["-d", "2 hours ago"])
        .arg(dead.join(".alive"))
        .arg(dead.join("gate.log"))
        .arg(&dead)
        .status()
        .unwrap();
    assert!(touched.success());
    let (rc, out) = run();
    assert_eq!(
        rc, 0,
        "the dead workspace is swept and the gate proceeds:\n{out}"
    );
    assert!(!dead.exists(), "the dead workspace is gone:\n{out}");
    assert!(
        out.contains("swept 1 dead gate workspace(s)")
            && out.contains("proceeds to the seed copy")
            && !out.contains("REFUSED"),
        "{out}"
    );
    assert!(
        runs.join("own").is_dir(),
        "this run's own directory is never swept"
    );
}
