//! The signed nodeSelector door (backlog e4fdfd80, slice 2): the
//! read-only `plan-a-volume-node-selector`
//! (`infra/forge/volume-node-selector.sh --plan`) and the passkey-approved
//! `set-volume-node-selector`, through the real script with a stubbed
//! kubectl door.
//!
//! WHY. Plan A step 4 (a4f981e4) raises pgdata (pvc-93e11a6e) to three
//! copies and retires w-4's. The raise (packet 7175b086) was refused: the
//! volume has no nodeSelector while w-1, w-2 and w-4 carry tags, so its
//! placement reads the global allow-empty-node-selector-volume, which a
//! volume patch cannot test (review 6cb8e17b). On origin/main 3b3c7e09a1
//! set-volume-placement TESTS spec.nodeSelector and never sets it.
//!
//! THE BOUND each test pins: the selector is node tags from the node-tag
//! door's vocabulary, spelled once; it differs from the volume's now; the
//! rule it makes (the volume's own diskSelector and anti-affinity, the
//! wanted nodeSelector) is judged by the shared lh_admits, and it is
//! REFUSED unless Longhorn has at least numberOfReplicas healthy places
//! under it; the write is one compare-and-set patch, and is read back.
use boss_testing::{repo_root, scratch_dir, write_exec, write_file};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Output};

const SCRIPT: &str = "infra/forge/volume-node-selector.sh";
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
    jq -e --argjson p "$p" '. as $v | all($p[] | select(.op == "test");
        (.path | ltrimstr("/") | split("/")) as $at | ($v | getpath($at)) == .value)' "$STUB_STATE/volume.json" >/dev/null \
        || { echo 'The request is invalid: the server rejected our request due to an error in our request' >&2; exit 1; }
    jq --argjson p "$p" 'reduce ($p[] | select(.op == "replace" or .op == "add")) as $o (.;
        setpath($o.path | ltrimstr("/") | split("/"); $o.value))' "$STUB_STATE/volume.json" > "$STUB_STATE/new.json"
    mv "$STUB_STATE/new.json" "$STUB_STATE/volume.json"
    # Accepted, then another writer sets a different selector.
    [ -f "$STUB_STATE/drift.json" ] && mv "$STUB_STATE/drift.json" "$STUB_STATE/volume.json"
    echo patched;;
*) echo "unexpected: $*" >&2; exit 2;;
esac
"#;

