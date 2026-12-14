//! Exercise the signed volume-placement door (backlog e24e0dfb) through the
//! real ops wrapper: plan, approved patch, read-back, and the refusals that
//! keep a rule from stranding a rebuild or applying an unsigned change.
use boss_testing::{repo_root, scratch_dir, write_exec, write_file};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Output};

const SCRIPT: &str = "infra/forge/volume-placement.sh";
const VOL: &str = "pvc-93e11a6e-6999-41a8-9df3-622f36b7ff56";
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
'get nodes.longhorn.io') cat "$STUB_STATE/nodes.json";;
'get settings.longhorn.io') cat "$STUB_STATE/setting-$3.json";;
'patch volumes.longhorn.io')
    while [ $# -gt 0 ]; do [ "$1" = -p ] && p="$2"; shift; done
    printf '%s' "$p" > "$STUB_STATE/patch"
    # A writer that lands between the door's last read and its patch.
    [ -f "$STUB_STATE/race.json" ] && mv "$STUB_STATE/race.json" "$STUB_STATE/volume.json"
    # The connection drops before any answer, and the volume no longer reads.
    if [ -f "$STUB_STATE/lost" ]; then printf 'not json' > "$STUB_STATE/volume.json"; echo 'unexpected EOF' >&2; exit 1; fi
    # No definite answer, and the volume still reads as it was.
    if [ -f "$STUB_STATE/no-answer" ]; then cat "$STUB_STATE/no-answer" >&2; exit 1; fi
    jq -e --argjson p "$p" '. as $v | all($p[] | select(.op == "test");
        (.path | ltrimstr("/") | split("/")) as $at | ($v | getpath($at)) == .value)' "$STUB_STATE/volume.json" >/dev/null \
        || { echo 'The request is invalid: the server rejected our request due to an error in our request' >&2; exit 1; }
    jq --argjson p "$p" 'reduce ($p[] | select(.op == "replace" or .op == "add")) as $o (.;
        setpath($o.path | ltrimstr("/") | split("/"); $o.value))' "$STUB_STATE/volume.json" > "$STUB_STATE/new.json"
    mv "$STUB_STATE/new.json" "$STUB_STATE/volume.json"
    # Accepted, then the volume stops reading back.
    [ -f "$STUB_STATE/unreadable" ] && printf 'not json' > "$STUB_STATE/volume.json"
    # Accepted, then another writer sets a different rule.
    [ -f "$STUB_STATE/drift.json" ] && mv "$STUB_STATE/drift.json" "$STUB_STATE/volume.json"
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
                    .unwrap()
                    .status
                    .success()
            );
        }
        let f = Self(scratch_dir(name));
        std::fs::create_dir_all(f.0.join("bin")).unwrap();
        write_exec(&f.0.join("bin/sudo"), STUB);
        // pgdata-postgres-0 as it stood on 2026-12-04 after the lowering:
        // one copy on w-3's u-postgres, one on w-4's default disk, no rule.
        f.put("volume.json", f.volume_as_read());
        f.replicas("w-4", "uuid-w4-default");
        f.put("nodes.json", Self::nodes());
        for (s, v) in [
            ("allow-empty-disk-selector-volume", "false"),
            ("allow-empty-node-selector-volume", "false"),
            ("replica-soft-anti-affinity", "false"),
            ("replica-disk-soft-anti-affinity", "true"),
            ("replica-zone-soft-anti-affinity", "true"),
        ] {
            f.setting(s, v);
        }
        f
    }
    fn volume_as_read(&self) -> Value {
        json!({"metadata":{"name":VOL,"uid":"vol-uid","resourceVersion":"41"},"spec":{
            "numberOfReplicas":2,"diskSelector":[],"nodeSelector":[],
            "replicaSoftAntiAffinity":"ignored","replicaDiskSoftAntiAffinity":"ignored"}})
    }
    /// Both nodes Ready and Schedulable, every disk registered and
    /// schedulable, as Longhorn v1beta2 reports them (conditions as lists).
    fn nodes() -> Value {
        let ok = json!([{"type":"Ready","status":"True"},{"type":"Schedulable","status":"True"}]);
        let disk = |uuid: &str, free: u64| {
            json!({"diskUUID":uuid,"storageAvailable":free,
                   "conditions":[{"type":"Ready","status":"True"},{"type":"Schedulable","status":"True"}]})
        };
        json!({"items":[
            {"metadata":{"name":"w-3"},"spec":{"allowScheduling":true,"tags":[],"disks":{
                "default-disk-0814":{"path":"/var/lib/longhorn","allowScheduling":true,"tags":[]},
                "u-postgres":{"path":"/var/mnt/postgres","allowScheduling":true,"tags":["durable","postgres"]},
                "u-data":{"path":"/var/mnt/data","allowScheduling":true,"tags":["durable"]}}},
             "status":{"conditions":ok,"diskStatus":{
                "default-disk-0814":disk("uuid-w3-default",1),
                "u-postgres":disk("uuid-w3-postgres",2),
                "u-data":disk("uuid-w3-data",3)}}},
            {"metadata":{"name":"w-4"},"spec":{"allowScheduling":true,"tags":["dev-build"],"disks":{
                "default-disk-1030":{"path":"/var/lib/longhorn","allowScheduling":true,"tags":[]}}},
             "status":{"conditions":ok,"diskStatus":{"default-disk-1030":disk("uuid-w4-default",4)}}}
        ]})
    }
    /// The fixture's nodes with one value set at a JSON pointer (a new key
    /// is added to its object).
    fn nodes_with(&self, pointer: &str, value: Value) {
        let mut n = Self::nodes();
        let (parent, key) = pointer.rsplit_once('/').unwrap();
        match n.pointer_mut(parent).unwrap() {
            Value::Array(a) => a[key.parse::<usize>().unwrap()] = value,
            Value::Object(o) => {
                o.insert(key.to_owned(), value);
            }
            other => panic!("{parent} is not a container: {other}"),
        }
        self.put("nodes.json", n);
    }
    fn setting(&self, name: &str, value: &str) {
        self.put(
            &format!("setting-{name}.json"),
            json!({"metadata":{"name":name},"value":value}),
        );
    }
    fn approved(&self, rule: &[&str]) -> Output {
        let (hash, _) = self.plan(rule);
        let mut args = vec![VOL];
        args.extend_from_slice(rule);
        args.push(&hash);
        self.run(&args)
    }
    fn put(&self, name: &str, value: Value) {
        write_file(&self.0.join(name), &value.to_string());
    }
    fn replicas(&self, second_node: &str, second_disk: &str) {
        self.put(
            "replicas.json",
            json!({"items":[
                {"metadata":{"name":format!("{VOL}-r-d1d689a5")},"spec":{"nodeID":"w-3","diskID":"uuid-w3-postgres"}},
                {"metadata":{"name":format!("{VOL}-r-161d1420")},"spec":{"nodeID":second_node,"diskID":second_disk}}
            ]}),
        );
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
            .env("BOSS_VOLUME_PLACEMENT_WAIT_S", "0")
            .output()
            .unwrap()
    }
    /// Render a plan as the ops runner does (infra/ops/ops-runner.sh
    /// render): stdout is the plan byte for byte, and the `plan-sha256:`
    /// line on stderr must name the hash of ALL of it, or the runner
    /// refuses the plan. Every plan a test renders crosses that check, and
    /// the hash returned (and approved) is the one of the bytes, not the
    /// script's own claim.
    fn plan(&self, rule: &[&str]) -> (String, String) {
        let mut args = vec!["--plan", VOL];
        args.extend_from_slice(rule);
        let o = self.run(&args);
        assert!(o.status.success(), "{o:?}");
        let said = String::from_utf8_lossy(&o.stderr)
            .lines()
            .filter_map(|s| s.strip_prefix("plan-sha256: ").map(str::to_owned))
            .next_back()
            .expect("the plan names its hash on stderr");
        let bytes = sha256_hex(&o.stdout);
        assert_eq!(
            said,
            bytes,
            "the declared hash must be the hash of every stdout byte; stdout was:\n{}",
            String::from_utf8_lossy(&o.stdout)
        );
        (bytes, String::from_utf8(o.stdout).unwrap())
    }
    fn patched(&self) -> bool {
        std::fs::read_to_string(self.0.join("argv"))
            .unwrap_or_default()
            .contains("patch ")
    }
    fn volume(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.0.join("volume.json")).unwrap()).unwrap()
    }
}

