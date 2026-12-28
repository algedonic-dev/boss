//! The nightly backup must leave a packet — and never lie in it.
//!
//! WHAT WAS BROKEN (backlog 60095754, measured 2026-09-08). The cluster
//! CronJob `boss-pg-backup` runs at 09:10 UTC and SUCCEEDS: its three
//! most recent Jobs read Complete, the artefact verifies, both offsite
//! legs ship. The system of record had not seen a backup since
//! 2026-08-19, because the packet-filing lived on the RETIRED boss-gcp
//! host timer (`infra/boss-backup.service`, whose ExecStartPre called
//! `boss-maintenance-wrap.sh maintenance-backup`) and the CronJob that
//! replaced it at the 2026-09-04 cutover never took the wrap with it.
//! Seven of the nine cluster CronJobs call the wrap; this was the only
//! nightly maintenance job the SoR could not see. CLAUDE.md §Diagnosis:
//! a check nobody reads is a check that is not running — and once the
//! silence sweep alarms on this kind, its first alarm is
//! indistinguishable from a real backup failure.
//!
//! WHY THIS TEST EXECUTES THE MANIFEST INSTEAD OF READING IT. A textual
//! assertion can say the wrap is mentioned; it cannot say the packet
//! OPENS before the dump, CLOSES after the offsite leg, and — the
//! property that matters most — does NOT close green when the dump or
//! the upload fails. So the container scripts are lifted out of
//! `boss-backup.yaml` exactly as they ship, every absolute path they
//! name rebased into a scratch dir this run owns outright, and run under
//! bash in the order Kubernetes runs them: initContainers in sequence,
//! STOP at the first failure, then the main containers.
//!
//! WHAT IS FAKED, AND WHY ONLY THAT. `pg_dump`, `ssh`, `gcloud` and
//! `apk` come from the container images and cannot run here, so they
//! are shims that record what they were asked to do. `gzip`, `du`,
//! `find`, `grep`, `tail` and `tar` are the real thing, so the artefact
//! verification this manifest is written around is genuinely exercised
//! — including the case it exists for, a `pg_dump` that dies mid-stream
//! and leaves a perfectly valid gzip, and the file-store archive the
//! `files` leg writes from a real `sha256/<hex>` tree.
//!
//! `boss-maintenance-wrap.sh` and `boss-step.sh` are shimmed too, and
//! that is a deliberate choice rather than a shortcut. Driving the real
//! ones needs `jq`, which the CI image's own manifest
//! (`infra/forge/boss-ci/required-tools.txt`) does not promise and the
//! dev pod does not have — two lints already say so in their output
//! ("no jq on this box") and skip a branch each. A test that skips is a
//! check that is not running, and this one must run everywhere.
//! Their HTTP behaviour is already pinned where it belongs, by
//! `infra/lint/timers-leave-a-packet.sh` check 6, and is shared
//! unchanged with seven sibling CronJobs. What is NEW here, and what
//! nothing else could see, is the POD: which leg opens the packet, when
//! it closes, what it carries, and what happens when a leg fails. The
//! shims record their argv, so this test reads the exact call the
//! manifest makes.

use boss_testing::repo_root;
use boss_testing::scratch;
use std::path::Path;
use std::process::Command;

const MANIFEST: &str = "infra/cluster/manifests/boss-backup.yaml";

/// The containers, in the order Kubernetes must run them. The packet
/// opens first (so a run that dies in the dump still has somewhere to
/// be seen), the dump is ordered ahead of the offsite legs, and the
/// closer is the only main container — it runs if and only if every
/// leg before it passed, which is what makes `result=ok` true when it
/// writes it.
///
/// `files` (backlog 6280be03, 2026-09-23) archives the file_refs byte
/// store AFTER the dump — the order that makes the pair restorable: an
/// object's bytes land before its ref row commits, so an archive taken
/// after the dump holds every object the dump points to.
///
/// `auth` (backlog c8dd1293, design c950d7ca) archives the boss-auth
/// volume's credentials.toml, encrypted with age to the recipient the
/// tree commits, AFTER the dump (its stamp is the dump's) and BEFORE the
/// offsite leg, which uploads it. It runs as uid 1500 and writes only
/// its own emptyDir; `auth-publish`, a root leg, puts the ciphertext on
/// the volume (review of car c00a39a8, F1).
const INIT_ORDER: &[&str] = &[
    "open-packet",
    "dump",
    "files",
    "auth",
    "auth-publish",
    "offsite-gcs",
];

/// The public age recipient the boss-auth archive is encrypted to
/// (design c950d7ca Q1). David generated the pair 2026-12-14; only this
/// public half is in the tree, and no private key exists anywhere a test
/// can reach, so no test here decrypts.
const RECIPIENT: &str = "infra/cluster/backup-recipient.txt";

/// What the fake boss-auth volume holds. Not a real credential row.
const CREDENTIALS_BODY: &str =
    "# test fixture, not a credential\n[[credential]]\nemail = \"op@example.test\"\n";
const MAIN_ORDER: &[&str] = &["close-packet"];

const KIND: &str = "maintenance-backup";

/// The objects `run_pod` puts in the file store: (sha256 hex, bytes).
/// The hex is the real digest of the bytes, as the store keys them.
const OBJECTS: &[(&str, &str)] = &[
    (
        "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824",
        "hello",
    ),
    (
        "486ea46224d1bb4fb680f34f7c9ad96a8f24ec88be73ea8e5a6c65260e9cb8a7",
        "world",
    ),
];

fn manifest() -> String {
    let path = repo_root().join(MANIFEST);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// The `- name: X` entries directly under an `initContainers:` /
/// `containers:` key, in file order.
fn container_names(yaml: &str, section: &str) -> Vec<String> {
    let lines: Vec<&str> = yaml.lines().collect();
    let start = lines
        .iter()
        .position(|l| l.trim() == format!("{section}:"))
        .unwrap_or_else(|| panic!("{MANIFEST} has no `{section}:` key"));
    let base = indent_of(lines[start]);
    let mut names = Vec::new();
    for line in &lines[start + 1..] {
        if line.trim().is_empty() {
            continue;
        }
        if indent_of(line) <= base {
            break;
        }
        if indent_of(line) != base + 2 {
            continue; // a key inside a container, not a container
        }
        if let Some(rest) = line.trim().strip_prefix("- name: ") {
            names.push(rest.trim().to_string());
        }
    }
    names
}

/// The boss image, by its name in the manifest. Its final stage is
/// `USER boss`, uid 1500 (infra/oss-quickstart/Dockerfile), so a leg on
/// it runs unprivileged unless its own securityContext says otherwise.
const BOSS_IMAGE: &str = "10.20.0.15:3000/david/boss:latest";

/// The backup CronJob's pod spec, parsed.
fn pod_spec(yaml: &str) -> serde_json::Value {
    use serde::Deserialize;
    yaml_serde::Deserializer::from_str(yaml)
        .map(|d| serde_json::Value::deserialize(d).unwrap())
        .find(|d| d["kind"] == "CronJob" && d["metadata"]["name"] == "boss-pg-backup")
        .map(|d| d["spec"]["jobTemplate"]["spec"]["template"]["spec"].clone())
        .unwrap_or_else(|| panic!("{MANIFEST} has no CronJob boss-pg-backup"))
}

/// One container of the pod, init or main, by name.
fn pod_container(pod: &serde_json::Value, name: &str) -> serde_json::Value {
    ["initContainers", "containers"]
        .iter()
        .filter_map(|s| pod[*s].as_array())
        .flatten()
        .find(|c| c["name"] == name)
        .cloned()
        .unwrap_or_else(|| panic!("{MANIFEST} has no container named `{name}`"))
}

/// Whether the leg `name` can WRITE /backup in the real pod (review of
/// car c00a39a8, F1). boss-backups is a Longhorn volume that mounts
/// root:root 0755 (boss.yaml records the same refusal for this uid on
/// boss-auth), so a leg writes it only with the volume mounted
/// read-write AND either running as root or holding the pod's fsGroup.
fn writes_the_backups_volume(yaml: &str, name: &str) -> bool {
    let pod = pod_spec(yaml);
    let c = pod_container(&pod, name);
    let Some(mount) = c["volumeMounts"]
        .as_array()
        .and_then(|m| m.iter().find(|m| m["name"] == "backups"))
    else {
        return false;
    };
    if mount["readOnly"] == true {
        return false;
    }
    let root = if c["image"] == BOSS_IMAGE {
        c["securityContext"]["runAsUser"] == 0
    } else {
        // postgres:16-alpine and google/cloud-sdk:alpine run as root.
        c["securityContext"]["runAsUser"].is_null() || c["securityContext"]["runAsUser"] == 0
    };
    root || !pod["securityContext"]["fsGroup"].is_null()
}

fn set_dir_mode(dir: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode))
        .unwrap_or_else(|e| panic!("chmod {mode:o} {}: {e}", dir.display()));
}

/// The shell body of one container's `args:` block scalar, dedented.
fn container_script(yaml: &str, name: &str) -> String {
    let lines: Vec<&str> = yaml.lines().collect();
    let start = lines
        .iter()
        .position(|l| l.trim() == format!("- name: {name}"))
        .unwrap_or_else(|| panic!("{MANIFEST} has no container named `{name}`"));
    let base = indent_of(lines[start]);

    let mut args_at = None;
    for (i, line) in lines.iter().enumerate().skip(start + 1) {
        if line.trim().is_empty() {
            continue;
        }
        if line.trim() == "args:" {
            args_at = Some(i);
            break;
        }
        if indent_of(line) <= base {
            break; // the next container, or out of this one
        }
    }
    let args_at =
        args_at.unwrap_or_else(|| panic!("container `{name}` in {MANIFEST} has no `args:` block"));
    let marker = lines
        .iter()
        .enumerate()
        .skip(args_at + 1)
        .find(|(_, l)| !l.trim().is_empty())
        .map(|(i, _)| i)
        .unwrap_or_else(|| panic!("container `{name}`'s `args:` is empty"));
    assert_eq!(
        lines[marker].trim(),
        "- |",
        "container `{name}` in {MANIFEST} must carry its script as a `- |` block scalar so this \
         test can run exactly what ships"
    );
    let marker_indent = indent_of(lines[marker]);

    let mut body: Vec<&str> = Vec::new();
    for line in &lines[marker + 1..] {
        if line.trim().is_empty() {
            body.push("");
            continue;
        }
        if indent_of(line) <= marker_indent {
            break;
        }
        body.push(line);
    }
    let min = body
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| indent_of(l))
        .min()
        .unwrap_or(0);
    body.iter()
        .map(|l| if l.len() > min { &l[min..] } else { "" })
        .collect::<Vec<_>>()
        .join("\n")
}

// ------------------------------------------------------------- the pod

/// Which leg of the run should fail.
#[derive(Clone, Copy, PartialEq)]
enum Fail {
    Nothing,
    /// The jobs API refuses to open the packet — a 400, the shape a
    /// kind the instance has never heard of produces.
    Open,
    /// pg_dump dies mid-stream: a truncated dump that is still a valid
    /// gzip. Only the trailer check catches it.
    DumpTruncated,
    /// pg_dump writes every line, its own trailer among them, and then
    /// exits non-zero (backlog 902135d3): only its status says so.
    DumpFailsAfterTrailer,
    /// pg_dump exits 0 and its trailer is not there: a whole gzip and a
    /// clean status, so only the trailer check catches it.
    DumpNoTrailer,
    /// The older verified dump is a whole gzip with no trailer.
    KeptNoTrailer,
    /// Tonight's dump passes `gzip -t`, and the next read of it gives
    /// every byte and then errors, as on 2026-12-27 (backlog 902135d3).
    SecondReadNew,
    /// The same, on the older verified dump the run must keep.
    SecondReadKept,
    /// Tonight's dump fails `gzip -t` itself.
    FirstReadNew,
    /// The GCS upload fails — the dump is good, the offsite copy is not.
    Upload,
    /// The packet will not close (the SoR is dark). The backup already
    /// happened; only its visibility is lost.
    Close,
    /// The file store's volume is not in the pod: an archive of the
    /// empty directory where it should be would read as a backup of an
    /// empty store.
    NoStore,
    /// The store is mounted and holds no object yet — the state the
    /// SoR is in the day it is switched on. That is a good backup.
    EmptyStore,
    SampleCapture,
    LatestSymlink,
    LatestTargetSymlink,
    RetentionRead,
    /// The file-store archive is written but lists fewer objects than
    /// the store held: the `files` leg's own verification refuses it,
    /// and the archive before it must survive (design 494c442d Q2).
    ArchiveShort,
    /// The tally's read of /backup fails part way (design 494c442d Q1):
    /// it must say so, and the backup must run regardless.
    TallyRead,
    /// The tally's read of /backup prints a size with a leading zero
    /// (design 4432148f D4). GNU find never does, but `089` is not a
    /// number to bash arithmetic, and under `set -u` one such line would
    /// end the leg.
    TallyLeadingZero,
    /// The read of the database's largest relations fails — the
    /// database refuses the connection (backlog aeadabe5). The sample is
    /// visibility: it must say UNREAD, on the log and on the record, and
    /// the backup must run regardless.
    RelationsRead,
    /// The read answers, but one row is not five figures and a name:
    /// the rows that parsed are kept, marked INCOMPLETE, and the record
    /// names what it could not read.
    RelationsGarbled,
    /// The image carries no recipient file (backlog c8dd1293): the
    /// `auth` leg must refuse, and nothing may ship, in clear or at all.
    NoRecipient,
    /// The recipient file is there but is not one age recipient line.
    BadRecipient,
    /// age itself fails: the archive is never written, and the one
    /// before it stays.
    AgeFails,
    /// age exits 0 but writes something that is not an age file: the
    /// leg's own header check refuses it before it can ship.
    AgeNotAgeFile,
}

impl Fail {
    fn tag(self) -> &'static str {
        match self {
            Fail::Nothing => "",
            Fail::Open => "open",
            Fail::DumpTruncated => "dump",
            Fail::DumpFailsAfterTrailer => "dump-after-trailer",
            Fail::DumpNoTrailer => "dump-no-trailer",
            Fail::KeptNoTrailer => "kept-no-trailer",
            Fail::SecondReadNew => "second-read-new",
            Fail::SecondReadKept => "second-read-kept",
            Fail::FirstReadNew => "first-read-new",
            Fail::Upload => "upload",
            Fail::Close => "close",
            Fail::NoStore => "no-store",
            Fail::EmptyStore => "empty-store",
            Fail::SampleCapture => "sample",
            Fail::LatestSymlink => "latest-symlink",
            Fail::LatestTargetSymlink => "latest-target-symlink",
            Fail::RetentionRead => "retention-read",
            Fail::ArchiveShort => "archive-short",
            Fail::TallyRead => "tally-read",
            Fail::TallyLeadingZero => "tally-leading-zero",
            Fail::RelationsRead => "relations-read",
            Fail::RelationsGarbled => "relations-garbled",
            Fail::NoRecipient => "no-recipient",
            Fail::BadRecipient => "bad-recipient",
            Fail::AgeFails => "age-fails",
            Fail::AgeNotAgeFile => "age-not-age-file",
        }
    }
}