struct Fixture(PathBuf);
impl Fixture {
    /// pgdata as plan A step 4 finds it: diskSelector [durable], copies
    /// on w-3's u-postgres and w-4's default disk, same-node copies
    /// allowed and same-disk copies refused, no nodeSelector; and w-3
    /// tagged durable (slice 1's door, approved first).
    fn new(name: &str) -> Self {
        for tool in ["jq", "sha256sum"] {
            assert!(
                Command::new(tool)
                    .arg("--version")
                    .output()
                    .is_ok_and(|o| o.status.success()),
                "volume_node_selector_sh: no {tool} — a trust-boundary test that cannot run must fail"
            );
        }
        let f = Self(scratch_dir(name));
        std::fs::create_dir_all(f.0.join("bin")).unwrap();
        write_exec(&f.0.join("bin/sudo"), STUB);
        f.put("volume.json", Self::volume());
        f.put(
            "replicas.json",
            json!({"items":[
                {"metadata":{"name":format!("{VOL}-r-d1d689a5")},"spec":{"nodeID":"w-3","diskID":"uuid-w3-postgres"}},
                {"metadata":{"name":format!("{VOL}-r-161d1420")},"spec":{"nodeID":"w-4","diskID":"uuid-w4-default"}}
            ]}),
        );
        f.put("nodes.json", Self::nodes(json!(["durable"])));
        for (s, v) in [
            ("allow-empty-disk-selector-volume", "true"),
            ("allow-empty-node-selector-volume", "true"),
            ("replica-soft-anti-affinity", "false"),
            ("replica-disk-soft-anti-affinity", "true"),
            ("replica-zone-soft-anti-affinity", "true"),
        ] {
            f.put(
                &format!("setting-{s}.json"),
                json!({"metadata":{"name":s},"value":v}),
            );
        }
        f
    }
    fn volume() -> Value {
        json!({"metadata":{"name":VOL,"uid":"vol-uid","resourceVersion":"41"},"spec":{
            "numberOfReplicas":2,"diskSelector":["durable"],"nodeSelector":[],
            "replicaSoftAntiAffinity":"enabled","replicaDiskSoftAntiAffinity":"disabled"}})
    }
    fn nodes(w3_tags: Value) -> Value {
        let ok = json!([{"type":"Ready","status":"True"},{"type":"Schedulable","status":"True"}]);
        let disk = |uuid: &str| {
            json!({"diskUUID":uuid,"storageAvailable":1,
                   "conditions":[{"type":"Ready","status":"True"},{"type":"Schedulable","status":"True"}]})
        };
        json!({"items":[
            {"metadata":{"name":"w-3"},"spec":{"allowScheduling":true,"tags":w3_tags,"disks":{
                "default-disk-0814":{"path":"/var/lib/longhorn","allowScheduling":true,"tags":[]},
                "u-postgres":{"path":"/var/mnt/postgres","allowScheduling":true,"tags":["durable","postgres"]},
                "u-data":{"path":"/var/mnt/data","allowScheduling":true,"tags":["durable"]}}},
             "status":{"conditions":ok,"diskStatus":{
                "default-disk-0814":disk("uuid-w3-default"),
                "u-postgres":disk("uuid-w3-postgres"),
                "u-data":disk("uuid-w3-data")}}},
            {"metadata":{"name":"w-4"},"spec":{"allowScheduling":true,"tags":["dev-build"],"disks":{
                "default-disk-1030":{"path":"/var/lib/longhorn","allowScheduling":true,"tags":["durable"]}}},
             "status":{"conditions":ok,"diskStatus":{"default-disk-1030":disk("uuid-w4-default")}}}
        ]})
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
            .env("BOSS_VOLUME_NODE_SELECTOR_WAIT_S", "0")
            .output()
            .unwrap()
    }
    /// Render as the ops runner does: the `plan-sha256:` on stderr must
    /// be the hash of every stdout byte.
    fn plan(&self, sel: &str) -> (String, String) {
        let o = self.run(&["--plan", VOL, sel]);
        assert!(o.status.success(), "{o:?}");
        let said = String::from_utf8_lossy(&o.stderr)
            .lines()
            .filter_map(|s| s.strip_prefix("plan-sha256: ").map(str::to_owned))
            .next_back()
            .expect("the plan names its hash on stderr");
        assert_eq!(
            said,
            sha256_hex(&o.stdout),
            "the hash is of every stdout byte"
        );
        (said, String::from_utf8(o.stdout).unwrap())
    }
    fn patched(&self) -> bool {
        std::fs::read_to_string(self.0.join("argv"))
            .unwrap_or_default()
            .contains("patch ")
    }
    fn volume_now(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.0.join("volume.json")).unwrap()).unwrap()
    }
}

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

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn refused(o: &Output, words: &str) {
    assert_eq!(o.status.code(), Some(78), "{}", text(o));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains(words), "expected {words:?} in {err}");
}

fn verb(name: &str) -> Value {
    let p = repo_root().join(format!("infra/ops/verbs/{name}.json"));
    serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap()
}

