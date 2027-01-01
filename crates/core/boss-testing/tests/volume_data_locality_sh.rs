//! The signed data-locality door (backlog 8f4ddc51, design 0af363eb): the
//! read-only `plan-a-volume-data-locality`
//! (`infra/forge/volume-data-locality.sh --plan`) and the passkey-approved
//! `disable-volume-data-locality`, through the real script with a stubbed
//! kubectl door.
//!
//! WHY. /work's one replica stands on w-1 while its pod runs on w-4, whose
//! only disk an untagged volume may not use. Longhorn therefore holds a
//! second replica it can place nowhere, and the expansion and the move of
//! /work both refuse on it. The fixture is that volume as read live on
//! 2026-12-31 (ops-request 1dbeb8b4).
//!
//! THE BOUND each test pins: only an attached, healthy, best-effort volume
//! whose healthy replicas are as many as it declares; every other replica
//! unplaced; the write is one compare-and-set patch; success is the signed
//! healthy replicas alone; and the script deletes nothing.
use boss_testing::{repo_root, scratch_dir, write_exec, write_file};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Output};

const SCRIPT: &str = "infra/forge/volume-data-locality.sh";
const VOL: &str = "pvc-dd7b5ac3-884e-485f-8c73-92b87ce77091";
/// `after.json`, when there, is what the replicas read as once the patch
/// is accepted: Longhorn's own act, which the script must not do itself.
/// `later.json` is laid over the volume then too.
const STUB: &str = r#"#!/bin/sh
case "$*" in
'-n docker image inspect '*|'-n docker create '*|'-n docker rm '*) exit 0;;
'-n docker container inspect '*) exit 1;;
esac
while [ $# -gt 0 ]; do
    case "$1" in --kubeconfig=/kc) shift; break;; esac
    shift
done
printf '%s\n' "$*" >> "$STUB_STATE/argv"
case "$1 $2" in
'get volumes.longhorn.io') cat "$STUB_STATE/volume.json";;
'get replicas.longhorn.io') cat "$STUB_STATE/replicas.json";;
'patch volumes.longhorn.io')
    while [ $# -gt 0 ]; do [ "$1" = -p ] && p="$2"; shift; done
    printf '%s' "$p" > "$STUB_STATE/patch"
    [ -f "$STUB_STATE/race.json" ] && mv "$STUB_STATE/race.json" "$STUB_STATE/volume.json"
    [ -f "$STUB_STATE/silent" ] && { echo 'error: context deadline exceeded' >&2; exit 1; }
    jq -e --argjson p "$p" '. as $v | all($p[] | select(.op == "test");
        (.path | ltrimstr("/") | split("/")) as $at | ($v | getpath($at)) == .value)' "$STUB_STATE/volume.json" >/dev/null \
        || { echo 'The request is invalid: the server rejected our request due to an error in our request' >&2; exit 1; }
    jq --argjson p "$p" 'reduce ($p[] | select(.op == "replace")) as $o (.;
        setpath($o.path | ltrimstr("/") | split("/"); $o.value))' "$STUB_STATE/volume.json" > "$STUB_STATE/new.json"
    mv "$STUB_STATE/new.json" "$STUB_STATE/volume.json"
    [ -f "$STUB_STATE/after.json" ] && mv "$STUB_STATE/after.json" "$STUB_STATE/replicas.json"
    [ -f "$STUB_STATE/later.json" ] && { jq --slurpfile l "$STUB_STATE/later.json" '. * $l[0]' "$STUB_STATE/volume.json" > "$STUB_STATE/new.json"
        mv "$STUB_STATE/new.json" "$STUB_STATE/volume.json"; }
    echo patched;;
*) echo "unexpected: $*" >&2; exit 2;;
esac
"#;