/// sha256 of some bytes, by the same `sha256sum` the runner runs.
fn sha256_hex(bytes: &[u8]) -> String {
    let mut child = Command::new("sha256sum")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    boss_testing::feed_stdin(&mut child, bytes);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()[..64].to_owned()
}

fn refused(o: &Output, words: &str) {
    assert_eq!(o.status.code(), Some(78), "{o:?}");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains(words), "expected {words:?} in {err}");
}

#[test]
fn an_approved_rule_is_patched_read_back_and_cannot_run_twice() {
    let f = Fixture::new("placement-approved");
    let rule = ["durable", "enabled", "disabled"];
    let (hash, plan) = f.plan(&rule);
    assert!(!f.patched(), "a plan writes nothing");
    // The plan names the copy the rule strands and the disks it admits.
    assert!(
        plan.contains(&format!(
            "{VOL}-r-161d1420 on w-4 disk default-disk-1030: NOT admitted"
        )),
        "{plan}"
    );
    assert!(plan.contains(&format!(
        "{VOL}-r-d1d689a5 on w-3 disk u-postgres: admitted"
    )));
    assert!(plan.contains("w-3/u-data uuid uuid-w3-data"));
    assert!(plan.contains("w-3/u-postgres uuid uuid-w3-postgres"));
    assert!(plan.contains("places: 2 (distinct disks) for 2 replicas"));

    let mut args = vec![VOL];
    args.extend_from_slice(&rule);
    args.push(&hash);
    let o = f.run(&args);
    assert!(o.status.success(), "{o:?}");
    let v = f.volume();
    assert_eq!(v["spec"]["diskSelector"], json!(["durable"]));
    assert_eq!(v["spec"]["replicaSoftAntiAffinity"], "enabled");
    assert_eq!(v["spec"]["replicaDiskSoftAntiAffinity"], "disabled");
    // One compare-and-set: the volume's identity and every spec field the
    // plan signs, by its value as read — an absent one as null, which
    // holds only while the key stays absent — and never the
    // resourceVersion a status write moves (backlog 4a47b5dd).
    let patch: Value =
        serde_json::from_str(&std::fs::read_to_string(f.0.join("patch")).unwrap()).unwrap();
    let tested: Vec<(&str, &Value)> = patch
        .as_array()
        .unwrap()
        .iter()
        .filter(|op| op["op"] == "test")
        .map(|op| (op["path"].as_str().unwrap(), &op["value"]))
        .collect();
    assert_eq!(
        tested,
        vec![
            ("/metadata/uid", &json!("vol-uid")),
            ("/spec/numberOfReplicas", &json!(2)),
            ("/spec/nodeSelector", &json!([])),
            ("/spec/replicaZoneSoftAntiAffinity", &Value::Null),
            ("/spec/dataEngine", &Value::Null),
            ("/spec/backingImage", &Value::Null),
            ("/spec/diskSelector", &json!([])),
            ("/spec/replicaSoftAntiAffinity", &json!("ignored")),
            ("/spec/replicaDiskSoftAntiAffinity", &json!("ignored")),
        ]
    );

    let verb: Value = serde_json::from_str(
        &std::fs::read_to_string(repo_root().join("infra/ops/verbs/set-volume-placement.json"))
            .unwrap(),
    )
    .unwrap();
    let effect = regex::Regex::new(verb["effect"].as_str().unwrap()).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter(|line| effect.is_match(line))
            .count(),
        1,
        "{o:?}"
    );

    let replay = f.run(&args);
    refused(&replay, "an applied plan cannot run twice");
}