fn effect_lines(out: &str) -> Vec<String> {
    let re = verb("set-volume-node-selector")["effect"]
        .as_str()
        .expect("set-volume-node-selector declares an `effect`")
        .to_string();
    out.lines()
        .filter(|l| {
            let o = Command::new("jq")
                .args(["-n", "--arg", "re", &re, "--arg", "l", l, "$l | test($re)"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&o.stdout).trim() == "true"
        })
        .map(str::to_string)
        .collect()
}

#[test]
fn an_approved_selector_is_patched_read_back_and_cannot_run_twice() {
    let f = Fixture::new("node-selector-approved");
    let (hash, plan) = f.plan("durable");
    assert!(!f.patched(), "a plan writes nothing");
    for want in [
        "plan: set-volume-node-selector",
        r#"nodeSelector: [] -> ["durable"]"#,
        r#"diskSelector: ["durable"] (kept)"#,
        "places: 2 (distinct disks) for 2 replicas",
        "w-3/u-postgres",
        "w-3/u-data",
        "r-161d1420 on w-4 disk default-disk-1030: NOT admitted",
    ] {
        assert!(plan.contains(want), "the plan says {want:?}:\n{plan}");
    }
    assert!(
        !plan.contains("w-4/default-disk-1030 uuid"),
        "w-4 carries no durable node tag: {plan}"
    );
    assert!(effect_lines(&plan).is_empty(), "{plan}");

    let o = f.run(&[VOL, "durable", &hash]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let patch: Value =
        serde_json::from_str(&std::fs::read_to_string(f.0.join("patch")).unwrap()).unwrap();
    // Every field the plan signs, by its value as read (an absent one as
    // null, which holds only while the key stays absent), and never the
    // resourceVersion that Longhorn's status writes move (4a47b5dd).
    let ops = patch.as_array().unwrap();
    assert!(
        !ops.iter().any(|p| p["path"] == "/metadata/resourceVersion"),
        "{patch}"
    );
    for path in [
        "/spec/replicaZoneSoftAntiAffinity",
        "/spec/dataEngine",
        "/spec/backingImage",
    ] {
        assert!(
            ops.iter()
                .any(|p| p["path"] == path && p["op"] == "test" && p["value"].is_null()),
            "absent {path} held absent in {patch}"
        );
    }
    for (path, op) in [
        ("/metadata/uid", "test"),
        ("/spec/numberOfReplicas", "test"),
        ("/spec/diskSelector", "test"),
        ("/spec/replicaSoftAntiAffinity", "test"),
        ("/spec/replicaDiskSoftAntiAffinity", "test"),
        ("/spec/nodeSelector", "test"),
        ("/spec/nodeSelector", "replace"),
    ] {
        assert!(
            patch
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["path"] == path && p["op"] == op),
            "{op} {path} in {patch}"
        );
    }
    let v = f.volume_now();
    assert_eq!(v["spec"]["nodeSelector"], json!(["durable"]));
    let mut was = Fixture::volume();
    was["spec"]["nodeSelector"] = json!(["durable"]);
    assert_eq!(v["spec"], was["spec"], "nothing else written");
    let hits = effect_lines(&out);
    assert_eq!(hits.len(), 1, "one effect line: {out}");
    assert!(
        hits[0].contains(r#"nodeSelector ["durable"] (was [])"#),
        "{hits:?}"
    );

    refused(&f.run(&[VOL, "durable", &hash]), "already");
}

#[test]
fn a_selector_no_healthy_node_satisfies_is_refused() {
    // No node carries durable: nothing admits the rule.
    let f = Fixture::new("node-selector-none-tagged");
    f.put("nodes.json", Fixture::nodes(json!([])));
    let o = f.run(&["--plan", VOL, "durable"]);
    refused(&o, "a rebuild would be stranded");
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("0 place(s)"),
        "{}",
        text(&o)
    );
    assert!(!f.patched());

    // w-3 carries durable but Longhorn does not read it Ready.
    let f = Fixture::new("node-selector-not-ready");
    let mut n = Fixture::nodes(json!(["durable"]));
    n["items"][0]["status"]["conditions"][0]["status"] = json!("False");
    f.put("nodes.json", n);
    refused(
        &f.run(&["--plan", VOL, "durable"]),
        "a rebuild would be stranded",
    );

    // Same-disk copies refused on w-3 alone and only one durable disk.
    let f = Fixture::new("node-selector-one-disk");
    let mut n = Fixture::nodes(json!(["durable"]));
    n["items"][0]["spec"]["disks"]["u-data"]["tags"] = json!([]);
    f.put("nodes.json", n);
    refused(&f.run(&["--plan", VOL, "durable"]), "1 place(s)");
    assert!(!f.patched());
}

#[test]
fn the_write_stops_for_the_passkey_and_runs_only_the_signed_plan() {
    let f = Fixture::new("node-selector-signed");
    refused(&f.run(&[VOL, "durable"]), "APPROVED");
    refused(&f.run(&[VOL, "durable", "abc"]), "64");
    refused(
        &f.run(&[VOL, "durable", &"0".repeat(64)]),
        "not signed plan",
    );
    assert!(!f.patched());

    // A replica moved between the signature and the apply: another plan.
    let (hash, _) = f.plan("durable");
    f.put(
        "replicas.json",
        json!({"items":[
            {"metadata":{"name":format!("{VOL}-r-d1d689a5")},"spec":{"nodeID":"w-3","diskID":"uuid-w3-postgres"}},
            {"metadata":{"name":format!("{VOL}-r-0e0e0e0e")},"spec":{"nodeID":"w-3","diskID":"uuid-w3-data"}}
        ]}),
    );
    refused(&f.run(&[VOL, "durable", &hash]), "not signed plan");
    assert!(!f.patched());

    let w = verb("set-volume-node-selector");
    let p = verb("plan-a-volume-node-selector");
    assert_eq!(w["requires_approval"], true);
    assert_eq!(w["plan_verb"], "plan-a-volume-node-selector");
    assert_eq!(w["approvers"], json!(["emp-david"]));
    assert_ne!(p["requires_approval"], true);
    assert_eq!(
        w["argv"],
        json!(["infra/forge/volume-node-selector.sh", "{1}", "{2}", "{3}"])
    );
    assert_eq!(
        p["argv"],
        json!([
            "infra/forge/volume-node-selector.sh",
            "--plan",
            "{1}",
            "{2}"
        ])
    );
}

// Backlog 4a47b5dd (2026-12-08): a status write between the read and the
// patch moves the resourceVersion and nothing the plan signed; the
// compare-and-set tested that version, so it refused the signed change.
#[test]
fn a_status_write_between_the_read_and_the_patch_does_not_refuse_it() {
    let f = Fixture::new("node-selector-churn");
    let (hash, _) = f.plan("durable");
    let mut churned = Fixture::volume();
    churned["metadata"]["resourceVersion"] = json!("42");
    churned["status"] = json!({"robustness": "healthy", "actualSize": 123});
    f.put("race.json", churned);
    let o = f.run(&[VOL, "durable", &hash]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert_eq!(f.volume_now()["spec"]["nodeSelector"], json!(["durable"]));
    assert_eq!(effect_lines(&out).len(), 1, "{out}");
}

#[test]
fn a_writer_between_the_read_and_the_patch_is_refused_by_the_compare_and_set() {
    // A signed field the volume did not carry gains a value: no test of a
    // value could name it, and the null test does.
    let f = Fixture::new("node-selector-race");
    let (hash, _) = f.plan("durable");
    let mut raced = Fixture::volume();
    raced["metadata"]["resourceVersion"] = json!("42");
    raced["spec"]["replicaZoneSoftAntiAffinity"] = json!("enabled");
    f.put("race.json", raced);
    let o = f.run(&[VOL, "durable", &hash]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(out.contains("REFUSED"), "{out}");
    assert!(
        out.contains(r#"signed field(s) moved between the plan read and this one: spec.replicaZoneSoftAntiAffinity null -> "enabled""#),
        "the refusal names the field that moved: {out}"
    );
    assert!(effect_lines(&out).is_empty(), "{out}");
    assert_eq!(f.volume_now()["spec"]["nodeSelector"], json!([]));
}

#[test]
fn an_acknowledged_patch_that_reads_back_another_selector_is_not_proven() {
    let f = Fixture::new("node-selector-drift");
    let (hash, _) = f.plan("durable");
    let mut drift = Fixture::volume();
    drift["spec"]["nodeSelector"] = json!(["dev-build"]);
    f.put("drift.json", drift);
    let o = f.run(&[VOL, "durable", &hash]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(out.contains("NOT proven"), "{out}");
    assert!(effect_lines(&out).is_empty(), "{out}");
}

#[test]
fn a_selector_is_spelled_once_from_the_node_tag_vocabulary() {
    let f = Fixture::new("node-selector-spelling");
    for bad in [
        "durable,dev-build",
        "durable,durable",
        "postgres",
        "Durable",
        "",
        "durable,",
    ] {
        assert_eq!(
            f.run(&["--plan", VOL, bad]).status.code(),
            Some(78),
            "{bad:?} is refused"
        );
    }
    refused(&f.run(&["--plan", "pvc-x", "durable"]), "pvc-<uuid>");
    // The selector it already reads is refused, so `none` is too here.
    refused(&f.run(&["--plan", VOL, "none"]), "already");
    assert!(!f.patched());
}