struct Fixture(PathBuf);
impl Fixture {
    fn new(name: &str) -> Self {
        for tool in ["jq", "sha256sum"] {
            assert!(
                Command::new(tool)
                    .arg("--version")
                    .output()
                    .is_ok_and(|o| o.status.success()),
                "volume_data_locality_sh: no {tool} — a trust-boundary test that cannot run must fail"
            );
        }
        let f = Self(scratch_dir(name));
        std::fs::create_dir_all(f.0.join("bin")).unwrap();
        write_exec(&f.0.join("bin/sudo"), STUB);
        f.put("volume.json", volume());
        f.put("replicas.json", items(vec![healthy(), unplaced()]));
        f.put("after.json", items(vec![healthy()]));
        f
    }
    fn put(&self, name: &str, value: Value) {
        write_file(&self.0.join(name), &value.to_string());
    }
    fn run(&self, args: &[&str]) -> Output {
        Command::new("bash")
            .arg(repo_root().join(SCRIPT))
            .args(args)
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.0.join("bin").display(),
                    std::env::var("PATH").unwrap()
                ),
            )
            .env_remove("HOME")
            .env_remove("BOSS_JOBS_URL")
            .env("BOSS_SOR_ENV", self.0.join("absent.env"))
            .env("BOSS_FORGE_REGISTRY_HOST", "reg.test")
            .env("BOSS_OPS_DIR", self.0.join("boss-ops"))
            .env("STUB_STATE", &self.0)
            .env("BOSS_VOLUME_DATA_LOCALITY_WAIT_S", "0")
            .output()
            .unwrap()
    }
    /// Render as the ops runner does: the `plan-sha256:` on stderr must be
    /// the hash of every stdout byte.
    fn plan(&self) -> (String, String) {
        let o = self.run(&["--plan", VOL]);
        assert!(o.status.success(), "{o:?}");
        let said = String::from_utf8_lossy(&o.stderr)
            .lines()
            .filter_map(|s| s.strip_prefix("plan-sha256: ").map(str::to_owned))
            .next_back()
            .expect("the plan names its hash on stderr");
        write_file(
            &self.0.join("plan.out"),
            std::str::from_utf8(&o.stdout).unwrap(),
        );
        let sum = Command::new("sha256sum")
            .arg(self.0.join("plan.out"))
            .output()
            .unwrap();
        assert_eq!(said, String::from_utf8_lossy(&sum.stdout)[..64]);
        (said, String::from_utf8(o.stdout).unwrap())
    }
    fn argv(&self) -> String {
        std::fs::read_to_string(self.0.join("argv")).unwrap_or_default()
    }
    fn locality(&self) -> Value {
        let text = std::fs::read_to_string(self.0.join("volume.json")).unwrap();
        serde_json::from_str::<Value>(&text).unwrap()["spec"]["dataLocality"].clone()
    }
}

