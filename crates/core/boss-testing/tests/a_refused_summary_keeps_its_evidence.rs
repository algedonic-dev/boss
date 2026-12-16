//! A run summary the packet will not take is not thrown away (backlog
//! 523a559c).
//!
//! MEASURED on converge 8b52dae3, 2026-12-16: the run that restarted
//! production Postgres left a summary over the packet budget
//! (`boss_jobs::packet_budget::BUDGET`), the step merge answered 413, and
//! `infra/boss-step.sh` had already deleted the file it read it from. The
//! step stayed open, and the next idle pass closed it `ok`, `unchanged`:
//! the one deploy that restarted the database reads as one that did
//! nothing.
//!
//! WHAT THIS PINS, through the REAL boss-step.sh and the REAL curl helper
//! over a stub `curl` that refuses a large merge as the jobs API does:
//!   * a summary refused for its size is attached to the packet whole,
//!     the step carries its small facts and a reference to exactly those
//!     bytes, and the step completes with THIS run's result;
//!   * when the file store will not take it, the whole summary stays on
//!     the host and the step names the path;
//!   * a write refused for any other reason leaves the summary on the
//!     host, and never where the next run would read it as its own.

use boss_core::evidence::{Encoding, EvidenceRef, sha256_hex};
use boss_testing::{repo_root, scratch_dir, without_proxy, write_exec};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

const KIND: &str = "maintenance-refused-summary-test";
const FILE_ID: &str = "0f0f0f0f-0000-4000-8000-00000000000a";

/// Answers the open packet, takes or refuses the merge, records the PUT.
/// `STUB_REFUSE` is the status every merge over `STUB_LIMIT` bytes gets,
/// in real curl's words for `-f`.
const CURL: &str = r#"#!/bin/bash
set -eu
method=GET; body=
while [ $# -gt 0 ]; do
    case "$1" in
        -X) method=$2; shift;;
        -d|--data-binary) body=$2; shift;;
    esac
    shift
done
case "$method" in
    GET) cat "$STUB/packet.json";;
    PATCH)
        case "$body" in @*) cat "${body#@}" ;; *) printf '%s' "$body" ;; esac > "$STUB/merge"
        if [ "$(wc -c < "$STUB/merge")" -gt "$STUB_LIMIT" ]; then
            echo "curl: (22) The requested URL returned error: $STUB_REFUSE" >&2
            exit 22
        fi
        mv "$STUB/merge" "$STUB/recorded.json";;
    PUT) printf '%s' "$body" > "$STUB/put.json";;
esac
"#;

/// `boss attach <packet> <file>`: keeps the bytes it was handed and prints
/// the verb's own receipt, or refuses as a store that is down does.
const BOSS: &str = r#"#!/bin/bash
set -eu
[ "$1" = attach ]
[ ! -e "$STUB/store-is-down" ] || { echo "boss attach: POST /api/files answered HTTP 503" >&2; exit 1; }
printf '%s %s\n' "$2" "$BOSS_ACTOR" > "$STUB/attached-to"
cp "$3" "$STUB/attached"
printf 'boss attach: %s (%s bytes, sha256 %s) attached to packet %s as file 0f0f0f0f-0000-4000-8000-00000000000a, uploaded by %s\n' \
    "${3##*/}" "$(wc -c < "$3")" "$(sha256sum "$3" | cut -d' ' -f1)" "$2" "$BOSS_ACTOR"
printf 'confirmed: read back byte-identical\n'
"#;

struct World {
    root: PathBuf,
    summary: PathBuf,
    state: PathBuf,
    bytes: Vec<u8>,
}