#[test]
fn a_rule_that_would_strand_a_rebuild_is_refused() {
    let f = Fixture::new("placement-strand");
    // Same-node copies refused: w-3 is the one node with a durable disk,
    // so two replicas have one place between them.
    let o = f.run(&["--plan", VOL, "durable", "disabled", "ignored"]);
    refused(&o, "1 place(s) (distinct nodes) for 2 replicas");
    // A tag no disk holds admits nothing.
    let o = f.run(&["--plan", VOL, "scratch", "enabled", "disabled"]);
    refused(&o, "0 place(s)");
    assert!(!f.patched());
}

#[test]
fn a_disk_longhorn_cannot_schedule_to_is_not_a_place() {
    let rule = ["--plan", VOL, "durable", "enabled", "disabled"];
    // u-data still registering: no diskStatus, so no UUID and no condition.
    let f = Fixture::new("placement-unregistered");
    f.nodes_with("/items/0/status/diskStatus/u-data", Value::Null);
    refused(&f.run(&rule), "1 place(s) (distinct disks) for 2 replicas");
    // u-data registered but not reporting Schedulable True.
    let f = Fixture::new("placement-disk-unschedulable");
    f.nodes_with(
        "/items/0/status/diskStatus/u-data/conditions/1/status",
        json!("False"),
    );
    refused(&f.run(&rule), "1 place(s) (distinct disks) for 2 replicas");
    // w-3 itself not Ready: none of its disks is a place.
    let f = Fixture::new("placement-node-not-ready");
    f.nodes_with("/items/0/status/conditions/0/status", json!("Unknown"));
    refused(&f.run(&rule), "0 place(s)");
    // w-3 with an eviction requested, and with no conditions reported at all.
    let f = Fixture::new("placement-node-evicting");
    f.nodes_with("/items/0/spec/evictionRequested", json!(true));
    refused(&f.run(&rule), "0 place(s)");
    let f = Fixture::new("placement-node-unreported");
    f.nodes_with("/items/0/status/conditions", json!([]));
    refused(&f.run(&rule), "0 place(s)");
    assert!(!f.patched());
}