struct PodRun {
    /// Container name and exit status, in the order they ran.
    ran: Vec<(String, i32)>,
    /// Everything the run did, in order: `open:`, `exec:`, `close:`.
    seq: Vec<String>,
    log: String,
    /// What the run left on the backups volume: each file's name, and
    /// for a `.tar.gz` the entries `tar -tzf` lists in it.
    backups: Vec<(String, Vec<String>)>,
    latest: Option<String>,
    /// What `/backup/.latest-files` and `/backup/.latest-files-objects`
    /// held when the run ended (design 4432148f D3).
    latest_files: Option<String>,
    latest_files_objects: Option<String>,
    protected_unchanged: bool,
    /// What `/backup/.latest-auth` held when the run ended.
    latest_auth: Option<String>,
    /// The bytes of the file the `age` shim was handed as `-R`, copied
    /// when it ran (None: age never ran).
    age_recipient: Option<Vec<u8>>,
    /// The argv the `age` shim was called with, recipient path made
    /// relative to the run's own directory.
    age_argv: Option<String>,
    /// What `tar -tzf` lists in the plaintext the shim was handed to
    /// encrypt — the test's stand-in for a decrypt, which nothing here
    /// can do without the private key.
    age_plain_entries: Vec<String>,
    /// Files left in the plaintext scratch (`/dev/shm` in the pod) when
    /// the run ended: the plaintext archive must never outlive the leg.
    shm_left: Vec<String>,
}

impl PodRun {
    fn succeeded(&self) -> bool {
        self.ran.iter().all(|(_, rc)| *rc == 0)
    }
    fn ran_container(&self, name: &str) -> bool {
        self.ran.iter().any(|(n, _)| n == name)
    }
    fn position(&self, prefix: &str) -> Option<usize> {
        self.seq.iter().position(|l| l.starts_with(prefix))
    }
    /// The packet-opening calls this run made.
    fn opens(&self) -> Vec<&String> {
        self.seq.iter().filter(|l| l.starts_with("open:")).collect()
    }
    /// The packet-closing calls this run made — the only writes that
    /// can put the packet on a terminal.
    fn closes(&self) -> Vec<&String> {
        self.seq
            .iter()
            .filter(|l| l.starts_with("close:"))
            .collect()
    }
}

/// Every absolute path the container scripts name, and the scratch
/// subdirectory it is rebased onto.
///
/// The container MOUNT paths are the obvious half. The other half is
/// every fixed scratch file a script writes for ITSELF — `/tmp/k`,
/// `/tmp/all` — and that half is the one that bites, because it appears
/// nowhere in the manifest's `volumeMounts` and so nothing reminds an
/// author to add it here. `/tmp/all` was missed for exactly that reason
/// (backlog 6a71aa21). `assert_rebased` below is what makes the next one
/// impossible to miss.
///
/// shared-tmp-ok: the left-hand side is the CONTAINER's own path, named
/// here only so it can be redirected. Nothing on this host is built at
/// it, and `assert_rebased` below proves no `/tmp` path survives into a
/// script this host runs.
const REBASE: &[(&str, &str)] = &[
    // Where the boss image carries the tree's recipient file (the
    // oss-quickstart Dockerfile COPYs it there, backlog c8dd1293). FIRST,
    // and onto a name without `/backup` in it: the next row rewrites
    // every `/backup`, and `.../backup-recipient.txt` holds one.
    (
        "/opt/boss/infra/cluster/backup-recipient.txt",
        "recipient/age-recipient.txt",
    ),
    ("/backup", "backup"),
    ("/gcs", "gcs"),
    // The file_refs store, at the path every pod mounts it on — the
    // same path boss-content-api records as each row's `bucket`.
    ("/var/lib/boss/files", "files"),
    // The boss-auth volume (boss.yaml's claim), its credentials.toml at
    // the path the gateway's BOSS_AUTH_FILE names (backlog c8dd1293).
    ("/var/lib/boss/auth", "auth"),
    // The pod's memory-backed scratch, where the plaintext archive lives
    // for the seconds before it is encrypted — never the backups disk.
    ("/dev/shm", "shm"),
    // The pod's emptyDir between the auth leg and auth-publish.
    ("/auth-sealed", "sealed"),
];

/// The scratch files a script writes for ITSELF (`k`, `all`) no longer
/// need a REBASE row each: the manifest writes them under
/// `${TMPDIR:-/tmp}` and this test sets `TMPDIR` to a directory it owns
/// (fcbe1bc5) — the §9a collapse of the second half of the table, so a
/// twelfth such file is redirected by the same variable and nobody has
/// to remember a row for it. `assert_rebased` still refuses any OTHER
/// `/tmp` in a script; the `${TMPDIR:-/tmp}` default is the one
/// spelling it admits, because `TMPDIR` is always set here.
const TMPDIR_DEFAULT: &str = "${TMPDIR:-/tmp}";

/// No path in the SHARED temp dir may survive the rebase.
///
/// `/tmp` is `1777`, and this pod runs the suite as root AND as the
/// gate's uid 65534 (since #310). A fixed path there is therefore
/// created by whichever uid ran first and is unwritable by every later
/// run under a different uid — so the failure appears only on the
/// SECOND uid, looks like `Permission denied` inside a shell script five
/// frames from the test, and reads to the builder who hits it as
/// something their own change did. It cost three reds of this file's
/// eight tests while the other five passed.
///
/// This is the ELEVENTH instance of the fixed-path-under-a-shared-/tmp
/// class in this repo, so the check is on the rebase's OUTPUT rather
/// than on the one path that prompted it: a twelfth path added to a
/// container script fails here, by name, instead of silently.
fn assert_rebased(name: &str, script: &str, dir: &Path) {
    let own = dir.display().to_string();
    // A `/tmp` that is only the DEFAULT of `${TMPDIR:-/tmp}` is never
    // used here (TMPDIR is set below); every other `/tmp` must be gone.
    let script = script
        .replace(TMPDIR_DEFAULT, "${TMPDIR}")
        .replace(&own, "${OWNED_SCRATCH}");
    let script = script.as_str();
    for (at, _) in script.match_indices("/tmp") {
        // An owned root may itself contain /tmp, so it was replaced
        // above. A suffix inside /var/tmpfoo is not the shared root.
        let starts_path = script[..at].chars().next_back().is_none_or(|c| {
            !c.is_alphanumeric() && !matches!(c, '/' | '.' | '_' | '-' | '~' | '+' | '%' | '@')
        });
        assert!(
            !starts_path,
            "container `{name}` in {MANIFEST} names a path in the SHARED temp dir that REBASE \
             does not redirect:\n    {}\nAdd it to REBASE (and to the scratch subdirectories \
             run_pod creates, if it is a directory). /tmp is shared and sticky, so a fixed path \
             there belongs to whichever uid ran this suite first and is unwritable for every \
             later run under another uid — root and the gate's 65534 both run here, and the \
             failure shows up only on the second one.",
            script[at..].lines().next().unwrap_or_default().trim()
        );
    }
}

#[test]
fn literal_rebase_accepts_owned_paths_under_a_nested_tmp_directory() {
    assert_rebased(
        "literal-owned",
        "/workspace/tmp/x/bin/helper /workspace/tmp/x/backup/file",
        Path::new("/workspace/tmp/x"),
    );
}

#[test]
fn literal_rebase_rejects_a_shared_path_and_names_its_line() {
    let error = std::panic::catch_unwind(|| {
        assert_rebased(
            "literal-shared",
            "safe command\nwrite /tmp/fixed --argument\n",
            Path::new("/workspace/tmp/x"),
        );
    })
    .unwrap_err();
    let message = error.downcast_ref::<String>().unwrap();
    // shared-tmp-ok: expected refusal text only, never opened as a path.
    assert!(message.contains("/tmp/fixed --argument"), "{message}");
    assert!(message.contains("literal-shared"), "{message}");
}

#[test]
fn literal_rebase_accepts_the_redirected_tmpdir_default() {
    assert_rebased(
        "literal-default",
        "write ${TMPDIR:-/tmp}/owned-file",
        Path::new("/workspace/tmp/x"),
    );
}

#[test]
fn literal_rebase_ignores_tmp_inside_a_path_segment_or_word() {
    assert_rebased(
        "literal-segment",
        "write /var/tmpfoo atmp",
        Path::new("/workspace/tmp/x"),
    );
}

/// boss-step.sh has two modes, and the shim keeps them apart the way
/// the real one does: BOSS_STEP_METADATA_ONLY=1 merges the object in
/// BOSS_RUN_SUMMARY_FILE onto the step and leaves its status alone (a
/// `record:`, carrying that object), anything else completes the step
/// (a `close:`). A dark SoR (`close`) refuses both.
const STEP_SHIM: &str = "#!/usr/bin/env bash\n\
     if [ \"${BOSS_STEP_METADATA_ONLY:-0}\" = 1 ]; then\n\
       echo \"record:$* $(tr -d '\\n' < \"${BOSS_RUN_SUMMARY_FILE:-/dev/null}\")\" >> \"$BOSS_TEST_SEQ\"\n\
     else\n\
       echo \"close:$*\" >> \"$BOSS_TEST_SEQ\"\n\
     fi\n\
     if [ -z \"${BOSS_JOBS_URL:-}\" ]; then echo 'no BOSS_JOBS_URL' >&2; exit 78; fi\n\
     if [ \"${BOSS_TEST_FAIL:-}\" = \"close\" ]; then echo 'jobs-api unreachable' >&2; exit 1; fi\n\
     exit 0\n";

/// The metadata-only writes in a run's sequence, each as its argv and
/// the JSON object it handed the step door (see `STEP_SHIM`).
fn records_in(seq: &[String]) -> Vec<(String, serde_json::Value)> {
    seq.iter()
        .filter_map(|l| l.strip_prefix("record:"))
        .map(|rest| {
            let at = rest
                .find(" {")
                .unwrap_or_else(|| panic!("a record carries no JSON object: {rest}"));
            let body = serde_json::from_str(&rest[at + 1..])
                .unwrap_or_else(|e| panic!("a record's object is not JSON ({e}): {rest}"));
            (rest[..at].to_string(), body)
        })
        .collect()
}

/// Run the manifest's containers the way Kubernetes would.
fn run_pod(tag: &str, fail: Fail) -> PodRun {
    run_pod_seeded(tag, fail, &[])
}

/// What every seeded file but the verified dump holds, so a byte tally
/// of seeded files is a known number.
const SEED_BODY: &str = "an earlier night's file\n";

/// `run_pod`, on a backups volume already holding earlier nights' files:
/// each `(name, age in hours)` is written before the pod runs and its
/// mtime set that far back, so a retention `find -mtime` judges it the
/// way it judges a real night's file.
fn run_pod_seeded(tag: &str, fail: Fail, seed: &[(&str, u64)]) -> PodRun {
    run_pod_seeded_with_latest(tag, fail, seed, seed.iter().map(|(name, _)| *name).max())
}

fn run_pod_seeded_with_latest(
    tag: &str,
    fail: Fail,
    seed: &[(&str, u64)],
    latest: Option<&str>,
) -> PodRun {
    run_pod_with_markers(tag, fail, seed, latest, &[])
}

/// `run_pod_seeded_with_latest`, with files written into /backup by
/// exact content as well — each `(name, body)` — for a marker whose
/// body the run reads, such as the last verified archive's object
/// count (design 4432148f D3).
fn run_pod_with_markers(
    tag: &str,
    fail: Fail,
    seed: &[(&str, u64)],
    latest: Option<&str>,
    markers: &[(&str, &str)],
) -> PodRun {
    run_manifest_with_markers(manifest(), tag, fail, seed, latest, markers)
}