impl World {
    fn new(name: &str) -> Self {
        let root = scratch_dir(name);
        let state = root.join("state");
        boss_testing::create_dir(&root.join("bin"));
        boss_testing::create_dir(&state);
        write_exec(&root.join("bin/curl"), CURL);
        write_exec(&root.join("bin/boss"), BOSS);
        // An earlier run of the same packet left its own facts: none of
        // them may read as this run's.
        std::fs::write(
            root.join("packet.json"),
            json!({"data": [{"id": "job-1", "kind": KIND, "status": "open", "metadata": {},
                "steps": [{"id": "step-1", "spec_slug": "run", "status": "active",
                    "metadata": {"postgres_boss": {"outcome": "failed",
                        "commands": ["an earlier run"], "rollback": "ready"}}}]}],
                "total": 1})
            .to_string(),
        )
        .unwrap();
        // The measured shape: kubectl stdouts are the bulk, the facts a
        // reader judges by are beside them.
        let commands: Vec<Value> = (0..40)
            .map(|n| json!({"argv": ["get", n], "exit_code": 0, "stdout": "é".repeat(10_000)}))
            .collect();
        let bytes = serde_json::to_vec_pretty(&json!({
            "build_head": "75bad7d", "roll_s": "41", "dark_seconds": "25", "result": "from the run",
            "site": {"hash": "90500060", "bytes": 11095},
            "long_note": format!("first words {} last words", "x".repeat(50_000)),
            "postgres_boss": {"outcome": "ready", "postgres_failure": false, "commands": commands,
                "drained_clients": [{"name": "boss", "replicas": 1}]},
        }))
        .unwrap();
        let summary = root.join("summary.json");
        std::fs::write(&summary, &bytes).unwrap();
        Self {
            root,
            summary,
            state,
            bytes,
        }
    }