/// Review 27580e6a: a disk that holds a replica and matches the new rule's
/// tags, but that the scheduler would skip, gets ONE answer in the signed
/// plan. It is not admitted, the replica line says so and why, and the
/// plan still renders when other disks give the replicas their places.
#[test]
fn a_replicas_disk_the_scheduler_would_skip_is_not_called_admitted() {
    let f = Fixture::new("placement-replica-disk-skipped");
    // A third durable disk on w-3, eligible; u-postgres (which holds
    // replica d1d689a5) reports Schedulable False.
    let mut n = Fixture::nodes();
    n["items"][0]["spec"]["disks"]["u-spare"] =
        json!({"path":"/var/mnt/spare","allowScheduling":true,"tags":["durable"]});
    n["items"][0]["status"]["diskStatus"]["u-spare"] = json!({"diskUUID":"uuid-w3-spare",
        "storageAvailable":5,
        "conditions":[{"type":"Ready","status":"True"},{"type":"Schedulable","status":"True"}]});
    n["items"][0]["status"]["diskStatus"]["u-postgres"]["conditions"][1]["status"] = json!("False");
    f.put("nodes.json", n);
    // Same-node copies allowed, same-disk copies refused: u-data and
    // u-spare are the two places.
    let (_, plan) = f.plan(&["durable", "enabled", "disabled"]);
    let line = plan
        .lines()
        .find(|l| l.starts_with(&format!("{VOL}-r-d1d689a5 ")))
        .expect("the replica on u-postgres has a line");
    assert!(!line.ends_with(": admitted"), "{line}");
    assert!(line.contains("NOT admitted"), "{line}");
    assert!(line.contains("the scheduler would skip"), "{line}");
    assert!(line.contains("Schedulable is False"), "{line}");
    assert!(
        plan.contains("places: 2 (distinct disks) for 2 replicas"),
        "{plan}"
    );
    assert!(
        plan.contains("w-3/u-postgres: Schedulable is False"),
        "{plan}"
    );
    assert!(
        !plan.contains("w-3/u-postgres uuid"),
        "u-postgres is not an admitted disk: {plan}"
    );
}