/// `run_pod_with_markers` on a manifest text the caller supplies — the
/// real one with one line changed, so a test can show the prune obeys
/// the line that states its count (`KEEP_DUMPS`, gate 674e0184).
fn run_manifest_with_markers(
    yaml: String,
    tag: &str,
    fail: Fail,
    seed: &[(&str, u64)],
    latest: Option<&str>,
    markers: &[(&str, &str)],
) -> PodRun {
    // No thread id in the path: `ThreadId(3)` puts parentheses in a
    // directory name the container scripts then have to quote. Each
    // caller passes its own tag; `scratch_dir` adds the uid and the pid,
    // which is what makes this unique across accounts as well as across
    // live processes.
    let dir = scratch::scratch_dir(&format!("boss-backup-pod-{tag}"));
    for sub in [
        "backup",
        "gcs",
        "bin",
        "tmp",
        "files",
        "auth",
        "recipient",
        "shm",
        "sealed",
    ] {
        scratch::create_dir(&dir.join(sub));
    }
    // The boss-auth volume and the image's recipient file (backlog
    // c8dd1293). The recipient is the tree's own file, byte for byte,
    // so what the leg hands age is what the tree commits.
    scratch::write_file(&dir.join("auth/credentials.toml"), CREDENTIALS_BODY);
    match fail {
        Fail::NoRecipient => {}
        Fail::BadRecipient => scratch::write_file(
            &dir.join("recipient/age-recipient.txt"),
            "not-a-recipient\n",
        ),
        _ => {
            std::fs::copy(
                repo_root().join(RECIPIENT),
                dir.join("recipient/age-recipient.txt"),
            )
            .unwrap_or_else(|e| panic!("copying {RECIPIENT}: {e}"));
        }
    }
    for (name, hours) in seed {
        let path = dir.join("backup").join(name);
        scratch::write_file(&path, SEED_BODY);
        if Some(*name) == latest {
            let plain = dir.join("tmp/verified-dump.sql");
            scratch::write_file(
                &plain,
                if fail == Fail::KeptNoTrailer {
                    "-- PostgreSQL database dump\n"
                } else {
                    "-- PostgreSQL database dump\n-- PostgreSQL database dump complete\n"
                },
            );
            let out = std::fs::File::create(&path).unwrap();
            assert!(
                Command::new("gzip")
                    .arg("-c")
                    .arg(&plain)
                    .stdout(out)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        std::fs::File::options()
            .write(true)
            .open(&path)
            .and_then(|f| {
                f.set_modified(
                    std::time::SystemTime::now() - std::time::Duration::from_secs(hours * 3600),
                )
            })
            .unwrap_or_else(|e| panic!("dating {}: {e}", path.display()));
    }
    if let Some(name) = latest {
        scratch::write_file(
            &dir.join("backup/.latest"),
            &format!("{}/backup/{name}\n", dir.display()),
        );
        match fail {
            Fail::LatestSymlink => {
                let original = dir.join("backup/.latest");
                let saved = dir.join("tmp/latest-original");
                std::fs::rename(&original, &saved).unwrap();
                std::os::unix::fs::symlink(saved, original).unwrap();
            }
            Fail::LatestTargetSymlink => {
                let original = dir.join("backup").join(name);
                let saved = dir.join("tmp/latest-dump-original");
                std::fs::rename(&original, &saved).unwrap();
                std::os::unix::fs::symlink(saved, original).unwrap();
            }
            _ => {}
        }
    }
    for (name, body) in markers {
        scratch::write_file(&dir.join("backup").join(name), body);
    }
    // The file store, laid out the way LocalDiskStorage writes it:
    // `sha256/<hex>` under the root. Two objects, so a count that is
    // off by one cannot pass as whole.
    match fail {
        Fail::NoStore => {
            let _ = std::fs::remove_dir_all(dir.join("files"));
        }
        Fail::EmptyStore => {}
        _ => {
            scratch::create_dir(&dir.join("files/sha256"));
            for (hex, body) in OBJECTS {
                scratch::write_file(&dir.join(format!("files/sha256/{hex}")), body);
            }
        }
    }
    let seq = dir.join("sequence.log");
    scratch::write_file(&seq, "");
    scratch::write_file(&dir.join("gcs/bucket"), "boss-offsite-test");
    scratch::write_file(&dir.join("gcs/sa.json"), "{}\n");

    // ---- what the images provide and this host does not
    let bin = dir.join("bin");
    scratch::write_file(
        &dir.join("tmp/find-partial"),
        &format!(
            "{}\n",
            seed.iter()
                .take(seed.len().saturating_sub(1))
                .map(|(name, _)| format!("{}/backup/{name}", dir.display()))
                .collect::<Vec<_>>()
                .join("\n")
        ),
    );
    scratch::write_exec(
        &bin.join("find"),
        "#!/usr/bin/env bash\n\
         if [ \"$BOSS_TEST_FAIL\" = retention-read ] && [ \"${1:-}\" = \"$BOSS_TEST_BACKUP\" ] && [ \"${2:-}\" = -maxdepth ]; then\n\
           cat \"$BOSS_TEST_PARTIAL_FIND\"\n\
           echo 'retention inventory deliberately unread' >&2\n\
           exit 42\n\
         fi\n\
         if [ \"$BOSS_TEST_FAIL\" = tally-read ] && [ \"${1:-}\" = \"$BOSS_TEST_BACKUP\" ] && [ \"${2:-}\" = -mindepth ]; then\n\
           echo '24 notes.txt'\n\
           echo 'find: lost+found: Permission denied' >&2\n\
           exit 1\n\
         fi\n\
         if [ \"$BOSS_TEST_FAIL\" = tally-leading-zero ] && [ \"${1:-}\" = \"$BOSS_TEST_BACKUP\" ] && [ \"${2:-}\" = -mindepth ]; then\n\
           echo '089 notes.txt'\n\
           exit 0\n\
         fi\n\
         PATH=$BOSS_TEST_REAL_PATH\n\
         export PATH\n\
         exec find \"$@\"\n",
    );
    // tar is the real one, except in `archive-short`: there the archive
    // is written from an EMPTY directory, a whole gzip that lists none of
    // the store's objects, which is exactly what the `files` leg's object
    // count exists to refuse.
    scratch::write_exec(
        &bin.join("tar"),
        "#!/usr/bin/env bash\n\
         PATH=$BOSS_TEST_REAL_PATH\n\
         export PATH\n\
         if [ \"$BOSS_TEST_FAIL\" = archive-short ] && [ \"${1:-}\" = -czf ]; then\n\
           empty=$(mktemp -d \"$TMPDIR/empty-store.XXXXXX\")\n\
           exec tar -czf \"$2\" -C \"$empty\" .\n\
         fi\n\
         exec tar \"$@\"\n",
    );
    // gzip is the real one, and its `-t` and `-dc` of a file are recorded,
    // so a test can count the whole reads (each is most of 30 GiB in the
    // pod). In the read modes one read of the one file named errors: a
    // `-dc` gives every byte first and then says what gzip said on
    // 2026-12-27, with the exit status gzip uses.
    scratch::write_exec(
        &bin.join("gzip"),
        "#!/usr/bin/env bash\n\
         PATH=$BOSS_TEST_REAL_PATH\n\
         export PATH\n\
         read=''\n\
         case \"${2:-}\" in\n\
           */.boss-*.partial.*) read=new ;;\n\
           */boss-*.sql.gz) read=kept ;;\n\
         esac\n\
         if [ -n \"$read\" ]; then echo \"read:$read $1\" >> \"$BOSS_TEST_SEQ\"; fi\n\
         case \"$BOSS_TEST_FAIL $read ${1:-}\" in\n\
           'second-read-new new -dc'|'second-read-kept kept -dc')\n\
             gzip -dc \"$2\"; echo 'gzip: crc error' >&2; exit 1 ;;\n\
           'first-read-new new -t') echo 'gzip: crc error' >&2; exit 1 ;;\n\
         esac\n\
         exec gzip \"$@\"\n",
    );
    // The retired boss-gcp leg (backlog 4bf7bdd1) installed openssh-client
    // with apk and shipped over ssh. Both stay as RECORDING shims, so a
    // ship that came back would be seen in the sequence rather than fail
    // on a missing binary.
    scratch::write_exec(
        &bin.join("apk"),
        "#!/usr/bin/env bash\necho \"exec:apk $*\" >> \"$BOSS_TEST_SEQ\"\nexit 0\n",
    );
    // pg_dump writes a real dump, longer than a pipe holds (64 KiB), so
    // a reader that left the verifying pipe early would show as a failed
    // read of a good dump. The `dump` failure mode stops mid-stream and
    // exits non-zero, which `set -e` does NOT catch on the left of a pipe.
    scratch::write_exec(
        &bin.join("pg_dump"),
        "#!/usr/bin/env bash\n\
         echo \"exec:pg_dump\" >> \"$BOSS_TEST_SEQ\"\n\
         echo \"dump-existing:$(find \"$BOSS_TEST_BACKUP\" -maxdepth 1 -type f -name 'boss-*.sql.gz' | wc -l)\" >> \"$BOSS_TEST_SEQ\"\n\
         echo '-- PostgreSQL database dump'\n\
         echo 'CREATE TABLE audit_log ();'\n\
         if [ \"$BOSS_TEST_FAIL\" = \"dump\" ]; then exit 1; fi\n\
         seq -f '-- row %.0f' 1 40000\n\
         if [ \"$BOSS_TEST_FAIL\" = dump-no-trailer ]; then exit 0; fi\n\
         echo '-- PostgreSQL database dump complete'\n\
         if [ \"$BOSS_TEST_FAIL\" = dump-after-trailer ]; then echo 'pg_dump: error: deliberately failed' >&2; exit 3; fi\n\
         exit 0\n",
    );
    scratch::write_exec(
        &bin.join("ssh"),
        "#!/usr/bin/env bash\n\
         cat > /dev/null\n\
         echo \"exec:ship\" >> \"$BOSS_TEST_SEQ\"\n\
         exit 0\n",
    );
    scratch::write_exec(
        &bin.join("gcloud"),
        "#!/usr/bin/env bash\n\
         case \"$1 ${2:-}\" in\n\
           'auth activate-service-account') exit 0 ;;\n\
           'storage cp')\n\
             echo \"exec:upload $(basename \"$3\")\" >> \"$BOSS_TEST_SEQ\"\n\
             if [ \"$BOSS_TEST_FAIL\" = \"upload\" ]; then echo 'upload failed' >&2; exit 1; fi\n\
             exit 0 ;;\n\
           'storage ls') echo \"gs://boss-offsite-test/boss-20260908-091100.sql.gz\"; exit 0 ;;\n\
           'storage rm') exit 0 ;;\n\
           *) exit 0 ;;\n\
         esac\n",
    );
    // The two maintenance helpers, recording the exact call the
    // manifest makes. Both refuse without BOSS_JOBS_URL exactly as the
    // real ones do (exit 78, EX_CONFIG), so a manifest that forgets the
    // env fails here rather than at 09:10 UTC.
    scratch::write_exec(
        &bin.join("boss-maintenance-wrap.sh"),
        "#!/usr/bin/env bash\n\
         echo \"open:$*\" >> \"$BOSS_TEST_SEQ\"\n\
         if [ -z \"${BOSS_JOBS_URL:-}\" ]; then echo 'no BOSS_JOBS_URL' >&2; exit 78; fi\n\
         if [ \"$BOSS_TEST_FAIL\" = \"open\" ]; then echo 'HTTP 400' >&2; exit 22; fi\n\
         exit 0\n",
    );
    scratch::write_exec(&bin.join("boss-step.sh"), STEP_SHIM);
    // age comes from the boss image (pinned in the oss-quickstart
    // Dockerfile, which proves at build time that it encrypts to the
    // tree's recipient). The CI image carries no age, and no private key
    // exists to decrypt with, so this shim RECORDS: the argv, the bytes
    // of the file it was handed as `-R`, and the plaintext it was handed
    // to encrypt. It writes an age-shaped header and never the plaintext.
    scratch::write_exec(
        &bin.join("age"),
        "#!/usr/bin/env bash\n\
         recipient='' out='' in=''\n\
         argv=\"$*\"\n\
         while [ $# -gt 0 ]; do\n\
           case \"$1\" in\n\
             -R) recipient=$2; shift 2 ;;\n\
             -o) out=$2; shift 2 ;;\n\
             *) in=$1; shift ;;\n\
           esac\n\
         done\n\
         echo \"exec:age\" >> \"$BOSS_TEST_SEQ\"\n\
         printf '%s\\n' \"${argv//$BOSS_TEST_DIR\\//}\" > \"$BOSS_TEST_DIR/tmp/age-argv\"\n\
         if [ -n \"$recipient\" ]; then cp -- \"$recipient\" \"$BOSS_TEST_DIR/tmp/age-recipient-seen\"; fi\n\
         cp -- \"${in:-/dev/stdin}\" \"$BOSS_TEST_DIR/tmp/age-plain-seen\"\n\
         if [ \"$BOSS_TEST_FAIL\" = age-fails ]; then echo 'age: error: deliberately failed' >&2; exit 1; fi\n\
         if [ -z \"$out\" ]; then echo 'age shim: no -o' >&2; exit 2; fi\n\
         if [ \"$BOSS_TEST_FAIL\" = age-not-age-file ]; then printf 'not an age file\\n' > \"$out\"; exit 0; fi\n\
         printf 'age-encryption.org/v1\\n-> test-shim-stanza\\n--- shim\\n' > \"$out\"\n\
         exit 0\n",
    );
    // psql reads the largest relations (backlog aeadabe5). It answers
    // the shape the manifest's query asks for — `kind total heap toast
    // indexes rows name`, the database's own row and then relations by
    // size — with MORE relations than the leg keeps, so the bound is
    // the leg's and not the shim's. It records the session options it
    // was handed, so a test can see the read was read-only.
    scratch::write_exec(
        &bin.join("psql"),
        "#!/usr/bin/env bash\n\
         echo \"exec:psql PGOPTIONS=${PGOPTIONS:-}\" >> \"$BOSS_TEST_SEQ\"\n\
         if [ -z \"${DATABASE_URL:-}\" ]; then echo 'psql: no DATABASE_URL' >&2; exit 2; fi\n\
         if [ \"$BOSS_TEST_FAIL\" = relations-read ]; then\n\
           echo 'psql: error: connection to server failed: Connection refused' >&2\n\
           exit 2\n\
         fi\n\
         echo 'database 32212254720 0 0 0 0 boss'\n\
         echo 'relation 30297907200 4000000000 23000000000 3297907200 7932810 public.audit_log'\n\
         if [ \"$BOSS_TEST_FAIL\" = relations-garbled ]; then\n\
           echo 'relation 9000 lots 0 0 1 public.garbled'\n\
         fi\n\
         for i in $(seq 1 20); do\n\
           echo \"relation $((2000 - i)) $((1000 - i)) 0 1000 $i public.filler_$i\"\n\
         done\n\
         exit 0\n",
    );
    scratch::write_exec(
        &bin.join("boss-filesystem-sample.sh"),
        "#!/usr/bin/env bash\necho \"sample:$*\" >> \"$BOSS_TEST_SEQ\"\n\
         if [ \"$BOSS_TEST_FAIL\" = sample ]; then echo 'sample recording failed' >&2; exit 1; fi\nexit 0\n",
    );

    let protected_original = latest.and_then(|name| {
        let path = dir.join("backup").join(name);
        Some((
            path.clone(),
            std::fs::read(&path).ok()?,
            std::fs::read(dir.join("backup/.latest")).ok()?,
        ))
    });
    // ---- run the containers
    let mut ran: Vec<(String, i32)> = Vec::new();
    let mut log = String::new();
    let mut aborted = false;
    for (phase, names) in [("init", INIT_ORDER), ("main", MAIN_ORDER)] {
        for name in names {
            if aborted {
                break;
            }
            // The container's absolute paths, rebased into the scratch
            // dir. /usr/local/bin is where the image puts the
            // maintenance helpers; here it holds the recording shims.
            let script = REBASE.iter().fold(
                container_script(&yaml, name)
                    .replace("/usr/local/bin/", &format!("{}/", bin.display())),
                |s, (from, to)| s.replace(from, &format!("{}/{to}", dir.display())),
            );
            assert_rebased(name, &script, &dir);
            let path = dir.join(format!("{name}.sh"));
            scratch::write_file(&path, &script);
            // THE VOLUME'S OWNER, modelled (review of car c00a39a8, F1).
            // boss-backups mounts root:root 0755 and the pod sets no
            // fsGroup, so only a root leg with the volume mounted
            // read-write may write it; a uid-1500 leg's mktemp there was
            // refused. One uid runs every leg here, so the directory is
            // made unwritable for each leg the real pod would refuse.
            set_dir_mode(
                &dir.join("backup"),
                if writes_the_backups_volume(&yaml, name) {
                    0o755
                } else {
                    0o555
                },
            );
            let out = Command::new("bash")
                .arg(&path)
                .current_dir(&dir)
                .env(
                    "PATH",
                    format!(
                        "{}:{}",
                        bin.display(),
                        std::env::var("PATH").unwrap_or_default()
                    ),
                )
                .env("TMPDIR", dir.join("tmp"))
                .env("BOSS_JOBS_URL", "http://boss-jobs-internal.test:7900")
                .env("BOSS_TEST_SEQ", &seq)
                .env("BOSS_TEST_DIR", &dir)
                .env("BOSS_TEST_FAIL", fail.tag())
                .env("BOSS_TEST_BACKUP", dir.join("backup"))
                .env("BOSS_TEST_PARTIAL_FIND", dir.join("tmp/find-partial"))
                .env(
                    "BOSS_TEST_REAL_PATH",
                    std::env::var("PATH").unwrap_or_default(),
                )
                .env("DATABASE_URL", "postgres://stub/boss")
                .output()
                .expect("bash runs the container script");
            let rc = out.status.code().unwrap_or(-1);
            log.push_str(&format!(
                "== {phase}/{name} (exit {rc})\n{}{}\n",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ));
            set_dir_mode(&dir.join("backup"), 0o755);
            ran.push(((*name).to_string(), rc));
            // Kubernetes: an initContainer that fails stops the pod —
            // no later init container and no main container runs.
            if rc != 0 {
                aborted = true;
            }
        }
    }

    let seq_lines = std::fs::read_to_string(&seq)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    let mut backups: Vec<(String, Vec<String>)> = std::fs::read_dir(dir.join("backup"))
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    let entries = if name.ends_with(".tar.gz") {
                        let out = Command::new("tar")
                            .arg("-tzf")
                            .arg(e.path())
                            .output()
                            .expect("tar lists an archive");
                        String::from_utf8_lossy(&out.stdout)
                            .lines()
                            .map(str::to_string)
                            .collect()
                    } else {
                        Vec::new()
                    };
                    (name, entries)
                })
                .collect()
        })
        .unwrap_or_default();
    backups.sort();
    let latest = std::fs::read_to_string(dir.join("backup/.latest")).ok();
    let latest_files = std::fs::read_to_string(dir.join("backup/.latest-files")).ok();
    let latest_files_objects =
        std::fs::read_to_string(dir.join("backup/.latest-files-objects")).ok();
    let protected_unchanged = protected_original
        .as_ref()
        .is_some_and(|(path, body, marker)| {
            std::fs::read(path).ok().as_deref() == Some(body.as_slice())
                && std::fs::read(dir.join("backup/.latest")).ok().as_deref()
                    == Some(marker.as_slice())
        });
    let latest_auth = std::fs::read_to_string(dir.join("backup/.latest-auth")).ok();
    let age_recipient = std::fs::read(dir.join("tmp/age-recipient-seen")).ok();
    let age_argv = std::fs::read_to_string(dir.join("tmp/age-argv"))
        .ok()
        .map(|s| s.trim().to_string());
    let plain = dir.join("tmp/age-plain-seen");
    let age_plain_entries = if plain.exists() {
        let out = Command::new("tar")
            .arg("-tzf")
            .arg(&plain)
            .output()
            .expect("tar lists the plaintext archive");
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::to_string)
            .collect()
    } else {
        Vec::new()
    };
    let mut shm_left: Vec<String> = std::fs::read_dir(dir.join("shm"))
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    shm_left.sort();
    let _ = std::fs::remove_dir_all(&dir);
    PodRun {
        ran,
        seq: seq_lines,
        log,
        backups,
        latest,
        latest_files,
        latest_files_objects,
        protected_unchanged,
        latest_auth,
        age_recipient,
        age_argv,
        age_plain_entries,
        shm_left,
    }
}