    fn step(&self, limit: usize, refuse: &str) -> (bool, String) {
        let mut cmd = Command::new("bash");
        without_proxy(&mut cmd);
        let path = std::env::var("PATH").unwrap();
        let out = cmd
            .arg(repo_root().join("infra/boss-step.sh"))
            .args([KIND, "run"])
            .env(
                "PATH",
                format!("{}:{path}", self.root.join("bin").display()),
            )
            .env("STUB", &self.root)
            .env("STUB_LIMIT", limit.to_string())
            .env("STUB_REFUSE", refuse)
            .env("SERVICE_RESULT", "success")
            .env("HOST_ID", "forge")
            .env("STATE_DIRECTORY", &self.state)
            .env("BOSS_JOBS_URL", "http://sor.test:7900")
            .env("BOSS_RUN_SUMMARY_FILE", &self.summary)
            .env("BOSS_MACHINE_TOKEN_DIR", self.root.join("no-token"))
            .env("BOSS_API_RETRY_DEADLINE", "0")
            .env_remove("KUBERNETES_SERVICE_HOST")
            .env_remove("BOSS_CLI")
            .env_remove("BOSS_STEP_DRY_RUN")
            .env_remove("BOSS_STEP_METADATA_ONLY")
            .env_remove("BOSS_STEP_REQUIRE_RECORD")
            .env_remove("BOSS_STEP_OUTPUT_FILE")
            .output()
            .unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn json(&self, name: &str) -> Value {
        serde_json::from_slice(&std::fs::read(self.root.join(name)).unwrap()).unwrap()
    }

    /// The one file kept on the host, byte for byte the run's summary.
    fn kept_whole(&self) -> PathBuf {
        let kept = files(&self.state);
        assert_eq!(kept.len(), 1, "one summary kept: {kept:?}");
        assert_eq!(std::fs::read(&kept[0]).unwrap(), self.bytes);
        kept[0].clone()
    }
}

fn files(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect()
}

/// What the step holds of a summary that did not fit.
fn assert_the_small_facts(recorded: &Value) {
    assert!(recorded.to_string().len() < 64 * 1024, "bounded");
    assert_eq!(recorded["result"], "ok", "the unit's verdict still wins");
    assert_eq!(recorded["host"], "forge");
    assert_eq!(recorded["build_head"], "75bad7d");
    assert_eq!(recorded["dark_seconds"], "25");
    assert_eq!(
        recorded["site"],
        json!({"hash": "90500060", "bytes": 11095})
    );
    let postgres = &recorded["postgres_boss"];
    assert_eq!(postgres["outcome"], "ready");
    assert_eq!(postgres["postgres_failure"], false);
    assert_eq!(postgres["drained_clients"][0]["name"], "boss");
    assert!(
        postgres["commands"].as_str().unwrap().contains("bytes"),
        "what is not here says so in its own place: {}",
        postgres["commands"]
    );
    assert_eq!(
        postgres["rollback"],
        Value::Null,
        "an earlier run's fact beside this run's outcome"
    );
    let note = recorded["long_note"].as_str().unwrap();
    assert!(note.starts_with("first words") && note.ends_with("last words"));
}

#[test]
fn a_summary_over_the_budget_is_attached_whole_and_the_step_says_where() {
    let w = World::new("refused-summary-attached");
    let (ok, err) = w.step(200_000, "413");
    assert!(ok, "{err}");
    let recorded = w.json("recorded.json");
    assert_the_small_facts(&recorded);
    assert_eq!(
        std::fs::read(w.root.join("attached")).unwrap(),
        w.bytes,
        "the attachment is the summary the run wrote, byte for byte"
    );
    assert_eq!(
        std::fs::read_to_string(w.root.join("attached-to")).unwrap(),
        "job-1 automation:boss-step\n"
    );
    let reference: EvidenceRef =
        serde_json::from_value(recorded["summary_refused"]["evidence"]["$evidence"].clone())
            .unwrap();
    assert_eq!(reference.file_id.to_string(), FILE_ID);
    assert_eq!(reference.sha256, sha256_hex(&w.bytes));
    assert_eq!(reference.size_bytes, w.bytes.len() as u64);
    assert_eq!(reference.encoding, Encoding::Bytes);
    assert_eq!(w.json("put.json"), json!({"status": "completed"}));
    assert!(!w.summary.exists());
    assert!(files(&w.state).is_empty(), "the packet holds it now");
}

#[test]
fn a_summary_no_store_takes_is_kept_on_the_host_and_named_on_the_step() {
    let w = World::new("refused-summary-kept");
    std::fs::write(w.root.join("store-is-down"), "").unwrap();
    let (ok, err) = w.step(200_000, "413");
    assert!(ok, "{err}");
    let recorded = w.json("recorded.json");
    assert_the_small_facts(&recorded);
    let refused = &recorded["summary_refused"];
    let kept = w.kept_whole();
    assert_eq!(refused["kept_at"], kept.display().to_string());
    assert_eq!(refused["kept_on"], "forge");
    assert_eq!(refused["sha256"], sha256_hex(&w.bytes));
    assert!(
        refused["not_attached"].as_str().unwrap().contains("503"),
        "{refused}"
    );
    assert_eq!(w.json("put.json"), json!({"status": "completed"}));
    assert!(!w.summary.exists());
}

#[test]
fn a_refused_write_never_destroys_the_only_copy() {
    // Refused for another reason, and refused for size at any size.
    for (name, limit, refuse) in [
        ("refused-summary-dark", 200_000, "503"),
        ("refused-summary-full", 0, "413"),
    ] {
        let w = World::new(name);
        std::fs::write(w.root.join("store-is-down"), "").unwrap();
        let (ok, err) = w.step(limit, refuse);
        assert!(!ok, "{err}");
        let kept = w.kept_whole();
        assert!(err.contains(&kept.display().to_string()), "{err}");
        assert!(!w.root.join("put.json").exists(), "not completed");
        assert!(
            !w.summary.exists(),
            "left in place, the next run would record it as its own"
        );
    }
}

#[test]
fn a_summary_that_fits_is_recorded_whole_and_leaves_nothing_behind() {
    let w = World::new("refused-summary-fits");
    let (ok, err) = w.step(10_000_000, "413");
    assert!(ok, "{err}");
    let recorded = w.json("recorded.json");
    let whole: Value = serde_json::from_slice(&w.bytes).unwrap();
    assert_eq!(
        recorded["postgres_boss"]["commands"],
        whole["postgres_boss"]["commands"]
    );
    assert_eq!(recorded["summary_refused"], Value::Null);
    assert!(!w.root.join("attached").exists());
    assert!(!w.summary.exists());
    assert!(files(&w.state).is_empty());
}