#[test]
fn an_empty_node_selector_counts_a_tagged_node_only_when_longhorn_allows_it() {
    // No disk tags, copies on distinct nodes: w-3 and w-4 each have an
    // untagged disk, but w-4 carries the node tag dev-build.
    let rule = ["none", "disabled", "ignored"];
    let f = Fixture::new("placement-node-tags");
    f.put("volume.json", {
        let mut v = f.volume_as_read();
        v["spec"]["diskSelector"] = json!(["durable"]);
        v
    });
    let mut args = vec!["--plan", VOL];
    args.extend_from_slice(&rule);
    refused(&f.run(&args), "1 place(s) (distinct nodes) for 2 replicas");
    f.setting("allow-empty-node-selector-volume", "true");
    let (_, plan) = f.plan(&rule);
    assert!(
        plan.contains("places: 2 (distinct nodes) for 2 replicas"),
        "{plan}"
    );
}

#[test]
fn same_zone_copies_refused_count_zones() {
    let f = Fixture::new("placement-zones");
    f.setting("replica-zone-soft-anti-affinity", "false");
    // Both durable disks are on w-3, which carries no zone label.
    refused(
        &f.run(&["--plan", VOL, "durable", "enabled", "disabled"]),
        "1 place(s) (distinct zones) for 2 replicas",
    );
    // The volume's own enabled overrides the setting.
    f.put("volume.json", {
        let mut v = f.volume_as_read();
        v["spec"]["replicaZoneSoftAntiAffinity"] = json!("enabled");
        v
    });
    let (_, plan) = f.plan(&["durable", "enabled", "disabled"]);
    assert!(plan.contains("replicaZoneSoftAntiAffinity: enabled (same-zone copies allowed)"));
    assert!(plan.contains(
        "w-3/u-data uuid uuid-w3-data type filesystem tags [\"durable\"] zone unlabelled"
    ));
}

#[test]
fn a_change_after_the_signed_recheck_patches_nothing() {
    let f = Fixture::new("placement-race");
    // After the door's last read, another writer raises the copy count.
    f.put("race.json", {
        let mut v = f.volume_as_read();
        v["metadata"]["resourceVersion"] = json!("42");
        v["spec"]["numberOfReplicas"] = json!(3);
        v
    });
    let o = f.approved(&["durable", "enabled", "disabled"]);
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    let err = String::from_utf8_lossy(&o.stderr);
    // A definite refusal, read back as the old rule: what was observed,
    // and no claim about what anything else did to the volume.
    assert!(err.contains("the server REFUSED"), "{err}");
    assert!(err.contains("its old rule"), "{err}");
    assert!(err.contains("this approval did not change it"), "{err}");
    assert!(!err.contains("nothing changed"), "{err}");
    // Read again, the refusal names the signed field that moved (4a47b5dd).
    assert!(
        err.contains(
            "signed field(s) moved between the plan read and this one: spec.numberOfReplicas 2 -> 3"
        ),
        "{err}"
    );
    assert_eq!(f.volume()["spec"]["diskSelector"], json!([]));
}

// Backlog 4a47b5dd (2026-12-08): a status write after the door's last read
// moves the resourceVersion and nothing the plan signed. The patch tested
// that version and refused the signed rule; it tests the signed fields now.
#[test]
fn a_status_write_after_the_signed_recheck_does_not_refuse_the_rule() {
    let f = Fixture::new("placement-churn");
    f.put("race.json", {
        let mut v = f.volume_as_read();
        v["metadata"]["resourceVersion"] = json!("42");
        v["status"] = json!({"robustness": "healthy", "actualSize": 123});
        v
    });
    let o = f.approved(&["durable", "enabled", "disabled"]);
    assert!(o.status.success(), "{o:?}");
    assert_eq!(f.volume()["spec"]["diskSelector"], json!(["durable"]));
}