// --------------------------------------------------------------- tests

#[test]
fn pruning_reserves_room_before_dump_even_when_all_previous_dumps_are_recent() {
    let r = run_pod_seeded(
        "prune-before-dump",
        Fail::Nothing,
        &[
            ("boss-20261026-010000.sql.gz", 0),
            ("boss-20261026-020000.sql.gz", 0),
            ("boss-20261026-030000.sql.gz", 0),
            ("boss-20261026-040000.sql.gz", 0),
        ],
    );
    assert!(r.succeeded(), "{}", r.log);
    // The new file is staged outside the final dump roster: only the
    // verified dump may share the volume when pg_dump starts (design
    // 4432148f Q1, 2026-12-07: a dump is 24 GiB, so a third one is a
    // quarter of the claim).
    assert!(
        r.seq.iter().any(|line| line.trim() == "dump-existing:1"),
        "prune must reserve the next dump's slot BEFORE pg_dump, irrespective of age: {:?}\n{}",
        r.seq,
        r.log
    );
    assert!(
        r.backups
            .iter()
            .any(|(name, _)| name == "boss-20261026-040000.sql.gz")
    );
    for gone in [
        "boss-20261026-010000.sql.gz",
        "boss-20261026-020000.sql.gz",
        "boss-20261026-030000.sql.gz",
    ] {
        assert!(!r.backups.iter().any(|(name, _)| name == gone));
        assert!(r.log.contains(gone), "deletion must remain visible");
    }
}

#[test]
fn a_failed_retry_cannot_prune_the_only_verified_dump_for_newer_failed_files() {
    let good = "boss-20261024-091000.sql.gz";
    let r = run_pod_seeded_with_latest(
        "preserve-last-good",
        Fail::DumpTruncated,
        &[
            (good, 49),
            ("boss-20261025-091000.sql.gz", 25),
            ("boss-20261026-091000.sql.gz", 1),
        ],
        Some(good),
    );
    assert!(!r.succeeded());
    assert!(
        r.backups.iter().any(|(name, _)| name == good),
        "only verified backup was pruned: {:?}\n{}",
        r.backups,
        r.log
    );
    assert_eq!(
        r.backups
            .iter()
            .filter(|(name, _)| name.ends_with(".sql.gz"))
            .count(),
        1,
        "failed retry must remove only its own unfinished output and retain the protected backup: {:?}\n{}",
        r.backups,
        r.log
    );
    assert!(!r.ran_container("offsite-gcs"));
    assert!(!r.ran_container("close-packet"));
    assert!(
        r.protected_unchanged,
        "the original verified dump and marker bytes must survive failure"
    );
    assert!(
        r.latest
            .as_deref()
            .is_some_and(|path| path.trim().ends_with(good))
    );
    assert!(
        !r.backups.iter().any(|(name, _)| name.contains(".partial.")),
        "own unfinished output must be removed: {:?}",
        r.backups
    );
}

#[test]
fn existing_dumps_without_a_verified_latest_marker_are_not_pruned_by_guess() {
    let r = run_pod_seeded_with_latest(
        "missing-last-good",
        Fail::Nothing,
        &[
            ("boss-20261024-091000.sql.gz", 49),
            ("boss-20261025-091000.sql.gz", 25),
            ("boss-20261026-091000.sql.gz", 1),
        ],
        None,
    );
    assert!(
        !r.succeeded(),
        "missing last-good evidence must refuse before deleting: {}",
        r.log
    );
    assert!(r.position("exec:pg_dump").is_none());
    assert_eq!(
        r.backups
            .iter()
            .filter(|(name, _)| name.ends_with(".sql.gz"))
            .count(),
        3
    );
}

/// THE FIRST NIGHT ON A FRESH CLAIM (backlog aa52a676, car 2). The
/// volume holds no dump and no marker, so there is no verified copy for
/// `.latest` to protect and the check has nothing to judge: the run goes
/// through on the check as it stands, not on an exception made for it.
/// The night after is an ordinary one: the same volume with its marker
/// gone is refused, so "no marker" passes only where no dump stands.
#[test]
fn the_first_run_on_an_empty_claim_passes_the_latest_check_and_arms_it() {
    let first = run_pod("fresh-claim", Fail::Nothing);
    assert!(first.succeeded(), "{}", first.log);
    assert!(
        first.seq.iter().any(|s| s.trim() == "dump-existing:0"),
        "the claim starts empty: {:?}",
        first.seq
    );
    assert!(!first.log.contains("pruning "), "{}", first.log);
    let dumps = dumps_of(&first);
    assert_eq!(dumps.len(), 1, "{dumps:?}");
    let marker = first.latest.as_deref().unwrap_or_default();
    assert_eq!(
        marker.trim_end().rsplit('/').next(),
        Some(dumps[0]),
        "the verified first dump is what the next night protects"
    );
    assert!(first.latest_files.is_some());
    assert!(
        first.latest_files_objects.is_some(),
        "the first archive's count is what the next night is held to"
    );

    // A fixed older name: the first run's own could share this run's
    // second, and the name-collision refusal would answer instead.
    let unmarked = run_pod_seeded_with_latest(
        "fresh-claim-marker-lost",
        Fail::Nothing,
        &[("boss-20261215-091000.sql.gz", 24)],
        None,
    );
    assert!(!unmarked.succeeded(), "{}", unmarked.log);
    assert!(
        unmarked
            .log
            .contains("REFUSED: existing dumps have no single last verified marker"),
        "{}",
        unmarked.log
    );
}

#[test]
fn invalid_or_missing_last_good_targets_refuse_before_any_deletion() {
    for marker in [
        "boss-missing.sql.gz",
        "../outside.sql.gz",
        "boss-missing.sql.gz\nsecond-line",
    ] {
        let r = run_pod_seeded_with_latest(
            "bad-last-good",
            Fail::Nothing,
            &[
                ("boss-20261024-091000.sql.gz", 49),
                ("boss-20261025-091000.sql.gz", 25),
                ("boss-20261026-091000.sql.gz", 1),
            ],
            Some(marker),
        );
        assert!(!r.succeeded(), "{marker}: {}", r.log);
        assert!(r.position("exec:pg_dump").is_none(), "{marker}: {}", r.log);
        assert_eq!(
            r.backups
                .iter()
                .filter(|(name, _)| name.ends_with(".sql.gz"))
                .count(),
            3,
            "{marker}: {}",
            r.log
        );
    }
}

#[test]
fn last_good_marker_and_target_symlinks_refuse_without_pruning() {
    for fail in [Fail::LatestSymlink, Fail::LatestTargetSymlink] {
        let good = "boss-20261024-091000.sql.gz";
        let r = run_pod_seeded_with_latest(
            "symlink-last-good",
            fail,
            &[
                (good, 49),
                ("boss-20261025-091000.sql.gz", 25),
                ("boss-20261026-091000.sql.gz", 1),
            ],
            Some(good),
        );
        assert!(!r.succeeded(), "{}", r.log);
        assert!(r.position("exec:pg_dump").is_none());
        assert_eq!(
            r.backups
                .iter()
                .filter(|(name, _)| name.ends_with(".sql.gz"))
                .count(),
            3,
            "{}",
            r.log
        );
    }
}

#[test]
fn partial_failed_retention_inventory_never_prunes_or_starts_a_dump() {
    let good = "boss-20261024-091000.sql.gz";
    let r = run_pod_seeded_with_latest(
        "partial-retention-read",
        Fail::RetentionRead,
        &[
            (good, 49),
            ("boss-20261023-091000.sql.gz", 73),
            ("boss-20261025-091000.sql.gz", 25),
            ("boss-20261026-091000.sql.gz", 1),
        ],
        Some(good),
    );
    assert!(
        !r.succeeded(),
        "an unread inventory must stop before mutation: {:?}\n{:?}\n{}",
        r.seq,
        r.backups,
        r.log
    );
    assert!(
        r.log.contains("retention inventory deliberately unread"),
        "{}",
        r.log
    );
    assert!(r.position("exec:pg_dump").is_none(), "{:?}", r.seq);
    assert_eq!(
        r.backups
            .iter()
            .filter(|(name, _)| name.ends_with(".sql.gz"))
            .count(),
        4,
        "{:?}\n{}",
        r.backups,
        r.log
    );
    assert!(
        r.latest
            .as_deref()
            .is_some_and(|path| path.trim().ends_with(good))
    );
    assert!(!r.ran_container("offsite-gcs"));
    assert!(!r.ran_container("close-packet"));
    assert!(
        r.protected_unchanged,
        "unread retention must preserve original dump and marker bytes"
    );
}

#[test]
fn mounted_samples_surround_backup_work_and_never_finish_a_failed_leg() {
    let good = run_pod("fs-lifecycle", Fail::Nothing);
    assert!(good.succeeded(), "{}", good.log);
    let start = good
        .seq
        .iter()
        .position(|s| s.starts_with("sample:") && s.ends_with(" start"))
        .expect("start statfs after native packet opens");
    let final_sample = good
        .seq
        .iter()
        .position(|s| s.starts_with("sample:") && s.ends_with(" final"))
        .expect("final mounted statfs after all backup writes");
    assert!(
        good.position("open:").unwrap() < start && start < good.position("exec:pg_dump").unwrap()
    );
    assert!(
        good.position("exec:upload").unwrap() < final_sample
            && final_sample < good.position("close:").unwrap()
    );
    for failed in [Fail::DumpTruncated, Fail::Upload, Fail::NoStore] {
        let r = run_pod("fs-failed-leg", failed);
        assert!(
            r.seq
                .iter()
                .any(|s| s.starts_with("sample:") && s.ends_with(" start")),
            "retain dated start evidence: {:?}",
            r.seq
        );
        assert!(
            !r.seq
                .iter()
                .any(|s| s.starts_with("sample:") && s.ends_with(" final")),
            "failed work cannot leave reusable final evidence: {:?}",
            r.seq
        );
    }
    let capture_failure = run_pod("fs-recording-failed", Fail::SampleCapture);
    assert!(
        capture_failure.succeeded(),
        "visibility must not stop the backup: {}",
        capture_failure.log
    );
    assert_eq!(capture_failure.closes().len(), 1);
    let docker =
        std::fs::read_to_string(repo_root().join("infra/oss-quickstart/Dockerfile")).unwrap();
    assert!(
        docker.contains("COPY infra/boss-filesystem-sample.sh /usr/local/bin/"),
        "the image must carry the executed recorder"
    );
    let yaml = manifest();
    let sources: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(repo_root().join("infra/estate/mounted-volume-sources.json"))
            .unwrap(),
    )
    .unwrap();
    let source = &sources[0];
    assert_eq!(sources.as_array().unwrap().len(), 1);
    let native_call = format!(
        "sample:{} {} {} ",
        source["workflow"].as_str().unwrap(),
        source["step"].as_str().unwrap(),
        source["claim"].as_str().unwrap()
    );
    assert!(
        good.seq[start].starts_with(&native_call)
            && good.seq[final_sample].starts_with(&native_call),
        "mounted producer registry and actual native calls drifted: {} / {:?}",
        source,
        good.seq
    );
    // The claim the samples name is the claim the Job writes: a sample
    // under any other name reads as no reading at all (volume-sample.jq
    // checks it against the live volume), so the three move together
    // (backlog aa52a676, car 2).
    let mounted = pod_spec(&yaml)["volumes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "backups")
        .expect("the pod mounts a volume named backups")["persistentVolumeClaim"]["claimName"]
        .clone();
    assert_eq!(source["claim"], mounted, "{source}");
    assert!(yaml.contains(&format!(
        "  name: {}\n",
        source["cronjob"].as_str().unwrap()
    )));
    assert!(yaml.contains(&format!(
        "  namespace: {}\n",
        source["namespace"].as_str().unwrap()
    )));
    let step = std::fs::read_to_string(repo_root().join("infra/boss-step.sh")).unwrap();
    let dockerfile =
        std::fs::read_to_string(repo_root().join("infra/oss-quickstart/Dockerfile")).unwrap();
    assert!(
        dockerfile.contains("COPY infra/lib/jq.sh /usr/local/bin/lib/jq.sh"),
        "the mounted metadata recorder carries the shared document guard in its production image"
    );
    assert!(
        step.contains(&format!(
            "ACTOR=\"${{BOSS_STEP_ACTOR:-{}}}\"",
            source["actor"].as_str().unwrap()
        )),
        "the registry expects the native signing actor, {source}"
    );
    assert_eq!(
        yaml.matches("metadata.labels['batch.kubernetes.io/controller-uid']")
            .count(),
        2,
        "both mounted stages record actual controller Job UID"
    );
    assert_eq!(
        yaml.matches("metadata.uid").count(),
        2,
        "both mounted stages record actual Pod UID"
    );
}