fn volume() -> Value {
    json!({"metadata":{"name":VOL,"uid":"vol-uid","resourceVersion":"41"},
        "spec":{"numberOfReplicas":1,"dataLocality":"best-effort","migrationNodeID":"","nodeID":"w-4"},
        "status":{"state":"attached","robustness":"healthy","currentNodeID":"w-4","currentMigrationNodeID":"",
            "kubernetesStatus":{"namespace":"boss-dev","pvcName":"boss-dev-work"}}})
}
fn items(rows: Vec<Value>) -> Value {
    json!({ "items": rows })
}
fn healthy() -> Value {
    json!({"metadata":{"name":format!("{VOL}-r-26284344")},"spec":{"volumeName":VOL,"active":true,
        "nodeID":"w-1","diskID":"uuid-w1","healthyAt":"2026-08-26T05:18:26Z","failedAt":"",
        "hardNodeAffinity":"w-1","evictionRequested":false}})
}
fn unplaced() -> Value {
    json!({"metadata":{"name":format!("{VOL}-r-57afe3cd")},"spec":{"volumeName":VOL,"active":true,
        "nodeID":"","diskID":"","healthyAt":"","failedAt":"",
        "hardNodeAffinity":"w-4","evictionRequested":false}})
}
/// `value` with the field at `path` (a JSON pointer) set.
fn with(mut value: Value, path: &str, to: Value) -> Value {
    *value.pointer_mut(path).expect("the fixture has the field") = to;
    value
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
    serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap()
}
fn effect_lines(out: &str) -> usize {
    let re = verb("disable-volume-data-locality")["effect"]
        .as_str()
        .expect("the act declares an `effect`")
        .to_string();
    out.lines()
        .filter(|l| {
            let o = Command::new("jq")
                .args(["-n", "--arg", "re", &re, "--arg", "l", l, "$l | test($re)"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&o.stdout).trim() == "true"
        })
        .count()
}

#[test]
fn an_approved_plan_turns_locality_off_and_longhorn_drops_the_unplaced_replica() {
    let f = Fixture::new("data-locality-approved");
    let (hash, plan) = f.plan();
    for want in [
        "claim boss-dev/boss-dev-work, 1 replica(s), attached on w-4",
        "dataLocality: best-effort -> disabled",
        "r-26284344 on w-1 disk uuid-w1",
        "r-57afe3cd: on no node, wanted w-4, never healthy",
    ] {
        assert!(plan.contains(want), "the plan says {want:?}:\n{plan}");
    }
    assert!(!f.argv().contains("patch"), "a plan writes nothing");
    assert_eq!(effect_lines(&plan), 0);

    let o = f.run(&[VOL, &hash]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(effect_lines(&text(&o)), 1, "{}", text(&o));
    let patch: Value =
        serde_json::from_str(&std::fs::read_to_string(f.0.join("patch")).unwrap()).unwrap();
    assert_eq!(
        patch,
        json!([
            {"op":"test","path":"/metadata/uid","value":"vol-uid"},
            {"op":"test","path":"/spec/numberOfReplicas","value":1},
            {"op":"test","path":"/spec/dataLocality","value":"best-effort"},
            {"op":"test","path":"/spec/migrationNodeID","value":""},
            {"op":"test","path":"/status/state","value":"attached"},
            {"op":"test","path":"/status/robustness","value":"healthy"},
            {"op":"test","path":"/status/currentMigrationNodeID","value":""},
            {"op":"replace","path":"/spec/dataLocality","value":"disabled"},
        ]),
        "nothing else is written"
    );
    let verbs: Vec<_> = f
        .argv()
        .lines()
        .map(|l| l.split(' ').next().unwrap().to_owned())
        .filter(|v| v != "get")
        .collect();
    assert_eq!(verbs, ["patch"], "one write, and no delete");

    let again = f.run(&[VOL, &hash]);
    assert_eq!(again.status.code(), Some(78), "{}", text(&again));
    assert!(text(&again).contains("already reads dataLocality disabled"));
}

#[test]
fn a_volume_whose_replicas_are_not_all_accounted_for_is_refused() {
    let spec = |r: Value, field: &str, to: Value| with(r, &format!("/spec/{field}"), to);
    let mut deleting = unplaced();
    deleting["metadata"]["deletionTimestamp"] = json!("2026-12-31T16:00:00Z");
    let volumes = [
        (
            "strict",
            "/spec/dataLocality",
            "strict-local",
            "only on a detached volume",
        ),
        ("detached", "/status/state", "detached", "state detached"),
        (
            "degraded",
            "/status/robustness",
            "degraded",
            "robustness degraded",
        ),
        (
            "migrating",
            "/spec/migrationNodeID",
            "w-2",
            "migrating true",
        ),
        (
            "still-migrating",
            "/status/currentMigrationNodeID",
            "w-2",
            "migrating true",
        ),
    ];
    let rosters = [
        (
            "rebuilding",
            vec![healthy(), spec(unplaced(), "nodeID", json!("w-4"))],
            "neither healthy nor unplaced",
        ),
        (
            "failed",
            vec![
                healthy(),
                spec(unplaced(), "failedAt", json!("2026-12-31T16:00:00Z")),
            ],
            "(failed)",
        ),
        ("deleting", vec![healthy(), deleting], "(being deleted)"),
        // Longhorn deletes at once only the ones bound to a node.
        (
            "unbound",
            vec![healthy(), spec(unplaced(), "hardNodeAffinity", json!(""))],
            "neither healthy nor unplaced",
        ),
        (
            "inactive",
            vec![spec(healthy(), "active", json!(false))],
            "neither healthy nor unplaced",
        ),
        ("none-healthy", vec![unplaced()], "has 0 healthy"),
        (
            "evicting",
            vec![
                spec(healthy(), "evictionRequested", json!(true)),
                unplaced(),
            ],
            "asked to leave",
        ),
    ];
    let cases = volumes
        .into_iter()
        .map(|(n, at, to, words)| (n, with(volume(), at, json!(to)), None, words))
        .chain(
            rosters
                .into_iter()
                .map(|(n, r, words)| (n, volume(), Some(r), words)),
        );
    for (name, v, roster, words) in cases {
        let f = Fixture::new(&format!("data-locality-{name}"));
        f.put("volume.json", v);
        if let Some(rows) = roster {
            f.put("replicas.json", items(rows));
        }
        let o = f.run(&["--plan", VOL]);
        assert_eq!(o.status.code(), Some(78), "{name}: {}", text(&o));
        assert!(text(&o).contains(words), "{name}: {}", text(&o));
    }
}

#[test]
fn a_plan_that_no_longer_holds_patches_nothing() {
    let f = Fixture::new("data-locality-moved");
    let (hash, _) = f.plan();
    f.put("replicas.json", items(vec![healthy()]));
    let o = f.run(&[VOL, &hash]);
    assert_eq!(o.status.code(), Some(78), "{}", text(&o));
    assert!(text(&o).contains("nothing was patched"));
    assert!(!f.argv().contains("patch"));
}

#[test]
fn a_write_that_is_refused_or_unanswered_says_which() {
    // One thing the plan was read under moves between the read and the
    // patch: another writer raises the count, a migration starts (review
    // a3b6feed, F1), or the volume stops being attached or healthy. The
    // write itself must refuse; the read-back is too late.
    for (name, at, to, moved) in [
        (
            "count",
            "/spec/numberOfReplicas",
            json!(2),
            "spec.numberOfReplicas 1 -> 2",
        ),
        (
            "migrating",
            "/spec/migrationNodeID",
            json!("w-2"),
            "spec.migrationNodeID \"\" -> \"w-2\"",
        ),
        (
            "still-migrating",
            "/status/currentMigrationNodeID",
            json!("w-2"),
            "status.currentMigrationNodeID \"\" -> \"w-2\"",
        ),
        (
            "detaching",
            "/status/state",
            json!("detaching"),
            "status.state \"attached\" -> \"detaching\"",
        ),
        (
            "degraded",
            "/status/robustness",
            json!("degraded"),
            "status.robustness \"healthy\" -> \"degraded\"",
        ),
    ] {
        let f = Fixture::new(&format!("data-locality-raced-{name}"));
        let (hash, _) = f.plan();
        f.put("race.json", with(volume(), at, to));
        let o = f.run(&[VOL, &hash]);
        let out = text(&o);
        assert_eq!(f.locality(), json!("best-effort"), "{name}: {out}");
        assert_eq!(o.status.code(), Some(1), "{name}: {out}");
        assert!(out.contains("REFUSED the compare-and-set"), "{name}: {out}");
        assert!(out.contains(moved), "{name}: {out}");
    }

    let f = Fixture::new("data-locality-silent");
    let (hash, _) = f.plan();
    write_file(&f.0.join("silent"), "");
    let o = f.run(&[VOL, &hash]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(text(&o).contains("outcome is UNKNOWN"), "{}", text(&o));
}

#[test]
fn success_is_the_signed_healthy_replicas_alone() {
    let other = with(
        healthy(),
        "/metadata/name",
        json!(format!("{VOL}-r-00000000")),
    );
    let gone_bad = with(healthy(), "/spec/failedAt", json!("2026-12-31T16:00:00Z"));
    for (name, after, words) in [
        ("kept", vec![healthy(), unplaced()], "r-57afe3cd (unplaced)"),
        ("swapped", vec![other], "r-00000000 (healthy)"),
        ("lost", vec![gone_bad], "r-26284344 (failed)"),
    ] {
        let f = Fixture::new(&format!("data-locality-after-{name}"));
        f.put("after.json", items(after));
        let (hash, _) = f.plan();
        let o = f.run(&[VOL, &hash]);
        assert_eq!(o.status.code(), Some(1), "{name}: {}", text(&o));
        let out = text(&o);
        assert!(out.contains("its effect is NOT proven"), "{name}: {out}");
        assert!(out.contains(words), "{name}: {out}");
        assert_eq!(effect_lines(&out), 0, "{name}: {out}");
        assert!(!f.argv().contains("delete"), "{name}: {}", f.argv());
    }
}

/// A migration that starts once the write was accepted is not what the
/// plan said would stand, so the run does not call it done.
#[test]
fn a_volume_that_starts_migrating_after_the_write_is_not_called_done() {
    let f = Fixture::new("data-locality-migrates-after");
    f.put("later.json", json!({"spec":{"migrationNodeID":"w-2"}}));
    let (hash, _) = f.plan();
    let o = f.run(&[VOL, &hash]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(
        out.contains("its effect is NOT proven") && out.contains("migrating true"),
        "{out}"
    );
    assert_eq!(effect_lines(&out), 0, "{out}");
}

#[test]
fn an_unreadable_volume_is_cannot_answer_never_a_plan() {
    let f = Fixture::new("data-locality-unread");
    f.put(
        "volume.json",
        with(volume(), "/status/robustness", Value::Null),
    );
    let o = f.run(&["--plan", VOL]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(text(&o).contains("CANNOT ANSWER"), "{}", text(&o));
}