#[test]
fn the_plan_on_stdout_is_exactly_the_bytes_its_hash_names() {
    // Fixture::plan holds every rendered plan to the runner's contract;
    // here, what that contract keeps OUT of stdout.
    let f = Fixture::new("placement-stdout");
    let mut args = vec!["--plan", VOL, "durable", "enabled", "disabled"];
    let o = f.run(&args);
    assert!(o.status.success(), "{o:?}");
    let (out, err) = (
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr),
    );
    // Free space moves while a person reads: shown, on stderr, unsigned.
    assert!(err.contains("== free space (not signed"), "{err}");
    assert!(err.contains("w-3/u-data: storageAvailable 3"), "{err}");
    assert!(!out.contains("storageAvailable"), "{out}");
    assert!(!out.contains("plan-sha256"), "{out}");
    // The plan says, in its signed bytes, what it does not judge.
    assert!(out.contains("not judged: free space and size"), "{out}");
    // And the hash the runner would sign opens the write.
    let (hash, _) = f.plan(&args[2..]);
    args.remove(0);
    args.push(&hash);
    let o = f.run(&args);
    assert!(o.status.success(), "{o:?}");
}

#[test]
fn a_disk_whose_type_does_not_serve_the_volumes_engine_is_not_a_place() {
    let rule = ["--plan", VOL, "durable", "enabled", "disabled"];
    // A v1 volume: a block disk is no place, and the refusal says why.
    let f = Fixture::new("placement-block-disk");
    f.nodes_with("/items/0/spec/disks/u-data/diskType", json!("block"));
    let o = f.run(&rule);
    refused(&o, "1 place(s) (distinct disks) for 2 replicas");
    refused(
        &o,
        "w-3/u-data (disk type block does not serve a v1 volume)",
    );
    // A v2 volume: every filesystem disk is no place.
    let f = Fixture::new("placement-v2");
    f.put("volume.json", {
        let mut v = f.volume_as_read();
        v["spec"]["dataEngine"] = json!("v2");
        v
    });
    refused(&f.run(&rule), "0 place(s)");
    // The engine and each admitted disk's type are signed.
    let f = Fixture::new("placement-types-signed");
    let (_, plan) = f.plan(&rule[2..]);
    assert!(plan.contains("dataEngine v1"), "{plan}");
    assert!(
        plan.contains("w-3/u-data uuid uuid-w3-data type filesystem"),
        "{plan}"
    );
    // A skipped disk is named in the signed bytes with its reason.
    let f = Fixture::new("placement-skipped-signed");
    f.nodes_with("/items/0/spec/disks/u-data/allowScheduling", json!(false));
    let o = f.run(&["--plan", VOL, "durable", "enabled", "enabled"]);
    assert!(o.status.success(), "{o:?}");
    assert!(
        String::from_utf8_lossy(&o.stdout).contains("w-3/u-data: allowScheduling is false"),
        "{o:?}"
    );
    assert!(!f.patched());
}

#[test]
fn a_volume_this_door_cannot_judge_is_refused_or_unread() {
    let rule = ["--plan", VOL, "durable", "enabled", "disabled"];
    // A backing image adds disk constraints this door does not judge.
    let f = Fixture::new("placement-backing-image");
    f.put("volume.json", {
        let mut v = f.volume_as_read();
        v["spec"]["backingImage"] = json!("debian-12");
        v
    });
    refused(&f.run(&rule), "backing image debian-12");
    // An engine it does not know is not read as v1.
    let f = Fixture::new("placement-unknown-engine");
    f.put("volume.json", {
        let mut v = f.volume_as_read();
        v["spec"]["dataEngine"] = json!("v3");
        v
    });
    let o = f.run(&rule);
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("CANNOT ANSWER"),
        "{o:?}"
    );
    assert!(!f.patched());
}