/// THE DEFECT, DIRECTLY: a healthy nightly run must open a packet
/// before it dumps, and close it green only after the offsite leg.
#[test]
fn a_healthy_run_opens_a_packet_and_closes_it_green() {
    let r = run_pod("green", Fail::Nothing);
    assert!(
        r.succeeded(),
        "every container must pass on the happy path:\n{}",
        r.log
    );

    let opens = r.opens();
    assert_eq!(
        opens.len(),
        1,
        "the run must open exactly one packet: {opens:?}\n{}",
        r.log
    );
    assert!(
        opens[0].contains(KIND),
        "the packet must be of kind `{KIND}` — the kind the retired boss-gcp timer filed and \
         the silence sweep still watches: {}",
        opens[0]
    );

    let open = r.position("open:").expect("the open is in the sequence");
    let dump = r.position("exec:pg_dump").expect("the dump ran");
    assert!(
        open < dump,
        "the packet must open BEFORE the dump, so a run that dies in the dump still has \
         somewhere to be seen.\nsequence: {:?}",
        r.seq
    );

    let closes = r.closes();
    assert_eq!(
        closes.len(),
        1,
        "exactly one call must close the packet: {closes:?}\n{}",
        r.log
    );
    let close = closes[0];
    assert!(
        close.contains(KIND) && close.contains(" run "),
        "the close must complete the `run` step of the SAME kind the open filed: {close}"
    );
    assert!(
        close.contains("result=ok"),
        "the close must record result=ok — the maintenance protocol routes its `completed` \
         terminal on that exact word: {close}"
    );
    assert!(
        close.contains("dump=boss-") && close.contains(".sql.gz"),
        "the packet must carry the dump THIS run produced, by name: {close}"
    );
    assert!(
        close.contains("size="),
        "the packet must carry the dump's size: {close}"
    );
    assert!(
        close.contains(" offsite=gcs "),
        "the packet must name where the dump went — the GCS bucket, and nothing else \
         (backlog 4bf7bdd1): {close}"
    );

    let upload = r.position("exec:upload").expect("the GCS upload ran");
    let closed = r.position("close:").expect("the close is in the sequence");
    assert!(
        dump < upload && upload < closed,
        "ordering must be dump -> offsite -> close. A packet that closes before the offsite \
         leg finishes is a backup that looks present.\nsequence: {:?}",
        r.seq
    );
}

/// David, 2026-10-01 (backlog 4bf7bdd1): "boss-gcp doesn't need to be
/// storage backup." The GCS bucket is the off-site copy. The leg that
/// shipped each dump to boss-gcp over a deposit-only ssh key is gone:
/// a healthy run installs no ssh client and ships nothing over ssh, the
/// manifest mounts no deposit key and dials no host, and the packet says
/// the dump went to `gcs` alone.
#[test]
fn the_dump_goes_offsite_to_the_gcs_bucket_alone() {
    let r = run_pod("gcs-alone", Fail::Nothing);
    assert!(r.succeeded(), "the healthy run failed:\n{}", r.log);
    assert!(
        r.position("exec:ship").is_none() && r.position("exec:apk").is_none(),
        "the run installed an ssh client or shipped over ssh — the boss-gcp leg is retired:\n\
         sequence: {:?}",
        r.seq
    );
    assert!(
        r.position("exec:upload boss-").is_some(),
        "the dump must still reach the bucket: {:?}",
        r.seq
    );
    let yaml = manifest();
    for gone in [
        "boss-backup-key",
        "ssh -i",
        "ConnectTimeout",
        "mountPath: /keys",
    ] {
        assert!(
            !yaml.contains(gone),
            "{MANIFEST} still carries `{gone}` — the boss-gcp leg is retired (backlog 4bf7bdd1)"
        );
    }
    let close = r.closes()[0].clone();
    assert!(
        close.contains(" offsite=gcs ") && !close.contains("boss-gcp"),
        "the packet's offsite field reads `gcs` alone: {close}"
    );
}

/// THE PROPERTY THE MANIFEST IS WRITTEN AROUND: a dump that dies
/// mid-stream leaves a VALID gzip, so only pg_dump's own trailer
/// catches it. When it does, the packet must not close green.
#[test]
fn a_truncated_dump_never_closes_the_packet_green() {
    let r = run_pod("truncated", Fail::DumpTruncated);
    assert!(
        !r.succeeded(),
        "a truncated dump must fail the Job loudly — a backup that looks present is worse \
         than none:\n{}",
        r.log
    );
    assert!(
        !r.opens().is_empty(),
        "the failing run must still have opened its packet, or nothing records that it ran \
         at all:\n{}",
        r.log
    );
    assert!(
        !r.ran_container("close-packet"),
        "the closer ran after a failed dump. Kubernetes stops the pod at a failed \
         initContainer, so the closer must sit AFTER every leg it vouches for:\n{}",
        r.log
    );
    assert!(
        r.closes().is_empty(),
        "a failed run closed its packet: {:?}\nIt must stay open — the next successful run's \
         wrap reuses it (the recovery boss-maintenance-wrap.sh documents), and the silence \
         sweep can see it meanwhile.\n{}",
        r.closes(),
        r.log
    );
}

/// EVERY VERIFYING READ COUNTS (backlog 902135d3). On 2026-12-27 a dump
/// passed `gzip -t`, the next whole read of it printed `gzip: crc error`,
/// and it was published and uploaded as verified: that read stood on the
/// left of a pipe. Whatever fails, the leg names the file and the status,
/// nothing is published, and the older verified dump stays. When it is
/// the older one that fails, nothing is pruned and no new dump starts.
fn assert_the_dump_leg_refuses(fail: Fail, new_dump_starts: bool, says: &str) {
    let older = "boss-20261225-091010.sql.gz";
    let good = "boss-20261226-091010.sql.gz";
    let tag = fail.tag();
    let r = run_pod_seeded(&format!("checks-{tag}"), fail, &[(older, 48), (good, 24)]);
    assert_eq!(
        r.ran.last(),
        Some(&("dump".to_string(), 1)),
        "{tag}: the dump leg must fail the Job:\n{}",
        r.log
    );
    let file = if new_dump_starts { ".partial." } else { good };
    assert!(
        r.log
            .lines()
            .any(|l| l.starts_with("REFUSED: ") && l.contains(file) && l.contains(says)),
        "{tag}: one REFUSED line must name {file} and say {says:?}:\n{}",
        r.log
    );
    assert!(!r.log.contains("verified complete"), "{tag}:\n{}", r.log);
    assert_eq!(
        r.position("exec:pg_dump").is_some(),
        new_dump_starts,
        "{tag}: whether a new dump started"
    );
    assert_eq!(r.position("exec:upload"), None, "{tag}: it was uploaded");
    assert!(r.closes().is_empty(), "{tag}: {:?}", r.closes());
    assert!(r.protected_unchanged, "{tag}: the older dump or its marker");
    let kept = if new_dump_starts {
        vec![good]
    } else {
        vec![older, good]
    };
    assert_eq!(dumps_of(&r), kept, "{tag}: what the volume keeps");
    assert!(
        r.partials().is_empty(),
        "{tag}: an unfinished dump was left: {:?}",
        r.partials()
    );
}

#[test]
fn a_new_dump_whose_second_read_errors_is_not_verified() {
    assert_the_dump_leg_refuses(Fail::SecondReadNew, true, "gzip -dc exited 1");
}

#[test]
fn a_protected_dump_whose_second_read_errors_stops_the_run_before_the_prune() {
    assert_the_dump_leg_refuses(Fail::SecondReadKept, false, "gzip -dc exited 1");
}

#[test]
fn a_dump_whose_first_read_errors_is_refused_by_name() {
    assert_the_dump_leg_refuses(Fail::FirstReadNew, true, "gzip -t exited 1");
}

#[test]
fn a_whole_gzip_without_the_trailer_is_refused_new_and_protected() {
    assert_the_dump_leg_refuses(Fail::DumpNoTrailer, true, "trailer");
    assert_the_dump_leg_refuses(Fail::KeptNoTrailer, false, "trailer");
}

/// The trailer is pg_dump's last line and not its last act: a failure
/// after it leaves a dump that reads whole, and only the status tells.
#[test]
fn a_pg_dump_that_exits_non_zero_after_its_trailer_is_refused() {
    assert_the_dump_leg_refuses(Fail::DumpFailsAfterTrailer, true, "pg_dump exited 3");
}

#[test]
fn a_pg_dump_that_dies_mid_stream_is_refused_by_its_status() {
    assert_the_dump_leg_refuses(Fail::DumpTruncated, true, "pg_dump exited 1");
}

/// Counting the reads must not add one: a whole read of a dump is most
/// of 30 GiB, so each dump is read twice, as before, and no more.
#[test]
fn a_good_night_reads_each_dump_twice_and_no_more() {
    let r = run_pod_seeded(
        "two-reads",
        Fail::Nothing,
        &[("boss-20261226-091010.sql.gz", 24)],
    );
    assert!(r.succeeded(), "{}", r.log);
    assert!(r.log.contains("verified complete"), "{}", r.log);
    let reads: Vec<&str> = r
        .seq
        .iter()
        .filter(|l| l.starts_with("read:"))
        .map(String::as_str)
        .collect();
    assert_eq!(
        reads,
        [
            "read:kept -t",
            "read:kept -dc",
            "read:new -t",
            "read:new -dc"
        ],
        "{}",
        r.log
    );
}

/// The offsite leg failing: the dump is good, the run is not, and the
/// packet must not say ok.
#[test]
fn a_failed_offsite_leg_never_closes_the_packet_green() {
    let r = run_pod("upload", Fail::Upload);
    assert!(
        !r.succeeded(),
        "a failed upload leg must fail the Job:\n{}",
        r.log
    );
    assert!(
        r.closes().is_empty(),
        "the packet closed despite a failed upload leg: {:?}\n{}",
        r.closes(),
        r.log
    );
}

/// CLAUDE.md §Diagnosis, "an arm that needs the patient is not an arm".
/// The packet is visibility, never a precondition: a jobs API that
/// refuses the open (400, the shape an unseeded kind produces — it cost
/// boss-ml-inference-batch 23 nights) must not stop the backup.
#[test]
fn a_refused_packet_does_not_stop_the_backup() {
    let r = run_pod("refused", Fail::Open);
    assert!(
        r.succeeded(),
        "the backup must run when its packet cannot be opened. A visibility fault that stops \
         the executor is the outage:\n{}",
        r.log
    );
    assert!(
        r.position("exec:pg_dump").is_some() && r.position("exec:upload").is_some(),
        "every leg must still have run:\nsequence: {:?}\n{}",
        r.seq,
        r.log
    );
}

/// The mirror image, and the reason the closer is LAST rather than
/// hard: a jobs API that is dark when the run finishes must not fail a
/// Job whose backup succeeded. `backoffLimit: 1` would otherwise re-run
/// the whole dump-and-ship for a lost HTTP call.
#[test]
fn a_packet_that_will_not_close_does_not_fail_a_good_backup() {
    let r = run_pod("dark", Fail::Close);
    assert!(
        r.succeeded(),
        "the closer must exit 0 when the SoR is dark: the dump ran, shipped and uploaded, and \
         only this run's visibility is lost. Failing here re-runs a good backup:\n{}",
        r.log
    );
    assert_eq!(
        r.closes().len(),
        1,
        "the close must still have been attempted, and its failure logged:\n{}",
        r.log
    );
}

/// The ordering guarantee, stated in the manifest's own shape. The dump
/// must be an initContainer ahead of the offsite legs — sibling
/// containers in a Pod start together, so a main-container upload could
/// run while pg_dump was still writing.
#[test]
fn the_manifest_orders_the_legs_and_closes_last() {
    let yaml = manifest();
    assert_eq!(
        container_names(&yaml, "initContainers"),
        INIT_ORDER,
        "the initContainers must be exactly {INIT_ORDER:?}, in that order: the packet opens \
         first, the dump is ordered ahead of the offsite legs, and everything the closer \
         vouches for happens before it"
    );
    assert_eq!(
        container_names(&yaml, "containers"),
        MAIN_ORDER,
        "the only main container must be the closer. It runs if and only if every \
         initContainer passed, which is what makes `result=ok` true when it writes it"
    );
}

/// The artefact verification is the reason this file is careful. It
/// must survive every change to the packet wiring.
#[test]
fn the_artefact_verification_survives() {
    let dump = container_script(&manifest(), "dump");
    assert!(
        dump.contains("gzip -t \"$1\"") && dump.contains("\nverify_dump \"$OUT\"\n"),
        "the dump must still prove the gzip stream is whole — `set -e` does not fire for the \
         LEFT side of a pipe, so a pg_dump that died mid-stream left a truncated .gz and a Job \
         that reported success"
    );
    assert!(
        dump.contains("PostgreSQL database dump complete"),
        "the dump must still check pg_dump's own trailer: a truncated dump is a VALID gzip, so \
         `gzip -t` alone cannot see it"
    );
    assert!(
        dump.contains("echo \"$OUT\" > /backup/.latest"),
        "the dump must still name the file THIS run produced, so the upload leg cannot quietly \
         ship yesterday's"
    );
}

/// Both boss-image containers must name the system of record. The
/// helpers refuse without it (deliberately — 21 nightly packets once
/// landed on a non-authoritative instance behind a localhost default),
/// and a CronJob inherits no systemd drop-in.
#[test]
fn the_packet_containers_name_the_system_of_record() {
    let yaml = manifest();
    let count = yaml.matches("name: BOSS_JOBS_URL").count();
    assert!(
        count >= 2,
        "both the opener and the closer must declare BOSS_JOBS_URL (found {count}). \
         boss-maintenance-wrap.sh and boss-step.sh have no default and exit 78 without it."
    );
    assert!(
        yaml.contains("boss-jobs-internal.boss.svc.cluster.local:7900"),
        "the packet containers must point at the in-cluster jobs API by service DNS, the way \
         every sibling CronJob does"
    );
}

// ------------------------------------------------------ the file store

impl PodRun {
    /// The dump this run left, by name.
    fn dump(&self) -> Option<&str> {
        self.backups
            .iter()
            .map(|(n, _)| n.as_str())
            .find(|n| n.starts_with("boss-") && n.ends_with(".sql.gz"))
    }
    /// The file-store archive this run left, and what it holds.
    fn archive(&self) -> Option<&(String, Vec<String>)> {
        self.backups
            .iter()
            .find(|(n, _)| n.starts_with("boss-files-") && n.ends_with(".tar.gz"))
    }
}

/// THE DEFECT (backlog 6280be03): boss-backup.yaml was pg_dump only, so
/// once file_refs is switched on a restore would bring back every
/// `file_refs` row pointing at bytes nobody kept. A healthy run must
/// leave the store's objects in an archive stamped like the dump it
/// pairs with, ship it offsite, and say so on the packet.
#[test]
fn a_healthy_run_archives_the_file_store_beside_its_dump() {
    let r = run_pod("files", Fail::Nothing);
    assert!(r.succeeded(), "the happy path must pass:\n{}", r.log);
    let dump = r.dump().expect("the run left its dump");
    let stamp = dump
        .strip_prefix("boss-")
        .and_then(|s| s.strip_suffix(".sql.gz"))
        .expect("the dump is boss-<stamp>.sql.gz");
    let (archive, entries) = r.archive().unwrap_or_else(|| {
        panic!(
            "no file-store archive on the volume: {:?}\n{}",
            r.backups, r.log
        )
    });
    assert_eq!(
        archive,
        &format!("boss-files-{stamp}.tar.gz"),
        "the archive must carry the stamp of the dump it restores with"
    );
    for (hex, _) in OBJECTS {
        assert!(
            entries
                .iter()
                .any(|e| e.trim_start_matches("./") == format!("sha256/{hex}")),
            "object sha256/{hex} is missing from {archive}: {entries:?}"
        );
    }
    assert!(
        r.seq.iter().any(|l| l == &format!("exec:upload {archive}")),
        "the archive must go offsite with the dump: {:?}",
        r.seq
    );
    let closes = r.closes();
    assert!(
        closes.len() == 1 && closes[0].contains(&format!("files={archive}")),
        "the packet must name the archive this run produced: {closes:?}"
    );
}

/// The day the store is switched on it holds nothing, and that is a
/// good backup, not a failure: it must pass and still leave an archive.
#[test]
fn an_empty_store_is_a_good_backup() {
    let r = run_pod("files-empty", Fail::EmptyStore);
    assert!(r.succeeded(), "an empty store must back up:\n{}", r.log);
    assert!(
        r.archive().is_some(),
        "an empty store still leaves an (empty) archive: {:?}",
        r.backups
    );
    assert_eq!(r.closes().len(), 1, "{}", r.log);
}

/// A pod without the store's volume would archive an empty directory
/// and report a backup of an empty store. It must fail instead, before
/// anything goes offsite, and never close green.
#[test]
fn a_missing_store_never_closes_the_packet_green() {
    let r = run_pod("files-missing", Fail::NoStore);
    assert!(
        !r.succeeded(),
        "a backup without the file store must fail the Job:\n{}",
        r.log
    );
    assert!(
        !r.ran_container("offsite-gcs"),
        "nothing may ship when the store was not archived:\n{}",
        r.log
    );
    assert!(r.closes().is_empty(), "{:?}\n{}", r.closes(), r.log);
}

// ------------------------------------------------------------ retention

/// THE DEFECT (backlog 3be7e44e, estate alarm, measured 2026-10-09).
/// boss/boss-backups (19.5 GiB) fell under its 4 GiB floor: the dump leg
/// kept FIFTEEN nights (`-mtime +14`) while the nightly dump grew from
/// 105M on 2026-09-20 to 1.6G on 2026-10-09, so every night added a dump
/// far larger than the one it pruned — used 8.70 GiB on 10-03, 15.57 GiB
/// on 10-09, read off the run step of each maintenance-backup packet.
/// The GCS bucket is the one offsite copy and keeps 21 dumps, so the
/// volume's local history was a second copy of what the bucket holds.
/// It kept the three newest dumps from then until design 4432148f Q1
/// (David, 2026-12-07): by then a dump was 24 GiB (17G on 2026-11-25),
/// three of them were about 70 of the 80.36 GiB the claim used, and a
/// third local copy of what the bucket keeps 21 of cost a quarter of the
/// claim. It now keeps two: the prune leaves only the verified `.latest`
/// before the new dump is written, so the volume holds two at the peak
/// and after the run, and never fewer than one verified local copy.
#[test]
fn the_volume_keeps_the_verified_dump_and_tonights() {
    let r = run_pod_seeded(
        "retention",
        Fail::Nothing,
        &[
            ("boss-20261008-091012.sql.gz", 25),
            ("boss-20261007-091013.sql.gz", 49),
            ("boss-20261006-091011.sql.gz", 73),
            ("boss-20260926-091010.sql.gz", 313),
        ],
    );
    assert!(r.succeeded(), "the happy path must pass:\n{}", r.log);
    let dumps: Vec<&str> = r
        .backups
        .iter()
        .map(|(n, _)| n.as_str())
        .filter(|n| {
            n.starts_with("boss-") && !n.starts_with("boss-files-") && n.ends_with(".sql.gz")
        })
        .collect();
    assert_eq!(
        dumps.len(),
        2,
        "the volume must hold tonight's dump and the verified one before it, and no older — the \
         bucket keeps 21, and three local 24 GiB dumps were about 70 GiB of boss-backups \
         (4432148f): {dumps:?}\n{}",
        r.log
    );
    assert!(
        r.seq.iter().any(|line| line.trim() == "dump-existing:1"),
        "only the verified dump may be on the volume while pg_dump writes, so the peak is two: \
         {:?}\n{}",
        r.seq,
        r.log
    );
    assert!(
        dumps.contains(&"boss-20261008-091012.sql.gz"),
        "the verified .latest dump must stay: {dumps:?}"
    );
    for gone in [
        "boss-20261007-091013.sql.gz",
        "boss-20261006-091011.sql.gz",
        "boss-20260926-091010.sql.gz",
    ] {
        assert!(
            r.log.contains(gone),
            "the prune of {gone} must be printed, never silent:\n{}",
            r.log
        );
    }
}

/// The seeded dumps the `KEEP_DUMPS` tests start from, newest first;
/// the newest is the verified `.latest`.
const FOUR_NIGHTS: [(&str, u64); 4] = [
    ("boss-20261008-091012.sql.gz", 25),
    ("boss-20261007-091013.sql.gz", 49),
    ("boss-20261006-091011.sql.gz", 73),
    ("boss-20260926-091010.sql.gz", 313),
];

/// The real manifest with its one `KEEP_DUMPS=2` line set to `n`. It
/// panics unless exactly one such line exists, because the recovery
/// sheet reads the count off that line (infra/recovery/re-entry.toml)
/// and gate 674e0184 went red when the line it read was deleted.
fn manifest_keeping(n: u32) -> String {
    let yaml = manifest();
    let lines: Vec<&str> = yaml
        .lines()
        .filter(|l| l.trim() == "KEEP_DUMPS=2")
        .collect();
    assert_eq!(
        lines.len(),
        1,
        "the dump leg must state its count on exactly one KEEP_DUMPS=2 line: {lines:?}"
    );
    yaml.replace(lines[0], &lines[0].replace("=2", &format!("={n}")))
}

fn dumps_of(r: &PodRun) -> Vec<&str> {
    r.backups
        .iter()
        .map(|(n, _)| n.as_str())
        .filter(|n| {
            n.starts_with("boss-") && !n.starts_with("boss-files-") && n.ends_with(".sql.gz")
        })
        .collect()
}

/// The prune keeps the count its `KEEP_DUMPS` line states, so the line
/// the recovery sheet prints is the number the volume holds — set to
/// three, the verified dump, one other and tonight's remain.
#[test]
fn the_dump_prune_keeps_the_count_its_keep_dumps_line_states() {
    let r = run_manifest_with_markers(
        manifest_keeping(3),
        "keep-three",
        Fail::Nothing,
        &FOUR_NIGHTS,
        Some(FOUR_NIGHTS[0].0),
        &[],
    );
    assert!(r.succeeded(), "the happy path must pass:\n{}", r.log);
    let dumps = dumps_of(&r);
    assert_eq!(
        dumps.len(),
        3,
        "KEEP_DUMPS=3 keeps three: {dumps:?}\n{}",
        r.log
    );
    assert!(
        dumps.contains(&FOUR_NIGHTS[0].0) && dumps.contains(&FOUR_NIGHTS[1].0),
        "the verified dump and the newest other stay: {dumps:?}"
    );
    assert!(
        r.seq.iter().any(|line| line.trim() == "dump-existing:2"),
        "two dumps stand while pg_dump writes the third: {:?}\n{}",
        r.seq,
        r.log
    );
}

/// Under two, the prune would delete the only verified dump before its
/// replacement exists. The leg refuses before it prunes or dumps.
#[test]
fn a_keep_dumps_under_two_is_refused_before_anything_is_pruned() {
    let r = run_manifest_with_markers(
        manifest_keeping(1),
        "keep-one",
        Fail::Nothing,
        &FOUR_NIGHTS,
        Some(FOUR_NIGHTS[0].0),
        &[],
    );
    assert!(!r.succeeded(), "KEEP_DUMPS=1 must refuse:\n{}", r.log);
    assert!(
        r.log
            .contains("REFUSED: KEEP_DUMPS=1 would prune the only verified dump"),
        "the refusal names the count:\n{}",
        r.log
    );
    assert_eq!(
        dumps_of(&r).len(),
        4,
        "nothing is pruned on a refusal: {:?}\n{}",
        r.backups,
        r.log
    );
    assert!(
        !r.seq.iter().any(|line| line.starts_with("exec:pg_dump")),
        "no dump starts on a refusal: {:?}",
        r.seq
    );
}

// ---------------------------------------- the volume fills (fdde3291)
//
// ESTATE ALARM fdde3291 (2026-12-06): boss/boss-backups at 98.2 GiB had
// 17.9 GiB free against a 19.6 GiB floor, growing 2.2-2.6 GiB a day,
// full about 2026-12-13, and 100Gi is already the ceiling of the
// expansion door. Design 494c442d, decided 2026-12-06: measure what
// fills the volume (Q1), keep ONE local file-store archive and sweep
// leaked partial dumps (Q2), write the 100Gi claim back (Q3).

/// The seeded `.latest` dump every test below starts from.
const LAST_GOOD: &str = "boss-20261205-091000.sql.gz";

impl PodRun {
    /// Every file-store archive the run left, by name.
    fn archives(&self) -> Vec<&str> {
        self.backups
            .iter()
            .map(|(n, _)| n.as_str())
            .filter(|n| n.starts_with("boss-files-") && n.ends_with(".tar.gz"))
            .collect()
    }
    /// Every partial dump the run left, by name.
    fn partials(&self) -> Vec<&str> {
        self.backups
            .iter()
            .map(|(n, _)| n.as_str())
            .filter(|n| n.starts_with(".boss-") && n.contains(".partial."))
            .collect()
    }
    /// What one container printed: its section of the log.
    fn container_log(&self, name: &str) -> &str {
        let at = self
            .log
            .find(&format!("/{name} (exit "))
            .unwrap_or_else(|| panic!("container {name} did not run:\n{}", self.log));
        let rest = &self.log[at..];
        let end = rest[1..].find("\n== ").map_or(rest.len(), |e| e + 1);
        &rest[..end]
    }
}

/// Q2: each archive is a FULL copy of the file store. It was first sized
/// at about 13 GiB, so three at up to 40 GiB of this volume; by
/// subtraction from the measured dumps (design 4432148f, 2026-12-07:
/// three 23-24 GiB dumps of 80.36 GiB used) they were nearer 3 GiB each,
/// and the dumps were what filled it. One is still all the volume needs.
/// The bucket keeps three, and the newest archive holds every object any
/// dump younger than 30 days points to, so the volume keeps exactly the
/// archive this run just
/// verified — by count and name, not by age (`-mtime +2` kept every
/// retried run's archive for three days).
#[test]
fn the_volume_keeps_only_the_archive_this_run_verified() {
    let old = [
        "boss-files-20261205-091000.tar.gz",
        "boss-files-20261204-091000.tar.gz",
        "boss-files-20261203-091000.tar.gz",
    ];
    let r = run_pod_seeded_with_latest(
        "one-archive",
        Fail::Nothing,
        &[(LAST_GOOD, 24), (old[0], 1), (old[1], 25), (old[2], 49)],
        Some(LAST_GOOD),
    );
    assert!(r.succeeded(), "the happy path must pass:\n{}", r.log);
    let stamp = r
        .backups
        .iter()
        .map(|(n, _)| n.as_str())
        .filter(|n| n.starts_with("boss-") && n.ends_with(".sql.gz"))
        .filter_map(|n| n.strip_prefix("boss-")?.strip_suffix(".sql.gz"))
        .max()
        .expect("the run left its dump")
        .to_string();
    assert_eq!(
        r.archives(),
        vec![format!("boss-files-{stamp}.tar.gz").as_str()],
        "the volume must keep exactly the archive this run verified, and none before it:\n{}",
        r.log
    );
    for gone in old {
        assert!(
            r.container_log("files").contains(gone),
            "the prune of {gone} must be printed by the files leg, never silent:\n{}",
            r.log
        );
    }
}

/// Q2's guard: the prune runs only AFTER the new archive verifies, so a
/// night whose archive fails verification never leaves the volume with
/// no good archive at all.
#[test]
fn an_archive_that_fails_verification_keeps_the_archive_before_it() {
    let before = "boss-files-20261205-091000.tar.gz";
    let r = run_pod_seeded_with_latest(
        "archive-short",
        Fail::ArchiveShort,
        &[(LAST_GOOD, 24), (before, 100)],
        Some(LAST_GOOD),
    );
    assert!(
        !r.succeeded(),
        "an archive listing fewer objects than the store held must fail the Job:\n{}",
        r.log
    );
    assert!(
        r.container_log("files").contains("lists 0 objects"),
        "the files leg must say why it refused:\n{}",
        r.log
    );
    assert!(
        r.archives().contains(&before),
        "the archive before a failed one must survive: {:?}\n{}",
        r.archives(),
        r.log
    );
    assert!(!r.ran_container("offsite-gcs"), "{}", r.log);
    assert!(r.closes().is_empty(), "{:?}\n{}", r.closes(), r.log);
}

/// Q2's sweep (backlog 71b7bc54): a dump killed by SIGKILL skips its
/// EXIT trap and leaves `.boss-<stamp>.partial.<rand>` behind, and no
/// prune matched that name, so every killed night stayed on the volume.
/// The dump leg sweeps them, but only STALE ones — a partial written to
/// within the last day may be a live dump's, and is left alone.
#[test]
fn the_dump_leg_sweeps_only_stale_partials() {
    let stale = ".boss-20261203-091000.partial.AbC123";
    let fresh = ".boss-20261206-091000.partial.XyZ789";
    let r = run_pod_seeded_with_latest(
        "partial-sweep",
        Fail::Nothing,
        &[(LAST_GOOD, 24), (stale, 49), (fresh, 1)],
        Some(LAST_GOOD),
    );
    assert!(r.succeeded(), "the happy path must pass:\n{}", r.log);
    assert_eq!(
        r.partials(),
        vec![fresh],
        "the stale partial must be swept, the fresh one kept, and this run's own partial \
         renamed to its dump:\n{}",
        r.log
    );
    assert!(
        r.container_log("dump").contains(stale),
        "the sweep of {stale} must be printed by the dump leg, never silent:\n{}",
        r.log
    );
}

/// Q1: what fills /backup was never measured. Design 494c442d counted
/// about 35 GiB it could not attribute, on dumps it took to be 1.6 GiB;
/// the dumps were 24 GiB, and three of them were most of the volume
/// (design 4432148f, 2026-12-07). A count from the manifest is a guess
/// about the volume, so every run prints a tally
/// of the volume by class, count and bytes, beside its start sample and
/// BEFORE it writes or prunes anything, so the evidence of what
/// accumulated is read before this run's sweep removes it.
#[test]
fn the_run_prints_a_by_class_tally_of_the_volume_before_it_writes() {
    let r = run_pod_with_markers(
        "tally",
        Fail::Nothing,
        &[
            (LAST_GOOD, 24),
            ("boss-20261204-091000.sql.gz", 48),
            (".boss-20261203-091000.partial.AbC123", 49),
            (".boss-20261206-091000.partial.XyZ789", 1),
            ("boss-files-20261205-091000.tar.gz", 24),
            ("boss-files-20261204-091000.tar.gz", 48),
            ("notes.txt", 1),
        ],
        Some(LAST_GOOD),
        // The last verified archive's object count is a marker, like
        // .latest, not "other" (design 4432148f D3).
        &[(".latest-files-objects", "2\n")],
    );
    assert!(r.succeeded(), "the happy path must pass:\n{}", r.log);
    let start = r.container_log("open-packet");
    let seeded = SEED_BODY.len();
    for line in [
        "backup tally: dumps count=2 bytes=".to_string(),
        format!("backup tally: partials count=2 bytes={}\n", 2 * seeded),
        format!("backup tally: archives count=2 bytes={}\n", 2 * seeded),
        "backup tally: markers count=2 bytes=".to_string(),
        format!("backup tally: other count=1 bytes={seeded}\n"),
        "backup tally: total count=9 bytes=".to_string(),
    ] {
        assert!(
            start.contains(&line),
            "the open-packet leg must print `{}` before the run writes:\n{start}",
            line.trim_end()
        );
    }
    assert!(
        !r.log.contains("INCOMPLETE"),
        "a whole read must not call itself incomplete:\n{}",
        r.log
    );
}