#[test]
fn a_patch_with_no_definite_answer_is_unknown_whatever_reads_back() {
    let rule = ["durable", "enabled", "disabled"];
    for (name, answer) in [
        ("placement-eof", "unexpected EOF"),
        (
            "placement-server-timeout",
            "Error from server (Timeout): the server was unable to return a response in the time allotted, but may still be processing the request",
        ),
    ] {
        let f = Fixture::new(name);
        write_file(&f.0.join("no-answer"), answer);
        let o = f.approved(&rule);
        assert_eq!(o.status.code(), Some(1), "{o:?}");
        let err = String::from_utf8_lossy(&o.stderr);
        // The old rule reads back, and still nothing is claimed.
        assert!(err.contains("outcome is UNKNOWN"), "{err}");
        assert!(err.contains("no definite answer"), "{err}");
        assert!(err.contains("its old rule"), "{err}");
        assert!(err.contains("before any fresh approval"), "{err}");
        assert!(!err.contains("REFUSED"), "{err}");
        assert!(!err.contains("did not change"), "{err}");
    }
}

#[test]
fn an_acknowledged_patch_that_reads_back_another_rule_is_not_proven() {
    let f = Fixture::new("placement-drift");
    f.put("drift.json", {
        let mut v = f.volume_as_read();
        v["metadata"]["resourceVersion"] = json!("43");
        v["spec"]["diskSelector"] = json!(["scratch"]);
        v
    });
    let o = f.approved(&["durable", "enabled", "disabled"]);
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(
        err.contains("ACKNOWLEDGED but its read-back is NOT proven"),
        "{err}"
    );
    assert!(err.contains("not the approved"), "{err}");
    assert!(err.contains("before any fresh approval"), "{err}");
    assert!(!err.contains("the patch stands"), "{err}");
}

#[test]
fn after_the_patch_is_sent_a_failure_says_what_it_may_have_left() {
    let rule = ["durable", "enabled", "disabled"];
    // Accepted, then the read-back fails: not the pre-write "cannot answer".
    let f = Fixture::new("placement-unproven");
    write_file(&f.0.join("unreadable"), "");
    let o = f.approved(&rule);
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(
        err.contains("ACKNOWLEDGED but its read-back is NOT proven"),
        "{err}"
    );
    assert!(err.contains("before any fresh approval"), "{err}");
    assert!(!err.contains("CANNOT ANSWER"), "{err}");
    // The connection drops and the volume cannot be read: outcome unknown.
    let f = Fixture::new("placement-lost");
    write_file(&f.0.join("lost"), "");
    let o = f.approved(&rule);
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("outcome is UNKNOWN"), "{err}");
    assert!(err.contains("before any fresh approval"), "{err}");
}

#[test]
fn a_plan_made_stale_by_a_replica_change_patches_nothing() {
    let f = Fixture::new("placement-stale");
    let rule = ["durable", "enabled", "disabled"];
    let (hash, _) = f.plan(&rule);
    // The w-4 copy is rebuilt on w-3's u-data before the passkey.
    f.replicas("w-3", "uuid-w3-data");
    let mut args = vec![VOL];
    args.extend_from_slice(&rule);
    args.push(&hash);
    refused(&f.run(&args), "not signed plan");
    assert!(!f.patched());
}

#[test]
fn a_selector_is_spelled_once_from_the_disk_tag_vocabulary() {
    let f = Fixture::new("placement-spelling");
    refused(
        &f.run(&["--plan", VOL, "postgres,durable", "enabled", "disabled"]),
        "spell the selector sorted",
    );
    refused(
        &f.run(&["--plan", VOL, "fast", "enabled", "disabled"]),
        "'fast' is not a disk tag",
    );
    refused(
        &f.run(&["--plan", VOL, "durable", "sometimes", "disabled"]),
        "enabled, disabled or ignored",
    );
    assert!(!f.patched());
}