/// Q1's tally is visibility, never a precondition: a read of /backup
/// that fails part way prints what it read as a lower bound, says so,
/// and the backup runs and closes green regardless (CLAUDE.md
/// §Diagnosis, "an arm that needs the patient is not an arm").
#[test]
fn an_unread_volume_tally_says_incomplete_and_never_stops_the_backup() {
    let r = run_pod_seeded_with_latest(
        "tally-unread",
        Fail::TallyRead,
        &[(LAST_GOOD, 24)],
        Some(LAST_GOOD),
    );
    assert!(
        r.succeeded(),
        "a failed tally must not stop the backup:\n{}",
        r.log
    );
    let start = r.container_log("open-packet");
    assert!(
        start.contains("backup tally (INCOMPLETE, a lower bound): other count=1 bytes=24\n"),
        "a partial read must print what it read, marked as a lower bound:\n{start}"
    );
    assert!(
        !start.contains("backup tally: "),
        "a partial read must never print an unmarked tally:\n{start}"
    );
    assert!(r.position("exec:pg_dump").is_some(), "{:?}", r.seq);
    assert_eq!(r.closes().len(), 1, "{}", r.log);
}

// ------------------------------- measured sizes (4432148f, 2026-12-07)
//
// Design 494c442d's retention was sized on 1.6 GiB dumps; the nightly
// dump was 24 GiB on 2026-12-06 (17G on 11-25), so three local dumps
// were about 70 of the 80.36 GiB the claim used. Design 4432148f
// (David, 2026-12-07, Q1): local dumps 3 to 2 (the retention tests
// above), an archive far smaller than the last verified one is refused
// (D3), and the tally reads a size as base ten (D4).

/// D4: the tally's sum reads each size as `10#$size`. GNU find prints
/// `%s` with no leading zero, so this is latent, but `089` is "value too
/// great for base" to bash, and under `set -u` one such line would end
/// the leg before it printed anything.
#[test]
fn the_tally_reads_a_size_with_a_leading_zero_as_base_ten() {
    let r = run_pod_seeded_with_latest(
        "tally-leading-zero",
        Fail::TallyLeadingZero,
        &[(LAST_GOOD, 24)],
        Some(LAST_GOOD),
    );
    assert!(r.succeeded(), "the happy path must pass:\n{}", r.log);
    let start = r.container_log("open-packet");
    assert!(
        start.contains("backup tally: other count=1 bytes=89\n"),
        "a size of 089 is 89 bytes, read in base ten:\n{start}"
    );
    assert!(
        !start.contains("INCOMPLETE"),
        "a whole read must not call itself incomplete:\n{start}"
    );
}

/// D3: a verified archive leaves its object count in
/// `/backup/.latest-files-objects`, the count the next night's archive
/// is held against.
#[test]
fn a_verified_archive_records_its_object_count() {
    let r = run_pod_seeded_with_latest(
        "files-count",
        Fail::Nothing,
        &[(LAST_GOOD, 24)],
        Some(LAST_GOOD),
    );
    assert!(r.succeeded(), "the happy path must pass:\n{}", r.log);
    assert_eq!(
        r.latest_files_objects.as_deref(),
        Some(format!("{}\n", OBJECTS.len()).as_str()),
        "the verified archive's object count must be recorded:\n{}",
        r.log
    );
}

/// D3, THE DEFECT (backlog 78b7bfd4, ride-along b): the files leg held an
/// archive only against the live store's count, taken just before it was
/// written. An emptied store counts 0, so an empty archive passed, and
/// the prune that keeps ONE archive then deleted the last full copy on
/// the volume. Against the last verified archive's count of 1000, an
/// empty store must be refused: the leg fails loudly before it rewrites
/// either marker or prunes anything, so the archive before it stays.
#[test]
fn an_empty_store_under_the_last_verified_count_is_refused_and_prunes_nothing() {
    let before = "boss-files-20261205-091000.tar.gz";
    let before_marker = format!("/backup/{before}\n");
    let r = run_pod_with_markers(
        "files-emptied",
        Fail::EmptyStore,
        &[(LAST_GOOD, 24), (before, 24)],
        Some(LAST_GOOD),
        &[
            (".latest-files", before_marker.as_str()),
            (".latest-files-objects", "1000\n"),
        ],
    );
    assert!(
        !r.succeeded(),
        "an empty archive after one of 1000 objects must fail the Job:\n{}",
        r.log
    );
    let files = r.container_log("files");
    assert!(
        files.contains("REFUSED") && files.contains("1000"),
        "the files leg must say why it refused, naming the last verified count:\n{files}"
    );
    assert!(
        r.archives().contains(&before),
        "the last full archive must survive a refused one: {:?}\n{}",
        r.archives(),
        r.log
    );
    assert_eq!(
        r.latest_files_objects.as_deref(),
        Some("1000\n"),
        "a refused archive must not lower the count it is held against:\n{}",
        r.log
    );
    assert_eq!(
        r.latest_files.as_deref(),
        Some(before_marker.as_str()),
        "a refused archive must not become .latest-files:\n{}",
        r.log
    );
    assert!(!r.ran_container("offsite-gcs"), "{}", r.log);
    assert!(r.closes().is_empty(), "{:?}\n{}", r.closes(), r.log);
}

/// D3's line is HALF: the store is content-addressed and boss-files-gc
/// deletes bytes only 30 days after their last ref was soft-deleted, so
/// an honest night loses a small fraction. Exactly half passes; under
/// half is refused. The store holds two objects here.
#[test]
fn an_archive_is_refused_only_under_half_the_last_verified_count() {
    let held = OBJECTS.len();
    for (last, passes) in [(2 * held, true), (2 * held + 1, false)] {
        let r = run_pod_with_markers(
            "files-half",
            Fail::Nothing,
            &[(LAST_GOOD, 24)],
            Some(LAST_GOOD),
            &[(".latest-files-objects", format!("{last}\n").as_str())],
        );
        assert_eq!(
            r.succeeded(),
            passes,
            "{held} objects against a last verified {last}: passes={passes}\n{}",
            r.log
        );
        let recorded = if passes { held } else { last };
        assert_eq!(
            r.latest_files_objects.as_deref(),
            Some(format!("{recorded}\n").as_str()),
            "{}",
            r.log
        );
    }
}

// ------------------------- the table that grows (aeadabe5, 2026-12-07)
//
// The nightly dump grew from 17G (2026-11-25) to 24G (2026-12-06), about
// 0.6 GiB a night, and no read surface gives every table's size: the
// one measurement (agent-claude, 2026-12-07 06:07Z) found audit_log at
// 28.2 GiB and could not say what share the rest held. Design 4432148f
// Q2 (David, 2026-12-07): the car adds a per-table size sample to the
// nightly run and names the table that grows. So each run reads the
// database's size and its largest relations before the dump, prints
// them, and records them on the run step beside `filesystem_sample`,
// where two nights' packets compare without a hand-run query.

/// The sample the open-packet leg recorded, parsed: exactly one
/// metadata-only write, through boss-step.sh on the run step, carrying
/// a `relation_sample` object.
fn relation_sample(r: &PodRun) -> serde_json::Value {
    relation_sample_of(&r.seq, &r.log)
}

fn relation_sample_of(seq: &[String], log: &str) -> serde_json::Value {
    let records = records_in(seq);
    assert_eq!(
        records.len(),
        1,
        "the run must record exactly one relation sample: {seq:?}\n{log}"
    );
    let (args, body) = &records[0];
    assert_eq!(
        args,
        &format!("{KIND} run"),
        "the sample goes on the `run` step of this run's packet, beside filesystem_sample, dump \
         and size"
    );
    body["relation_sample"].clone()
}

#[test]
fn the_run_samples_the_largest_relations_before_the_dump_and_records_them() {
    let r = run_pod_seeded_with_latest(
        "relations",
        Fail::Nothing,
        &[(LAST_GOOD, 24)],
        Some(LAST_GOOD),
    );
    assert!(r.succeeded(), "the happy path must pass:\n{}", r.log);

    // The read is ordered: after the packet opens (so there is a step
    // to record on), before the dump writes anything — and read-only.
    let read = r
        .position("exec:psql")
        .expect("the relation sample reads the database");
    assert!(
        r.position("open:").unwrap() < read && read < r.position("exec:pg_dump").unwrap(),
        "the sample must be read after the packet opens and before the dump: {:?}",
        r.seq
    );
    assert!(
        r.seq[read].contains("default_transaction_read_only=on"),
        "the visibility leg must read in a read-only transaction: {}",
        r.seq[read]
    );

    let sample = relation_sample(&r);
    let top = sample["top"]
        .as_u64()
        .expect("the sample states its own bound");
    let relations = sample["relations"].as_array().expect("relations is a list");
    assert!(
        top > 0 && top < 21,
        "the shim answers 21 relations, so a bound of {top} must be what cut them"
    );
    assert_eq!(
        relations.len() as u64,
        top,
        "the record keeps the largest {top} relations and no more — a record that grows with \
         the database is the defect this run exists to measure: {sample}"
    );
    assert_eq!(
        sample["database_bytes"].as_u64(),
        Some(32_212_254_720),
        "{sample}"
    );
    assert_eq!(sample["database"], "boss", "{sample}");
    assert!(
        sample["unread"].is_null(),
        "a whole read records no unread: {sample}"
    );
    assert!(
        sample["observed_at"]
            .as_str()
            .is_some_and(|s| s.ends_with('Z')),
        "{sample}"
    );
    let first = &relations[0];
    assert_eq!(first["name"], "public.audit_log", "{sample}");
    assert_eq!(
        first["total_bytes"].as_u64(),
        Some(30_297_907_200),
        "{sample}"
    );
    assert_eq!(
        first["heap_bytes"].as_u64(),
        Some(4_000_000_000),
        "{sample}"
    );
    assert_eq!(
        first["toast_bytes"].as_u64(),
        Some(23_000_000_000),
        "{sample}"
    );
    assert_eq!(
        first["index_bytes"].as_u64(),
        Some(3_297_907_200),
        "{sample}"
    );
    assert_eq!(first["rows_estimate"].as_u64(), Some(7_932_810), "{sample}");

    // And on the log, for the night whose packet was lost.
    let start = r.container_log("open-packet");
    for line in [
        "backup relations: database boss bytes=32212254720\n",
        "backup relations: public.audit_log total=30297907200 heap=4000000000 toast=23000000000 indexes=3297907200 rows=7932810\n",
    ] {
        assert!(
            start.contains(line),
            "the open-packet leg must print `{}`:\n{start}",
            line.trim_end()
        );
    }
    assert_eq!(
        start.matches("backup relations: ").count() as u64,
        top + 1,
        "the log prints the database and the same {top} relations the record keeps:\n{start}"
    );
    assert_eq!(
        r.closes().len(),
        1,
        "the sample is a metadata write, never a close of the run step: {:?}",
        r.seq
    );
}

#[test]
fn an_unread_relation_sample_is_recorded_as_unread_and_never_stops_the_backup() {
    let r = run_pod_seeded_with_latest(
        "relations-unread",
        Fail::RelationsRead,
        &[(LAST_GOOD, 24)],
        Some(LAST_GOOD),
    );
    assert!(
        r.succeeded(),
        "a failed relation read must not stop the backup:\n{}",
        r.log
    );
    assert!(r.position("exec:pg_dump").is_some(), "{:?}", r.seq);
    assert_eq!(r.closes().len(), 1, "{}", r.log);

    let start = r.container_log("open-packet");
    assert!(
        start.contains("backup relations (UNREAD): psql exit 2: psql: error: connection to server failed: Connection refused"),
        "an unread sample must say so and name what failed:\n{start}"
    );
    assert!(
        !start.contains("backup relations: "),
        "an unread sample must never print an unmarked line:\n{start}"
    );
    let sample = relation_sample(&r);
    assert!(
        sample["unread"]
            .as_str()
            .is_some_and(|u| u.contains("psql exit 2") && u.contains("Connection refused")),
        "the record must name what failed, never read as an empty database: {sample}"
    );
    assert_eq!(sample["relations"], serde_json::json!([]), "{sample}");
    assert!(sample["database_bytes"].is_null(), "{sample}");
}

#[test]
fn a_garbled_relation_row_is_named_and_the_rest_kept_as_incomplete() {
    let r = run_pod_seeded_with_latest(
        "relations-garbled",
        Fail::RelationsGarbled,
        &[(LAST_GOOD, 24)],
        Some(LAST_GOOD),
    );
    assert!(r.succeeded(), "{}", r.log);
    let start = r.container_log("open-packet");
    assert!(
        start.contains("backup relations (INCOMPLETE): public.audit_log total=30297907200 "),
        "the rows that parsed are printed, marked incomplete:\n{start}"
    );
    assert!(
        !start.contains("backup relations: "),
        "an incomplete sample must never print an unmarked line:\n{start}"
    );
    let sample = relation_sample(&r);
    assert!(
        sample["unread"]
            .as_str()
            .is_some_and(|u| u.contains("public.garbled")),
        "the record names the row it could not read: {sample}"
    );
    let names: Vec<&str> = sample["relations"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["name"].as_str())
        .collect();
    assert_eq!(names.first(), Some(&"public.audit_log"), "{sample}");
    assert!(!names.contains(&"public.garbled"), "{sample}");
}

/// The query itself, RUN against the real schema. The psql shim above
/// answers the query's shape; only Postgres can say the query is valid,
/// that its union types agree, that toast is counted under its owner and
/// that the order is largest first. So the open-packet leg runs here as
/// it ships, with the real psql and a `TestDb` as its DATABASE_URL, and
/// audit_log is made the largest table by rows whose payloads toast —
/// the shape agent-claude measured on 2026-12-07 (28.2 GiB, jobs.*.updated
/// rows carrying whole payloads). Never against production: `TestDb`
/// refuses a server hosting a database named `boss` (test_db.rs).
#[cfg(feature = "postgres")]
#[tokio::test(flavor = "multi_thread")]
async fn the_relation_sample_query_runs_read_only_against_the_real_schema() {
    let db = boss_testing::TestDb::new().await;
    sqlx::raw_sql(
        "INSERT INTO audit_log (event_id, timestamp, source, kind, payload)
             SELECT gen_random_uuid(), now(), 'boss-jobs', 'jobs.job.updated',
                    jsonb_build_object('blob', (SELECT string_agg(md5(random()::text || g::text || s::text), '')
                                                  FROM generate_series(1, 300) s))
               FROM generate_series(1, 1000) g;
         ANALYZE audit_log;",
    )
    .execute(&db.pool)
    .await
    .expect("fixture rows");

    let dir = scratch::scratch_dir("boss-backup-relations-sql");
    for sub in ["backup", "bin", "tmp"] {
        scratch::create_dir(&dir.join(sub));
    }
    let seq = dir.join("sequence.log");
    scratch::write_file(&seq, "");
    let bin = dir.join("bin");
    scratch::write_exec(
        &bin.join("boss-maintenance-wrap.sh"),
        "#!/usr/bin/env bash\necho \"open:$*\" >> \"$BOSS_TEST_SEQ\"\nexit 0\n",
    );
    scratch::write_exec(
        &bin.join("boss-filesystem-sample.sh"),
        "#!/usr/bin/env bash\necho \"sample:$*\" >> \"$BOSS_TEST_SEQ\"\nexit 0\n",
    );
    scratch::write_exec(&bin.join("boss-step.sh"), STEP_SHIM);
    let script = REBASE.iter().fold(
        container_script(&manifest(), "open-packet")
            .replace("/usr/local/bin/", &format!("{}/", bin.display())),
        |s, (from, to)| s.replace(from, &format!("{}/{to}", dir.display())),
    );
    assert_rebased("open-packet", &script, &dir);
    let path = dir.join("open-packet.sh");
    scratch::write_file(&path, &script);
    let out = Command::new("bash")
        .arg(&path)
        .current_dir(&dir)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("TMPDIR", dir.join("tmp"))
        .env("BOSS_JOBS_URL", "http://boss-jobs-internal.test:7900")
        .env("BOSS_TEST_SEQ", &seq)
        .env("DATABASE_URL", db.url())
        .output()
        .expect("bash runs the open-packet script");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let seq_lines: Vec<String> = std::fs::read_to_string(&seq)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(out.status.success(), "{log}");

    let sample = relation_sample_of(&seq_lines, &log);
    assert!(
        sample["unread"].is_null(),
        "the query must read whole against the real schema: {sample}\n{log}"
    );
    assert_eq!(sample["database"], db.name(), "{sample}");
    let top = sample["top"].as_u64().unwrap();
    let relations = sample["relations"].as_array().unwrap();
    assert_eq!(
        relations.len() as u64,
        top,
        "the schema has more than {top} tables, so the sample is full: {sample}"
    );
    let first = &relations[0];
    assert_eq!(first["name"], "public.audit_log", "{sample}");
    let figure = |v: &serde_json::Value, k: &str| {
        v[k].as_u64()
            .unwrap_or_else(|| panic!("{k} is not a whole number: {v}"))
    };
    assert!(
        figure(first, "toast_bytes") > 0,
        "payloads that toast are counted under their owner: {first}"
    );
    assert!(
        figure(first, "total_bytes")
            >= figure(first, "heap_bytes")
                + figure(first, "toast_bytes")
                + figure(first, "index_bytes"),
        "the total is heap, toast and indexes at least: {first}"
    );
    assert!(figure(first, "rows_estimate") >= 1000, "{first}");
    let totals: Vec<u64> = relations.iter().map(|r| figure(r, "total_bytes")).collect();
    assert!(
        totals.windows(2).all(|w| w[0] >= w[1]),
        "largest first: {totals:?}"
    );
    assert!(
        figure(&sample, "database_bytes") >= totals.iter().sum::<u64>(),
        "the database holds at least its largest relations: {sample}"
    );
    assert!(
        log.contains(&format!("backup relations: database {} bytes=", db.name())),
        "{log}"
    );
    assert!(
        log.contains("backup relations: public.audit_log total="),
        "{log}"
    );
}

// ------------------------------------- the break-glass credentials (c8dd1293)

impl PodRun {
    /// The encrypted boss-auth archives the run left, by name, newest first.
    fn auth_archives(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self
            .backups
            .iter()
            .map(|(n, _)| n.as_str())
            .filter(|n| n.starts_with("boss-auth-") && n.ends_with(".tar.gz.age"))
            .collect();
        names.sort_unstable_by(|a, b| b.cmp(a));
        names
    }
    fn uploaded(&self, name: &str) -> bool {
        self.seq.iter().any(|l| l == &format!("exec:upload {name}"))
    }
    fn uploaded_auth(&self) -> bool {
        self.seq
            .iter()
            .any(|l| l.starts_with("exec:upload boss-auth-"))
    }
}

/// THE DEFECT (backlog c8dd1293; design c950d7ca, decided 2026-12-08):
/// boss-auth's credentials.toml had no offsite copy, and plan A makes
/// the nightly GCS backup the cover for losing w-3. A healthy run must
/// archive it stamped like the dump, ENCRYPT it with age to the
/// recipient the tree commits — that exact file, byte for byte — ship
/// the ciphertext beside the dump, and name it on the packet.
#[test]
fn a_healthy_run_encrypts_the_auth_volume_to_the_committed_recipient_and_ships_it() {
    let r = run_pod("auth", Fail::Nothing);
    assert!(r.succeeded(), "the happy path must pass:\n{}", r.log);
    let dump = r.dump().expect("the run left its dump");
    let stamp = dump
        .strip_prefix("boss-")
        .and_then(|s| s.strip_suffix(".sql.gz"))
        .expect("the dump is boss-<stamp>.sql.gz");
    let want = format!("boss-auth-{stamp}.tar.gz.age");
    assert_eq!(
        r.auth_archives(),
        vec![want.as_str()],
        "one encrypted auth archive, stamped like its dump:\n{}",
        r.log
    );
    let committed = std::fs::read(repo_root().join(RECIPIENT)).unwrap();
    assert_eq!(
        r.age_recipient.as_deref(),
        Some(committed.as_slice()),
        "age must be handed the tree's own recipient file as -R, byte for byte:\n{}",
        r.log
    );
    let argv = r.age_argv.clone().unwrap_or_default();
    assert!(
        argv.starts_with("-R recipient/age-recipient.txt -o "),
        "age encrypts to the recipient FILE (-R), never a typed recipient (-r): {argv}"
    );
    assert!(
        !argv.contains("-r ") && !argv.contains("-p") && !argv.contains("-i "),
        "no passphrase, no identity, no second recipient: {argv}"
    );
    assert_eq!(
        r.age_plain_entries,
        vec!["credentials.toml".to_string()],
        "the plaintext handed to age is a gzip tar of credentials.toml alone"
    );
    assert!(
        r.shm_left.is_empty(),
        "the plaintext archive must not outlive the leg: {:?}",
        r.shm_left
    );
    assert_eq!(
        r.latest_auth
            .as_deref()
            .map(str::trim)
            .map(|p| p.ends_with(&format!("/{want}"))),
        Some(true),
        ".latest-auth names tonight's archive: {:?}",
        r.latest_auth
    );
    assert!(
        r.uploaded(dump) && r.uploaded(&want),
        "the ciphertext goes offsite beside the dump: {:?}",
        r.seq
    );
    let closes = r.closes();
    assert!(
        closes.len() == 1 && closes[0].contains(&format!("auth={want}")),
        "the packet names the auth archive this run produced: {closes:?}"
    );
}

/// The committed recipient is David's public key exactly as he gave it
/// (2026-12-14, staged sha256 2add3f7d…): one line, a post-quantum hybrid
/// recipient (ML-KEM-768 + X25519), which needs age 1.3 or later.
#[test]
fn the_committed_recipient_is_one_post_quantum_age_recipient() {
    let bytes = std::fs::read(repo_root().join(RECIPIENT)).unwrap();
    assert_eq!(bytes.len(), 1960, "{RECIPIENT} changed size");
    let text = String::from_utf8(bytes).expect("the recipient is text");
    assert_eq!(
        text.matches('\n').count(),
        1,
        "one line, newline-terminated"
    );
    assert!(text.ends_with('\n'));
    let line = text.trim_end_matches('\n');
    assert!(line.starts_with("age1pq1"), "a post-quantum age recipient");
    assert!(
        line.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()),
        "bech32: lowercase letters and digits only"
    );
    let out = Command::new("sha256sum")
        .arg(repo_root().join(RECIPIENT))
        .output()
        .expect("sha256sum runs");
    assert!(
        String::from_utf8_lossy(&out.stdout)
            .starts_with("2add3f7dba5861d6932a2ea02a919cd419745f15084ecca296ea7db34f99f427 "),
        "{RECIPIENT} is not the recipient David gave on 2026-12-14"
    );
}

/// Design c950d7ca Q1: the leg refuses to upload when the recipient is
/// absent, so nothing ships in clear while the key does not exist. A
/// missing or malformed recipient stops the pod at the `auth` leg: no
/// age call, no archive, no upload of any kind, and no green close.
#[test]
fn without_a_recipient_nothing_is_archived_and_nothing_ships() {
    for (tag, fail) in [
        ("auth-no-recipient", Fail::NoRecipient),
        ("auth-bad-recipient", Fail::BadRecipient),
    ] {
        let r = run_pod(tag, fail);
        assert!(!r.succeeded(), "{tag}: the run must fail:\n{}", r.log);
        assert!(
            r.log.contains("auth: REFUSED"),
            "{tag}: the leg names its refusal:\n{}",
            r.log
        );
        assert!(
            !r.seq.iter().any(|l| l == "exec:age"),
            "{tag}: age never runs without the recipient: {:?}",
            r.seq
        );
        assert!(r.auth_archives().is_empty(), "{tag}: {:?}", r.backups);
        assert!(
            !r.seq.iter().any(|l| l.starts_with("exec:upload")),
            "{tag}: nothing uploads: {:?}",
            r.seq
        );
        assert!(!r.ran_container("offsite-gcs"), "{tag}");
        assert!(r.closes().is_empty(), "{tag}: no green close");
        assert!(r.shm_left.is_empty(), "{tag}: {:?}", r.shm_left);
    }
}

/// An encryption that fails, or answers with something that is not an
/// age file, is refused by the leg: nothing is uploaded, no plaintext is
/// left behind, and the archive an earlier night verified stays.
#[test]
fn a_failed_encryption_ships_nothing_and_keeps_the_archive_before_it() {
    const EARLIER: &str = "boss-auth-20261007-091013.tar.gz.age";
    for (tag, fail) in [
        ("auth-age-fails", Fail::AgeFails),
        ("auth-not-age", Fail::AgeNotAgeFile),
    ] {
        let r = run_pod_seeded_with_latest(
            tag,
            fail,
            &[(FOUR_NIGHTS[0].0, 25), (EARLIER, 49)],
            Some(FOUR_NIGHTS[0].0),
        );
        assert!(!r.succeeded(), "{tag}: the run must fail:\n{}", r.log);
        assert_eq!(
            r.auth_archives(),
            vec![EARLIER],
            "{tag}: only the earlier archive stays:\n{}",
            r.log
        );
        assert!(
            !r.backups.iter().any(|(n, _)| n.contains(".partial.")),
            "{tag}: no partial ciphertext is left: {:?}",
            r.backups
        );
        assert!(!r.uploaded_auth(), "{tag}: {:?}", r.seq);
        assert!(!r.ran_container("offsite-gcs"), "{tag}");
        assert!(r.closes().is_empty(), "{tag}");
        assert!(r.shm_left.is_empty(), "{tag}: {:?}", r.shm_left);
    }
}

/// Retention 3 on the volume (design c950d7ca decision 1): tonight's and
/// the two newest before it, by name, never by age.
#[test]
fn the_volume_keeps_three_auth_archives() {
    let seed = [
        (FOUR_NIGHTS[0].0, 25),
        ("boss-auth-20261008-091012.tar.gz.age", 25),
        ("boss-auth-20261007-091013.tar.gz.age", 49),
        ("boss-auth-20261006-091011.tar.gz.age", 73),
        ("boss-auth-20260926-091010.tar.gz.age", 313),
    ];
    let r = run_pod_seeded_with_latest("auth-keep", Fail::Nothing, &seed, Some(FOUR_NIGHTS[0].0));
    assert!(r.succeeded(), "{}", r.log);
    let kept = r.auth_archives();
    assert_eq!(kept.len(), 3, "three kept: {kept:?}\n{}", r.log);
    assert_eq!(
        &kept[1..],
        [
            "boss-auth-20261008-091012.tar.gz.age",
            "boss-auth-20261007-091013.tar.gz.age"
        ]
    );
}

/// The bucket keeps three too, and the offsite leg ships the auth archive
/// only if it is an age file stamped beside tonight's dump: the upload
/// leg never sends a plaintext or another night's file.
#[test]
fn the_offsite_leg_ships_only_the_encrypted_archive_and_prunes_the_bucket_to_three() {
    let offsite = container_script(&manifest(), "offsite-gcs");
    assert!(
        offsite.contains("prune 'boss-auth-.*\\.tar\\.gz\\.age$' 3"),
        "the bucket keeps three auth archives:\n{offsite}"
    );
    assert!(
        offsite.contains("age-encryption.org/v1"),
        "the upload leg checks the age header before it ships:\n{offsite}"
    );
    let publish = container_script(&manifest(), "auth-publish");
    assert!(
        publish.contains("KEEP_AUTH=3"),
        "the volume's count is one line:\n{publish}"
    );
    let auth = container_script(&manifest(), "auth");
    assert!(
        auth.contains("age -R \"$RECIPIENT\""),
        "the leg encrypts to the recipient file:\n{auth}"
    );
}

/// Review of car c00a39a8, F1 (blocking): the `auth` leg runs the boss
/// image, uid 1500, and was the first leg at that uid to WRITE the
/// boss-backups volume, which mounts root:root 0755 in a pod with no
/// fsGroup. Its mktemp was refused, the pod stopped there, and no
/// nightly would have uploaded anything, the dump included. A leg on the
/// boss image may mount /backup read-write only if the pod grants it a
/// group on the volume or the leg itself runs as root.
#[test]
fn no_uid_1500_leg_mounts_the_backups_volume_writable_without_a_group_that_owns_it() {
    let yaml = manifest();
    let pod = pod_spec(&yaml);
    let fs_group = !pod["securityContext"]["fsGroup"].is_null();
    let mut boss_legs = 0;
    for c in ["initContainers", "containers"]
        .iter()
        .filter_map(|s| pod[*s].as_array())
        .flatten()
    {
        if c["image"] != BOSS_IMAGE {
            continue;
        }
        boss_legs += 1;
        let name = c["name"].as_str().unwrap_or("?");
        let writable = c["volumeMounts"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|m| m["name"] == "backups" && m["readOnly"] != true);
        assert!(
            !writable || fs_group || c["securityContext"]["runAsUser"] == 0,
            "leg `{name}` runs the boss image (uid 1500) and mounts /backup writable, but the \
             volume is root:root 0755 and the pod sets no fsGroup: its writes are refused"
        );
    }
    assert!(
        boss_legs >= 3,
        "the reader found the boss-image legs: {boss_legs}"
    );
}

/// Review of car c00a39a8, F4: check-gcs-backup reads the auth archive
/// beside the NEWEST dump, so the dump must never be in the bucket before
/// its auth archive is, or a healthy run reads FAILED inside its own
/// upload window. The small encrypted archive goes first.
#[test]
fn the_auth_archive_reaches_the_bucket_before_the_dump_it_is_stamped_beside() {
    let r = run_pod("auth-first", Fail::Nothing);
    assert!(r.succeeded(), "{}", r.log);
    let auth = r
        .position("exec:upload boss-auth-")
        .expect("the auth archive was uploaded");
    let dump = r
        .seq
        .iter()
        .position(|l| l.starts_with("exec:upload boss-") && l.ends_with(".sql.gz"))
        .expect("the dump was uploaded");
    assert!(auth < dump, "auth archive after the dump: {:?}", r.seq);
}
