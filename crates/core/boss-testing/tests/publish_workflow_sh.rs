//! `infra/gcp/publish-workflow.sh` is RUN, not read — against a stub
//! `boss` binary, a stub `curl` standing in for the system of record,
//! and a scratch git checkout carrying a bundle with history — so every
//! verdict below is one the script actually reached.
//!
//! WHY THE VERB EXISTS (backlog 3ce95b85, car 3a of 8f4e9cc0). A change
//! to an EXISTING platform workflow kind goes live only when an operator
//! runs `boss workflow publish <kind> <toml>` on a host with the
//! checkout — the seed is insert-if-missing by decision. The drift
//! measurement (df43e97b) named maintenance-sweep adrift for three days
//! for exactly that reason, and the Drift tab (#378) shows the drift and
//! offers nothing. Measured while building this, 2026-09-15: 16
//! `maintenance-*` kinds carry a `failed` step in the tree that the live
//! row lacks — landed, never published — while `ship-a-change`'s live
//! v31 carries `procedure` texts and a required `proof` field the tree
//! never said, so publishing the tree over it would REGRESS the
//! protocol. The verb has to tell those two apart.
//!
//! THE RULE IT APPLIES: the live row is safe to overwrite iff it equals
//! a row the tree once said — some revision of the bundle under
//! `infra/platform/` renders to the same label, description, category,
//! subject_kinds and steps. Then the tree moved ahead and live lags:
//! publish. Otherwise the live row carries an edit the tree lacks:
//! REFUSE, name the drift, and publish only when the request says
//! `--force-tree` (the Drift tab's approve is what says it).
//!
//! What each case pins: the four refusals (kind file absent; the tree's
//! row does not lint; live already equals the tree; live carries what
//! the tree never said), the happy path (live is an older tree revision
//! → the publish runs, signed as the runner's automation, and is
//! confirmed by reading the row back), `--check` reaching the verdict
//! without publishing, `--force-tree` publishing over drift, an
//! unconfirmed publish exiting non-zero, and the allowlist's own
//! validation exercised THROUGH `ops-runner.sh` with the real verb
//! files, as the runner on boss-gcp would.
//!
//! Nothing here touches a host or the registry. `boss` and `curl` are
//! stubs on every path; the publish a stub receives is appended to a
//! file.

use boss_testing::{repo_root, scratch_dir, write_exec, write_file};
use std::path::{Path, PathBuf};
use std::process::Command;

fn has(tool: &str) -> bool {
    Command::new("sh")
        .args(["-c", &format!("command -v {tool} >/dev/null 2>&1")])
        .status()
        .is_ok_and(|s| s.success())
}

/// `tomllib` arrived in Python 3.11; the comparator needs it, and the
/// gate image has it. Skip honestly elsewhere.
fn has_tomllib() -> bool {
    Command::new("python3")
        .args(["-c", "import tomllib"])
        .status()
        .is_ok_and(|s| s.success())
}

const SCRIPT: &str = "infra/gcp/publish-workflow.sh";
const KIND: &str = "maintenance-widget";

/// The bundle's FIRST revision: one `workflows.toml` carrying the kind
/// with three steps and the older description — the shape the bundle
/// had before 2026-09-08, and the row the live registry still holds
/// for sixteen kinds.
const REV1_BUNDLE: &str = r#"
[[workflow]]
kind = "maintenance-widget"
label = "Widget sweep"
category = "platform"
subject_kinds = ["custom"]
owning_team = "platform"
description = "A recurring inspection of widgets, admitted on a cadence rather than remembered."

[[workflow.step]]
title = "scheduled"
kind = "trigger"
ready_when = "true"
title_template = "Timer fired"

[[workflow.step]]
title = "run"
kind = "task"
ready_when = "steps.scheduled.done"
title_template = "Sweep the widgets"
authority_role = "platform-admin"
fields = [{ name = "result", field_type = "string", required = true }]

[[workflow.step]]
title = "completed"
kind = "outcome"
ready_when = "steps.run.done"
title_template = "Widgets swept"
metadata_defaults = { outcome_kind = "completed" }
"#;

/// The bundle's SECOND revision: the kind split into its own file, a
/// longer description, and a fourth `failed` step — the tree as it
/// stands, ahead of the live row.
const REV2_KIND_FILE: &str = r#"
[[workflow]]
kind = "maintenance-widget"
label = "Widget sweep"
category = "platform"
subject_kinds = ["custom"]
owning_team = "platform"
description = "A recurring inspection of widgets, admitted on a cadence rather than remembered. A run that died closes this packet failed instead of leaving it open."

[[workflow.step]]
title = "scheduled"
kind = "trigger"
ready_when = "true"
title_template = "Timer fired"

[[workflow.step]]
title = "run"
kind = "task"
ready_when = "steps.scheduled.done"
title_template = "Sweep the widgets"
authority_role = "platform-admin"
fields = [{ name = "result", field_type = "string", required = true }]

[[workflow.step]]
title = "completed"
kind = "outcome"
ready_when = "steps.run.done AND steps.run.metadata.result = \"ok\""
title_template = "Widgets swept"
metadata_defaults = { outcome_kind = "completed" }

[[workflow.step]]
title = "failed"
kind = "outcome"
ready_when = "steps.run.done AND steps.run.metadata.result != \"ok\""
title_template = "Widgets not swept"
metadata_defaults = { outcome_kind = "aborted" }
"#;

/// A live row as `GET /api/workflows/<kind>` answers it: the active
/// version, steps carrying the registry's own null/empty defaults.
fn live_row(version: u32, description: &str, steps: &str) -> String {
    format!(
        r#"{{"kind":"{KIND}","version":{version},"status":"active","label":"Widget sweep","category":"platform","subject_kinds":["custom"],"owning_team":"platform","description":"{description}","metadata":{{}},"metadata_schema":{{}},"entitlements":{{}},"authoring_job_id":null,"created_at":"2026-08-16T00:00:00Z","steps":[{steps}]}}"#
    )
}

const REV1_DESC: &str =
    "A recurring inspection of widgets, admitted on a cadence rather than remembered.";
const REV2_DESC: &str = "A recurring inspection of widgets, admitted on a cadence rather than remembered. A run that died closes this packet failed instead of leaving it open.";

const REV1_STEPS: &str = r#"{"title":"scheduled","kind":"trigger","ready_when":"true","title_template":"Timer fired","sign_offs_required":[],"fields":[],"authority_role":null,"metadata_defaults":null},{"title":"run","kind":"task","ready_when":"steps.scheduled.done","title_template":"Sweep the widgets","sign_offs_required":[],"fields":[{"name":"result","field_type":"string","required":true}],"authority_role":"platform-admin","metadata_defaults":null},{"title":"completed","kind":"outcome","ready_when":"steps.run.done","title_template":"Widgets swept","sign_offs_required":[],"fields":[],"authority_role":null,"metadata_defaults":{"outcome_kind":"completed"}}"#;

const REV2_STEPS: &str = r#"{"title":"scheduled","kind":"trigger","ready_when":"true","title_template":"Timer fired","sign_offs_required":[],"fields":[],"authority_role":null,"metadata_defaults":null},{"title":"run","kind":"task","ready_when":"steps.scheduled.done","title_template":"Sweep the widgets","sign_offs_required":[],"fields":[{"name":"result","field_type":"string","required":true}],"authority_role":"platform-admin","metadata_defaults":null},{"title":"completed","kind":"outcome","ready_when":"steps.run.done AND steps.run.metadata.result = \"ok\"","title_template":"Widgets swept","sign_offs_required":[],"fields":[],"authority_role":null,"metadata_defaults":{"outcome_kind":"completed"}},{"title":"failed","kind":"outcome","ready_when":"steps.run.done AND steps.run.metadata.result != \"ok\"","title_template":"Widgets not swept","sign_offs_required":[],"fields":[],"authority_role":null,"metadata_defaults":{"outcome_kind":"aborted"}}"#;

/// An operator's live edit the tree never said: rev1's steps with a
/// `procedure` on the run step and a `proof` field — the ship-a-change
/// shape measured on 2026-09-15.
const OPERATOR_STEPS: &str = r#"{"title":"scheduled","kind":"trigger","ready_when":"true","title_template":"Timer fired","sign_offs_required":[],"fields":[],"authority_role":null,"metadata_defaults":null},{"title":"run","kind":"task","ready_when":"steps.scheduled.done","title_template":"Sweep the widgets","sign_offs_required":[],"fields":[{"name":"result","field_type":"string","required":true},{"name":"proof","field_type":"string","required":true}],"authority_role":"platform-admin","metadata_defaults":{"procedure":"Observe the sweep working in production."}},{"title":"completed","kind":"outcome","ready_when":"steps.run.done","title_template":"Widgets swept","sign_offs_required":[],"fields":[],"authority_role":null,"metadata_defaults":{"outcome_kind":"completed"}}"#;

/// One fixture: a scratch checkout whose history is rev1 (one bundle
/// file) then rev2 (the per-kind file), a stub `boss` that records its
/// argv and flips the live row on a real publish, a stub `curl`
/// answering the registry read from a file, and the live row itself.
struct Case {
    root: PathBuf,
    bin: PathBuf,
    repo: PathBuf,
    live: PathBuf,
    live_after: PathBuf,
    boss_log: PathBuf,
    /// The fixture's two commits: rev1 (the one-file bundle) and rev2
    /// (HEAD). The stub `boss` reports itself built from rev2 and the
    /// script's CLI floor is rev1 unless a case says otherwise, so the
    /// version check passes by default and a case can turn it around.
    rev1: String,
    rev2: String,
}

impl Case {
    fn new(name: &str) -> Self {
        let root = scratch_dir(&format!("publish-workflow-{name}"));
        let bin = root.join("bin");
        let repo = root.join("repo");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(repo.join("infra/platform")).unwrap();
        let live = root.join("live.json");
        let live_after = root.join("live-after.json");
        let boss_log = root.join("boss.log");

        // rev1: one bundle file. rev2: split into the per-kind file,
        // with the description and step changes the tree carries now.
        let git = |args: &[&str]| {
            let st = Command::new("git")
                .args(args)
                .current_dir(&repo)
                .env("GIT_AUTHOR_NAME", "fixture")
                .env("GIT_AUTHOR_EMAIL", "f@example.invalid")
                .env("GIT_COMMITTER_NAME", "fixture")
                .env("GIT_COMMITTER_EMAIL", "f@example.invalid")
                .output()
                .expect("git runs");
            assert!(
                st.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&st.stderr)
            );
        };
        git(&["init", "-q", "-b", "main"]);
        write_file(&repo.join("infra/platform/workflows.toml"), REV1_BUNDLE);
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "rev1: the bundle as one file"]);
        std::fs::remove_file(repo.join("infra/platform/workflows.toml")).unwrap();
        std::fs::create_dir_all(repo.join("infra/platform/workflows")).unwrap();
        write_file(
            &repo.join(format!("infra/platform/workflows/{KIND}.toml")),
            REV2_KIND_FILE,
        );
        git(&["add", "-A"]);
        git(&[
            "commit",
            "-q",
            "-m",
            "rev2: one file per kind, a failed step",
        ]);
        let rev = |spec: &str| {
            let out = Command::new("git")
                .args(["rev-parse", spec])
                .current_dir(&repo)
                .output()
                .expect("git rev-parse runs");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let rev1 = rev("HEAD~1");
        let rev2 = rev("HEAD");

        write_exec(
            &bin.join("boss"),
            r#"#!/bin/sh
# stub boss: records argv and the actor it was handed. `--dry-run`
# lints (fails when STUB_LINT_FAIL is set); a real publish flips the
# live row to STUB_LIVE_AFTER unless STUB_PUBLISH_FAIL / STUB_NO_EFFECT.
# `--version` is a read of the binary, not an act: answered from
# STUB_BUILT_FROM and never logged, so the counts below stay the acts.
case "$*" in
  --version) echo "boss 0.1.0 built from ${STUB_BUILT_FROM:-unknown}"; exit 0 ;;
esac
echo "$* actor=${BOSS_ACTOR:-unset}" >> "$STUB_BOSS_LOG"
case "$*" in
  *--dry-run*)
    if [ -n "${STUB_LINT_FAIL:-}" ]; then
      echo "Error: the spec does not lint clean, so nothing was written:" >&2
      echo '  ["step run: ready_when references no step"]' >&2
      exit 1
    fi
    echo "boss workflow: $3 lints clean (4 steps)"; exit 0 ;;
  "workflow publish "*)
    if [ -n "${STUB_PUBLISH_FAIL:-}" ]; then
      echo "Error: jobs api PUT /api/workflows/$3: 500" >&2; exit 1
    fi
    [ -n "${STUB_NO_EFFECT:-}" ] || cp "$STUB_LIVE_AFTER" "$STUB_LIVE"
    echo "boss workflow: $3 v2 is live, with the 4 steps sent — confirmed by reading the active row back"; exit 0 ;;
  *) echo "stub boss: unexpected $*" >&2; exit 99 ;;
esac
"#,
        );
        write_exec(
            &bin.join("curl"),
            r#"#!/bin/sh
# stub curl: GET /api/workflows/<kind> serves the live row from a file
# (HTTP code via -w when asked); STUB_REGISTRY_DOWN answers nothing.
[ -n "${STUB_CURL_LOG:-}" ] && printf 'curl %s\n' "$*" >> "$STUB_CURL_LOG"
[ -n "${STUB_REGISTRY_DOWN:-}" ] && { echo "curl: (7) Failed to connect" >&2; exit 7; }
out=""; code=0; url=""
while [ $# -gt 0 ]; do
  case "$1" in
    -o) out="$2"; shift ;;
    -w) code=1 ;;
    # A header FILE: what it holds is kept, so a test can see what was
    # presented without the value ever being in an argv.
    -H) case "$2" in @*) [ -n "${STUB_CURL_LOG:-}" ] && cat "${2#@}" >> "$STUB_CURL_LOG.headers" ;; esac; shift ;;
    http*) url="$1" ;;
  esac
  shift
done
# A JOB read (the held-kind door reads the request and its packet) is
# served from STUB_JOBS/<id>.json, and answers 404 when there is none;
# the server's passkey judgement from STUB_PASSKEY with
# STUB_PASSKEY_CODE (backlog 5af64799); every other read is the live row.
src="$STUB_LIVE"; status=200
case "$url" in
  */api/jobs/*)
    src="${STUB_JOBS:-/nonexistent}/${url##*/api/jobs/}.json"
    [ -f "$src" ] || { src=/dev/null; status=404; } ;;
  */passkey)
    src="$STUB_PASSKEY"; status="${STUB_PASSKEY_CODE:-200}" ;;
esac
if [ -n "$out" ]; then cp "$src" "$out"; else cat "$src"; fi
[ "$code" = 1 ] && printf '%s' "$status"
exit 0
"#,
        );
        write_file(&live, &live_row(1, REV1_DESC, REV1_STEPS));
        write_file(&live_after, &live_row(2, REV2_DESC, REV2_STEPS));
        // The server's judgement of the live row: unprotected unless a
        // case says otherwise (`Case::passkey`).
        write_file(
            &root.join("passkey.json"),
            &format!(
                r#"{{"kind":"{KIND}","live_version":1,"retired":false,"protected":false,"why":null}}"#
            ),
        );
        Self {
            root,
            bin,
            repo,
            live,
            live_after,
            boss_log,
            rev1,
            rev2,
        }
    }

    fn run(&self, args: &[&str]) -> (i32, String) {
        self.run_env(args, &[])
    }

    fn run_env(&self, args: &[&str], extra: &[(&str, String)]) -> (i32, String) {
        let mut cmd = Command::new("bash");
        cmd.arg(repo_root().join(SCRIPT))
            .args(args)
            // The ops runner hands a verb root's environment with no
            // HOME; the script must not need one.
            .env_clear()
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.bin.display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            )
            .env("BOSS_JOBS_URL", "http://sor.invalid")
            .env("OPS_REQUEST_ID", "aaaaaaaa-0000-4000-8000-000000000000")
            .env("BOSS_PUBLISH_WORKFLOW_REPO", &self.repo)
            .env("STUB_LIVE", &self.live)
            .env("STUB_LIVE_AFTER", &self.live_after)
            .env("STUB_BOSS_LOG", &self.boss_log)
            .env("STUB_PASSKEY", self.root.join("passkey.json"))
            // The stub CLI is built from HEAD and the floor is the older
            // commit: a current binary. A case overrides either.
            .env("STUB_BUILT_FROM", &self.rev2)
            .env("BOSS_PUBLISH_CLI_FLOOR", &self.rev1);
        for (k, v) in extra {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("publish-workflow.sh runs");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.code().unwrap_or(-1), text)
    }

    /// Every `boss` invocation the stub received, in order.
    fn boss_calls(&self) -> Vec<String> {
        std::fs::read_to_string(&self.boss_log)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn publishes(&self) -> Vec<String> {
        self.boss_calls()
            .into_iter()
            .filter(|l| l.starts_with("workflow publish ") && !l.contains("--dry-run"))
            .collect()
    }
}

fn contains_all(text: &str, needles: &[&str], what: &str) {
    for n in needles {
        assert!(text.contains(n), "{what}: expected `{n}` in:\n{text}");
    }
}

fn ready() -> bool {
    for (ok, why) in [
        (has("git"), "git"),
        (has("jq"), "jq"),
        (
            has("python3") && has_tomllib(),
            "python3 with tomllib (3.11+)",
        ),
    ] {
        if !ok {
            eprintln!("skipping: publish-workflow.sh needs {why}, and this box has none");
            return false;
        }
    }
    true
}

// ---------------------------------------------------------------------------
// The four refusals.
// ---------------------------------------------------------------------------

/// A kind with no file in the tree is refused by path, before anything
/// is read from the registry or `boss` is invoked. New kinds are the
/// seed's business; this verb republishes existing ones.
#[test]
fn a_kind_the_tree_does_not_author_is_refused_by_path() {
    if !ready() {
        return;
    }
    let c = Case::new("absent");
    let (rc, out) = c.run(&["maintenance-nothing"]);
    assert_eq!(rc, 3, "{out}");
    contains_all(
        &out,
        &[
            "REFUSED",
            "infra/platform/workflows/maintenance-nothing.toml",
            "seed",
        ],
        "the absent-file refusal",
    );
    assert!(c.boss_calls().is_empty(), "boss was invoked: {out}");
}

/// A row that does not lint is refused with the linter's own words,
/// whole, and nothing is published.
#[test]
fn a_tree_row_that_does_not_lint_is_refused_with_the_verdict() {
    if !ready() {
        return;
    }
    let c = Case::new("lint");
    let (rc, out) = c.run_env(&[KIND], &[("STUB_LINT_FAIL", "1".into())]);
    assert_eq!(rc, 4, "{out}");
    contains_all(
        &out,
        &[
            "REFUSED",
            "does not lint clean",
            "ready_when references no step",
        ],
        "the lint refusal carries the linter's output",
    );
    assert!(c.publishes().is_empty(), "a publish ran: {out}");
}

/// When the live row already says what the tree says there is nothing
/// to publish, and the verb says so instead of minting an identical
/// version.
#[test]
fn a_live_row_equal_to_the_tree_is_nothing_to_publish() {
    if !ready() {
        return;
    }
    let c = Case::new("equal");
    write_file(&c.live, &live_row(2, REV2_DESC, REV2_STEPS));
    let (rc, out) = c.run(&[KIND]);
    assert_eq!(rc, 5, "{out}");
    let sha = Command::new("sha256sum")
        .arg(c.repo.join(format!("infra/platform/workflows/{KIND}.toml")))
        .output()
        .expect("sha256sum runs");
    let sha = String::from_utf8_lossy(&sha.stdout)[..64].to_string();
    assert!(
        out.contains(&format!("EQUAL: {KIND} v2; spec sha256 {sha}")),
        "{out}"
    );
    contains_all(
        &out,
        &["nothing to publish", "v2", "already"],
        "the nothing-to-publish refusal",
    );
    assert!(c.publishes().is_empty(), "a publish ran: {out}");
}

/// The live read presents the estate machine token and never needs it
/// (design 6805c764; backlog 2710c8fc). `read_live` signs nothing —
/// /api/workflows is a public registry surface — so every machine gate
/// recorded it as a caller it would refuse, once per kind on every
/// publish-drift tick from boss-gcp. With a slot and the system of
/// record on the host list the read carries the token, in a header FILE;
/// in every other state the verdict is the one it always reached.
#[test]
fn the_live_read_presents_the_machine_token_and_never_needs_it() {
    if !ready() {
        return;
    }
    const TOKEN: &str = "synthetic-machine-fixture";
    for (tag, slot, hosts, stamped) in [
        ("absent", None, "sor.invalid", false),
        ("present", Some(TOKEN), "sor.invalid", true),
        ("off-host", Some(TOKEN), "elsewhere.invalid", false),
        (
            "line-break",
            Some("synthetic\nmachine-fixture"),
            "sor.invalid",
            false,
        ),
    ] {
        let c = Case::new(&format!("machine-token-{tag}"));
        write_file(&c.live, &live_row(2, REV2_DESC, REV2_STEPS));
        let mount = c.root.join("mount");
        boss_testing::create_dir(&mount);
        if let Some(value) = slot {
            write_file(&mount.join("current"), value);
        }
        let tmp = c.root.join("tmp");
        boss_testing::create_dir(&tmp);
        let log = c.root.join("curl.log");
        let (rc, out) = c.run_env(
            &[KIND],
            &[
                ("BOSS_MACHINE_TOKEN_DIR", mount.display().to_string()),
                ("BOSS_MACHINE_TOKEN_HOSTS", hosts.into()),
                (
                    "BOSS_SOR_ENV",
                    c.root.join("no-sor.env").display().to_string(),
                ),
                ("TMPDIR", tmp.display().to_string()),
                ("STUB_CURL_LOG", log.display().to_string()),
            ],
        );
        assert_eq!(
            rc, 5,
            "{tag}: the verdict is the one it always reached: {out}"
        );
        contains_all(&out, &["nothing to publish"], tag);
        let argv = std::fs::read_to_string(&log).unwrap_or_default();
        let headers = std::fs::read_to_string(c.root.join("curl.log.headers")).unwrap_or_default();
        assert!(
            argv.contains("/api/workflows/"),
            "{tag}: the read went out: {argv}"
        );
        assert_eq!(
            headers.contains(&format!("x-boss-machine-token: {TOKEN}")),
            stamped,
            "{tag}: headers presented: {headers:?}; argv: {argv}"
        );
        assert_eq!(argv.contains(" -H @"), stamped, "{tag}: {argv}");
        assert!(
            !argv.contains("machine-fixture") && !out.contains("machine-fixture"),
            "{tag}: the token reached an argv or the verdict"
        );
        let leaked: Vec<_> = std::fs::read_dir(&tmp)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("boss-secret-header."))
            .collect();
        assert!(
            leaked.is_empty(),
            "{tag}: a header directory outlived the run: {leaked:?}"
        );
    }
}

/// The load-bearing refusal: a live row carrying what no revision of
/// the tree ever said is an operator's edit, and publishing the tree
/// over it would regress the protocol. Refused, with the drift named
/// by field, and the way through named too.
#[test]
fn a_live_row_the_tree_never_said_is_refused_and_the_drift_named() {
    if !ready() {
        return;
    }
    let c = Case::new("operator-edit");
    write_file(&c.live, &live_row(7, REV1_DESC, OPERATOR_STEPS));
    let (rc, out) = c.run(&[KIND]);
    assert_eq!(rc, 6, "{out}");
    contains_all(
        &out,
        &[
            "REFUSED",
            "v7",
            "never said",
            // Named by the step's title and the field's name, with the
            // added field in the finding: a reader learns WHICH field.
            "steps[run].fields.names",
            "live=result,proof",
            "steps[run].metadata_defaults",
            "--force-tree",
        ],
        "the operator-edit refusal",
    );
    assert!(c.publishes().is_empty(), "a publish ran: {out}");
}

// ---------------------------------------------------------------------------
// The happy path, and the modes.
// ---------------------------------------------------------------------------

/// Live is rev1 — a row the tree once said, now behind rev2. The tree
/// moved ahead, so the publish runs: lint first, then exactly one real
/// publish signed as the runner's automation, then the row read back
/// and confirmed equal to the tree, with the version movement printed.
#[test]
fn a_live_row_the_tree_once_said_is_republished_and_confirmed() {
    if !ready() {
        return;
    }
    let c = Case::new("happy");
    let (rc, out) = c.run(&[KIND]);
    assert_eq!(rc, 0, "{out}");
    contains_all(
        &out,
        &[
            "tree moved ahead",
            "infra/platform/workflows.toml",
            "v1 -> v2",
            "confirmed",
            "aaaaaaaa-0000-4000-8000-000000000000",
        ],
        "the publish report",
    );
    let calls = c.boss_calls();
    assert_eq!(
        calls.len(),
        2,
        "expected a dry-run then a publish, got {calls:?}"
    );
    assert!(
        calls[0].contains("--dry-run"),
        "the first boss call is the lint: {calls:?}"
    );
    // The file handed over is the run's one copy of the tree's file
    // (review R1 of car 214ae147), never the mutable checkout path.
    let kind_file = c.repo.join(format!("infra/platform/workflows/{KIND}.toml"));
    let handed = calls[1]
        .strip_prefix(&format!("workflow publish {KIND} "))
        .and_then(|rest| rest.strip_suffix(" actor=automation:ops-runner"))
        .unwrap_or_else(|| {
            panic!("the publish names the kind and signs as the runner's automation: {calls:?}")
        });
    assert!(
        handed.ends_with(&format!("/infra/platform/workflows/{KIND}.toml"))
            && handed != kind_file.display().to_string(),
        "the publish hands the run's copy of the tree's file: {calls:?}"
    );
}

const HOLD: &str = "drift_publish = \"held\"\nwhy = 'This row turns on a refusal; it goes live at a deliberate publish.'\nlifts = 'backlog 6c9183de'\n";

fn hold_file(c: &Case, name: &str, body: &str) {
    let dir = c.repo.join("infra/platform/workflow-holds");
    std::fs::create_dir_all(&dir).unwrap();
    write_file(&dir.join(name), body);
}

/// A HELD kind is not published by this verb (backlog 083d240e; review
/// R1 of the signer car, run 7cee49b9). `publish-workflow` declares no
/// approval, so any actor who may file an ops-request could have
/// published a held row as automation:ops-runner — and published it
/// again after a rollback — while the hold bound only publish-drift.
/// The hold sits HERE, where both machine roads pass: refused (9) in
/// real mode and under --force-tree before the registry or the CLI is
/// touched, naming the kind, the hold's source, why, what lifts it, and
/// the deliberate door; `--check` says HELD and never `--check ok`.
#[test]
fn a_held_kind_is_refused_in_real_mode_and_under_force_tree_and_check_says_held() {
    if !ready() {
        return;
    }
    let c = Case::new("held-refused");
    hold_file(&c, &format!("{KIND}.toml"), HOLD);
    for mode in [&[KIND][..], &[KIND, "--force-tree"][..]] {
        let (rc, out) = c.run(mode);
        assert_eq!(rc, 9, "{mode:?}: {out}");
        contains_all(
            &out,
            &[
                "REFUSED",
                "'maintenance-widget' is HELD out of every unattended publish",
                "declared in infra/platform/workflow-holds/maintenance-widget.toml",
                "turns on a refusal",
                "6c9183de",
                "boss workflow publish maintenance-widget infra/platform/workflows/maintenance-widget.toml",
                "run by a person from a checkout",
                "nothing published",
            ],
            &format!("{mode:?}"),
        );
        assert!(
            c.boss_calls().is_empty(),
            "{mode:?}: a held kind reached the CLI: {:?}",
            c.boss_calls()
        );
    }

    // --check still answers: HELD up front, the registry's state, and
    // where `--check ok` would have been, `--check HELD`, exit 9.
    let (rc, out) = c.run(&[KIND, "--check"]);
    assert_eq!(rc, 9, "{out}");
    contains_all(
        &out,
        &[
            "HELD: 'maintenance-widget' is HELD",
            "tree moved ahead",
            "--check HELD: would NOT publish infra/platform/workflows/maintenance-widget.toml over live v1",
        ],
        "the held check",
    );
    assert!(
        !out.contains("--check ok"),
        "a held kind is never one this verb would publish: {out}"
    );
    assert!(c.publishes().is_empty(), "{:?}", c.boss_calls());

    // Equal to live: the ordinary verdict (5), with HELD said.
    write_file(&c.live, &live_row(2, REV2_DESC, REV2_STEPS));
    let (rc, out) = c.run(&[KIND, "--check"]);
    assert_eq!(rc, 5, "{out}");
    contains_all(&out, &["HELD:", "nothing to publish"], "held and equal");
}

// ---------------------------------------------------------------------------
// The deliberate door is a packet (design b1f319bc, David 2026-11-05).
// ---------------------------------------------------------------------------

/// The request the harness hands every run (OPS_REQUEST_ID).
const REQUEST: &str = "aaaaaaaa-0000-4000-8000-000000000000";
const PACKET: &str = "b1f319bc-0000-4000-8000-0000000000aa";
const APPROVE_TITLE: &str = "Approve publishing maintenance-widget over live v1";

fn kind_file_sha(c: &Case) -> String {
    let out = Command::new("sha256sum")
        .arg(c.repo.join(format!("infra/platform/workflows/{KIND}.toml")))
        .output()
        .expect("sha256sum runs");
    String::from_utf8_lossy(&out.stdout)[..64].to_string()
}

/// Stamp `approve` (step 0) as the gateway would: a sign-off bound to
/// `step_shape_hash` of its CURRENT title and metadata.
fn stamp(packet: &mut serde_json::Value, who: &str, assurance: &str) {
    let approve = packet["steps"][0].clone();
    let shape = boss_core::job::step_shape_hash(
        approve["title"].as_str().expect("approve has a title"),
        &approve["metadata"],
    );
    packet["steps"][0]["sign_offs"] = serde_json::json!([{
        "authority_id": who, "role": "platform-admin",
        "stamped_at": "2026-11-05T16:00:00.000000Z", "shape_hash": shape,
        "assurance": assurance, "presence_nonce": "fixture-nonce",
    }]);
}

/// A publish-a-protocol packet as the jobs API serves it, signed by
/// David with a passkey over exactly this kind's file at live v1.
fn signed_packet(c: &Case) -> serde_json::Value {
    let path = format!("infra/platform/workflows/{KIND}.toml");
    signed_packet_over(c, &kind_file_sha(c), &path)
}

/// The same packet, signed over `sha` at `path`.
fn signed_packet_over(c: &Case, sha: &str, path: &str) -> serde_json::Value {
    let mut p = serde_json::json!({
        "id": PACKET, "kind": "publish-a-protocol", "status": "open",
        "metadata": {"protocol_kind": KIND},
        "steps": [
            {"id": "00000000-0000-4000-8000-0000000000a1", "spec_slug": "approve",
             "title": APPROVE_TITLE, "status": "completed",
             "assurance_required": "presence", "sign_offs_required": ["platform-admin"],
             "sign_offs": [],
             "metadata": {
                 "human_only": true, "authority_role": "platform-admin", "decision": "approved",
                 "protocol_kind": KIND,
                 "spec_path": path,
                 "spec_sha256": sha, "live_version": "1", "tree_sha": c.rev2,
                 "dry_run": "boss workflow: maintenance-widget lints clean (4 steps)",
                 "diff": "description: the tree adds a sentence; steps: the tree adds `failed`",
             }},
            {"id": "00000000-0000-4000-8000-0000000000a2", "spec_slug": "publish",
             "status": "ready",
             "metadata": {"ops_verb": "publish-workflow", "protocol_kind": KIND}},
        ],
    });
    stamp(&mut p, "emp-david", "presence");
    p
}

fn request_naming(packet: Option<&str>) -> serde_json::Value {
    let mut md =
        serde_json::json!({"host": "boss-gcp", "verb": "publish-workflow", "args": [KIND]});
    if let Some(p) = packet {
        md["for_protocol_publish"] = serde_json::json!(p);
    }
    serde_json::json!({"id": REQUEST, "kind": "ops-request", "status": "open", "metadata": md})
}

/// Plant the request and the packet where the stub curl serves job
/// reads from, and hand back the env that points it there.
fn plant_jobs(
    c: &Case,
    request: Option<&serde_json::Value>,
    packet: &serde_json::Value,
) -> Vec<(&'static str, String)> {
    let dir = c.root.join("jobs");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    if let Some(r) = request {
        write_file(&dir.join(format!("{REQUEST}.json")), &r.to_string());
    }
    write_file(&dir.join(format!("{PACKET}.json")), &packet.to_string());
    vec![("STUB_JOBS", dir.display().to_string())]
}

/// THE DOOR (design b1f319bc Q held-kind: "the packet IS the deliberate
/// door"). A held kind whose request names a publish-a-protocol packet
/// its owner signed with a passkey over exactly this file, at exactly
/// this live version, is published ONCE through the checked sequence —
/// the lint, the publish, the read-back — and says what lifted the hold.
/// --force-tree never does, signed or not.
#[test]
fn a_held_kind_is_published_through_the_packet_its_owner_signed() {
    if !ready() {
        return;
    }
    let c = Case::new("held-signed");
    hold_file(&c, &format!("{KIND}.toml"), HOLD);
    let env = plant_jobs(&c, Some(&request_naming(Some(PACKET))), &signed_packet(&c));

    let (rc, out) = c.run_env(&[KIND, "--force-tree"], &env);
    assert_eq!(
        rc, 9,
        "--force-tree never forces a hold, signed or not: {out}"
    );
    assert!(c.boss_calls().is_empty(), "{:?}", c.boss_calls());

    let (rc, out) = c.run_env(&[KIND], &env);
    assert_eq!(rc, 0, "{out}");
    contains_all(
        &out,
        &[
            "HELD (declared in infra/platform/workflow-holds/maintenance-widget.toml), and lifted for this one publish by publish-a-protocol b1f319bc-0000-4000-8000-0000000000aa",
            "signed with a passkey by emp-david",
            "against live v1",
            // The line complete-protocol-publish-on-publish-workflow-
            // answered reads (its pattern is pinned against the same
            // phrase in boss-dispatcher's publish_a_protocol_rules.rs).
            "publish-workflow: maintenance-widget v1 -> v2 live at http://sor.invalid — confirmed by reading the active row back and comparing it to infra/platform/workflows/maintenance-widget.toml (equal)",
        ],
        "the signed publish",
    );
    assert_eq!(c.publishes().len(), 1, "{:?}", c.boss_calls());
}

/// A TENANT'S protocol (backlog 6c9e0a57): the platform tree has no file
/// for the kind, so the row's text rides on the packet, as a pool's does.
/// It is published only when the owner signed exactly those bytes over
/// this live version; every other way of carrying a row is refused with
/// nothing linted and nothing published.
#[test]
fn a_tenants_row_is_published_from_the_packet_its_owner_signed() {
    if !ready() {
        return;
    }
    let c = Case::new("tenant-carried");
    let kind_file = c.repo.join(format!("infra/platform/workflows/{KIND}.toml"));
    let row = std::fs::read_to_string(&kind_file).unwrap();
    let sha = kind_file_sha(&c);
    std::fs::remove_file(&kind_file).unwrap();
    // The packet `boss workflow request` files, signed.
    let carried = |text: &str| {
        let mut p = signed_packet_over(&c, &sha, "seeds/workflows.toml");
        p["metadata"] = serde_json::json!({
            "registry": "workflow", "row_name": KIND, "protocol_kind": KIND,
            "spec_path": "seeds/workflows.toml", "row_toml": text,
        });
        p
    };
    let request = request_naming(Some(PACKET));

    // Bytes the passkey did not sign.
    let env = plant_jobs(&c, Some(&request), &carried(&format!("{row}\n# later\n")));
    let (rc, out) = c.run_env(&[KIND], &env);
    assert_eq!(rc, 9, "{out}");
    assert!(
        out.contains("these are not the bytes that were signed"),
        "{out}"
    );
    // A packet that carries the right bytes and no signature.
    let mut unsigned = carried(&row);
    unsigned["steps"][0]["sign_offs"] = serde_json::json!([]);
    let env = plant_jobs(&c, Some(&request), &unsigned);
    let (rc, out) = c.run_env(&[KIND], &env);
    assert_eq!(rc, 9, "{out}");
    // A signature over an older live version.
    let mut stale = carried(&row);
    stale["steps"][0]["metadata"]["live_version"] = serde_json::json!("0");
    stamp(&mut stale, "emp-david", "presence");
    let env = plant_jobs(&c, Some(&request), &stale);
    let (rc, out) = c.run_env(&[KIND], &env);
    assert_eq!(rc, 9, "{out}");
    assert!(out.contains("signed a diff against live v0"), "{out}");
    // A packet that carries no row: the tree's own refusal stands, and
    // the other modes never read a packet for one.
    let mut bare = carried(&row);
    bare["metadata"]["row_toml"] = serde_json::json!("");
    let env = plant_jobs(&c, Some(&request), &bare);
    assert_eq!(c.run_env(&[KIND], &env).0, 3);
    let env = plant_jobs(&c, Some(&request), &carried(&row));
    assert_eq!(c.run_env(&[KIND, "--force-tree"], &env).0, 3);
    assert_eq!(c.run_env(&[KIND, "--check"], &env).0, 3);
    assert!(c.boss_calls().is_empty(), "{:?}", c.boss_calls());

    passkey(&c, 1, Some("step approve declares presence"));
    let (rc, out) = c.run_env(&[KIND], &env);
    assert_eq!(rc, 0, "{out}");
    contains_all(
        &out,
        &[
            "the row is the tenant's, carried by publish-a-protocol",
            "signed by emp-david",
            "v1 -> v2 live",
        ],
        "the tenant's publish",
    );
    let publishes = c.publishes();
    assert_eq!(publishes.len(), 1, "{:?}", c.boss_calls());
    assert!(
        publishes[0].contains(&format!(
            "--approval {PACKET} --signed-path seeds/workflows.toml"
        )),
        "the signature goes on to the server: {publishes:?}"
    );
}

/// Every way a packet can fail to be a signature of THIS publish
/// refuses 9, names the check, and reaches neither the lint nor the
/// publish — the hold stands. Each mutation but the tamper re-stamps
/// the step, so the refusal is the named check and not the shape.
#[test]
fn a_held_kind_is_refused_when_its_packet_does_not_sign_this_publish() {
    if !ready() {
        return;
    }
    let c = Case::new("held-unsigned");
    hold_file(&c, &format!("{KIND}.toml"), HOLD);
    type Mutate = fn(&mut serde_json::Value);
    fn restamp(p: &mut serde_json::Value) {
        stamp(p, "emp-david", "presence");
    }
    let cases: Vec<(&str, Option<serde_json::Value>, Mutate, &str)> = vec![
        (
            "no link",
            Some(request_naming(None)),
            |_| {},
            "names no publish-a-protocol packet",
        ),
        ("no request", None, |_| {}, "could not be read"),
        (
            "a session stamp",
            Some(request_naming(Some(PACKET))),
            |p| stamp(p, "emp-david", "session"),
            "not presence: no passkey signed it",
        ),
        (
            "edited after signing",
            Some(request_naming(Some(PACKET))),
            |p| p["steps"][0]["metadata"]["diff"] = serde_json::json!("something else"),
            "what is on the step is not what was signed",
        ),
        (
            "a stranger signed",
            Some(request_naming(Some(PACKET))),
            |p| stamp(p, "emp-mallory", "presence"),
            "not among the approvers infra/ops/verbs/publish-workflow.json names",
        ),
        (
            "rejected",
            Some(request_naming(Some(PACKET))),
            |p| {
                p["steps"][0]["metadata"]["decision"] = serde_json::json!("rejected");
                restamp(p);
            },
            "not \"approved\"",
        ),
        (
            "other bytes",
            Some(request_naming(Some(PACKET))),
            |p| {
                p["steps"][0]["metadata"]["spec_sha256"] = serde_json::json!("0".repeat(64));
                restamp(p);
            },
            "these are not the bytes that were signed",
        ),
        (
            "another kind",
            Some(request_naming(Some(PACKET))),
            |p| p["metadata"]["protocol_kind"] = serde_json::json!("ops-request"),
            "asks to publish ops-request, not maintenance-widget",
        ),
        (
            "already spent",
            Some(request_naming(Some(PACKET))),
            |p| p["steps"][1]["status"] = serde_json::json!("completed"),
            "a signature is spent on one publish",
        ),
        (
            "closed",
            Some(request_naming(Some(PACKET))),
            |p| p["status"] = serde_json::json!("closed"),
            "is closed, not open",
        ),
        (
            "not signed yet",
            Some(request_naming(Some(PACKET))),
            |p| p["steps"][0]["status"] = serde_json::json!("ready"),
            "a ready publish step is a flag, not a signature",
        ),
        (
            "live moved",
            Some(request_naming(Some(PACKET))),
            |p| {
                p["steps"][0]["metadata"]["live_version"] = serde_json::json!("7");
                restamp(p);
            },
            "signed a diff against live v7, and live is v1 now",
        ),
    ];
    for (name, request, mutate, says) in cases {
        let mut packet = signed_packet(&c);
        mutate(&mut packet);
        let env = plant_jobs(&c, request.as_ref(), &packet);
        let (rc, out) = c.run_env(&[KIND], &env);
        assert_eq!(rc, 9, "{name}: {out}");
        contains_all(
            &out,
            &[
                "REFUSED",
                "'maintenance-widget' is HELD out of every unattended publish",
                says,
                "nothing published",
            ],
            name,
        );
        assert!(
            c.boss_calls().is_empty(),
            "{name}: a refused signature reached the CLI: {:?}",
            c.boss_calls()
        );
    }
}

// ---------------------------------------------------------------------------
// A passkey-protected kind is the owner's to sign, held or not (backlog
// 5af64799).
// ---------------------------------------------------------------------------

const PRESENCE_WHY: &str = "its step approve declares assurance_required = presence";

/// Plant the server's judgement of the live row, as
/// `GET /api/workflows/{kind}/passkey` answers it.
fn passkey(c: &Case, live_version: u32, why: Option<&str>) {
    write_file(
        &c.root.join("passkey.json"),
        &serde_json::json!({
            "kind": KIND, "live_version": live_version, "retired": false,
            "protected": why.is_some(), "why": why,
        })
        .to_string(),
    );
}

/// THE STRANDED DRAFT. Measured 2026-11-18 01:29Z: publish-drift
/// --for-real (ops-request 489680c9) ran this verb for publish-to-github,
/// whose approve step declares presence but which no hold names; the CLI
/// created draft v18 and the server refused the unsigned publish 409,
/// stranding v18. A kind the SERVER judges passkey-protected is answered
/// like a held one, from the server's own judgement read through the
/// API, never re-derived here: `--check HELD` (what --file-held files
/// and --for-real skips), refused 9 in real mode without a signature and
/// under --force-tree — each BEFORE the CLI creates a draft — and
/// published, carrying the packet to the server, when the request names
/// a packet its owner signed. A stub registry whose live row is
/// protected and not held.
#[test]
fn a_passkey_protected_kind_that_is_not_held_is_routed_to_its_owners_passkey() {
    if !ready() {
        return;
    }
    let c = Case::new("passkey-protected");
    passkey(&c, 1, Some(PRESENCE_WHY));
    let curl_log = c.root.join("curl.log");

    let (rc, out) = c.run_env(
        &[KIND, "--check"],
        &[("STUB_CURL_LOG", curl_log.display().to_string())],
    );
    assert_eq!(rc, 9, "{out}");
    contains_all(
        &out,
        &[
            "PASSKEY-PROTECTED (judged by the server, GET /api/workflows/maintenance-widget/passkey): its step approve declares assurance_required = presence",
            "lints clean",
            "--check HELD: would NOT publish infra/platform/workflows/maintenance-widget.toml over live v1",
            "the kind is passkey-protected",
            &format!("; spec sha256 {}", kind_file_sha(&c)),
        ],
        "the protected check",
    );
    assert!(
        !out.contains("--check ok") && !out.contains("is HELD out of"),
        "a protected kind is not one this verb would publish, nor a declared hold: {out}"
    );
    // Asked signed: the dispatcher withholds the edges from a caller
    // that cannot read every packet.
    let argv = std::fs::read_to_string(&curl_log).unwrap_or_default();
    assert!(
        argv.lines()
            .any(|l| l.contains("/api/workflows/maintenance-widget/passkey")
                && l.contains("x-boss-user")),
        "the judgement is read from the server, signed: {argv}"
    );

    // Real mode, no signature: refused before the CLI creates anything.
    for (name, env) in [
        ("no request", Vec::new()),
        (
            "no link",
            plant_jobs(&c, Some(&request_naming(None)), &signed_packet(&c)),
        ),
    ] {
        let _ = std::fs::remove_file(&c.boss_log);
        let (rc, out) = c.run_env(&[KIND], &env);
        assert_eq!(rc, 9, "{name}: {out}");
        contains_all(
            &out,
            &[
                "REFUSED",
                "live maintenance-widget v1 is passkey-protected",
                "no draft created",
                "publish-drift --file-held files that packet",
            ],
            name,
        );
        assert!(c.publishes().is_empty(), "{name}: {:?}", c.boss_calls());
    }
    let _ = std::fs::remove_file(&c.boss_log);
    let (rc, out) = c.run(&[KIND, "--force-tree"]);
    assert_eq!(rc, 9, "{out}");
    contains_all(&out, &["never over a passkey"], "force-tree");
    assert!(c.publishes().is_empty(), "{:?}", c.boss_calls());

    // A packet its owner signed for exactly this publish: published
    // once, the packet carried to the server that judges it.
    let env = plant_jobs(&c, Some(&request_naming(Some(PACKET))), &signed_packet(&c));
    let (rc, out) = c.run_env(&[KIND], &env);
    assert_eq!(rc, 0, "{out}");
    let published = c.publishes();
    assert_eq!(published.len(), 1, "{:?}", c.boss_calls());
    assert!(
        published[0].contains(&format!("--approval {PACKET}")),
        "the signature rides to the server: {published:?}"
    );
}

/// The judgement is asked only where a publish would follow, and an
/// answer that cannot be read — or that judged another live version —
/// is not "unprotected": 75, nothing written.
#[test]
fn an_unread_passkey_judgement_cannot_answer_and_an_equal_row_never_asks() {
    if !ready() {
        return;
    }
    let c = Case::new("passkey-unread");
    for mode in [&[KIND, "--check"][..], &[KIND][..]] {
        let (rc, out) = c.run_env(mode, &[("STUB_PASSKEY_CODE", "404".into())]);
        assert_eq!(rc, 75, "{mode:?}: {out}");
        contains_all(
            &out,
            &[
                "cannot answer",
                "/api/workflows/maintenance-widget/passkey",
                "HTTP 404",
                "nothing written",
            ],
            &format!("{mode:?}"),
        );
        assert!(c.publishes().is_empty(), "{mode:?}: {:?}", c.boss_calls());
    }
    passkey(&c, 7, Some(PRESENCE_WHY));
    let (rc, out) = c.run(&[KIND, "--check"]);
    assert_eq!(rc, 75, "{out}");
    contains_all(&out, &["live moved between the two reads"], "moved");

    // Equal to live: the ordinary verdict, the judgement never asked.
    write_file(&c.live, &live_row(2, REV2_DESC, REV2_STEPS));
    let (rc, out) = c.run_env(&[KIND, "--check"], &[("STUB_PASSKEY_CODE", "500".into())]);
    assert_eq!(rc, 5, "{out}");
}

/// The stub `boss` with one act added to its lint: `hook`, run inside
/// the `--dry-run` branch before it answers — the moment a converge
/// can move the checkout while the CLI is working.
fn hook_the_lint(c: &Case, hook: &str) {
    let original = std::fs::read_to_string(c.bin.join("boss")).unwrap();
    let hooked = original.replace(
        "echo \"boss workflow: $3 lints clean (4 steps)\"; exit 0 ;;",
        &format!("{hook}; echo \"boss workflow: $3 lints clean (4 steps)\"; exit 0 ;;"),
    );
    assert_ne!(hooked, original, "the lint branch of the stub moved");
    write_exec(&c.bin.join("boss"), &hooked);
}

/// THE SIGNED BYTES ARE READ ONCE (review R1 of car 214ae147, Codex run
/// 753b6bd7, its fixture). The signature was checked against a hash of
/// the CHECKOUT's file, and the lint, the publish and the read-back each
/// read that mutable path again, so a file that moved during the lint
/// was published under the old signature (signed 7708bbb7, published
/// 4da8ebc8, read back "equal" to the new bytes). Every reader now
/// takes one private copy, hashed once; here the bytes handed to the
/// lint change under it, and the run stops before the publish with
/// nothing written.
#[test]
fn bytes_that_change_under_the_lint_are_never_published() {
    if !ready() {
        return;
    }
    let c = Case::new("signed-race");
    hold_file(&c, &format!("{KIND}.toml"), HOLD);
    let p = signed_packet(&c);
    let replacement = REV2_KIND_FILE.replace(REV2_DESC, "UNAPPROVED CONVERGED ROW");
    assert_ne!(replacement, REV2_KIND_FILE);
    write_file(&c.root.join("next.toml"), &replacement);
    write_file(
        &c.root.join("next-live.json"),
        &live_row(2, "UNAPPROVED CONVERGED ROW", REV2_STEPS),
    );
    hook_the_lint(
        &c,
        "cp \"$REVIEW_NEXT\" \"$4\"; cp \"$REVIEW_NEXT_LIVE\" \"$STUB_LIVE_AFTER\"",
    );
    let mut env = plant_jobs(&c, Some(&request_naming(Some(PACKET))), &p);
    env.push((
        "REVIEW_NEXT",
        c.root.join("next.toml").display().to_string(),
    ));
    env.push((
        "REVIEW_NEXT_LIVE",
        c.root.join("next-live.json").display().to_string(),
    ));
    let (rc, out) = c.run_env(&[KIND], &env);
    assert!(
        c.publishes().is_empty(),
        "bytes that moved after the signature was checked were published: {out}"
    );
    assert_eq!(rc, 75, "{out}");
    contains_all(
        &out,
        &["not the bytes in hand", "nothing published"],
        "the refusal",
    );
}

/// The same race in the shape it takes on boss-gcp: the CHECKOUT moves
/// (a converge pulls a newer edit) while the CLI lints. The approval is
/// for the bytes read at the start, so those — the run's own copy — are
/// what is linted, published and read back equal; the checkout's new
/// bytes are the next packet's business. Before the copy, the publish
/// sent the new file and its read-back failed (exit 7) AFTER writing.
#[test]
fn a_checkout_that_moves_during_the_lint_publishes_the_signed_bytes() {
    if !ready() {
        return;
    }
    let c = Case::new("checkout-moves");
    hold_file(&c, &format!("{KIND}.toml"), HOLD);
    let p = signed_packet(&c);
    let signed = kind_file_sha(&c);
    let kind_file = c.repo.join(format!("infra/platform/workflows/{KIND}.toml"));
    write_file(
        &c.root.join("next.toml"),
        &REV2_KIND_FILE.replace(REV2_DESC, "UNAPPROVED CONVERGED ROW"),
    );
    hook_the_lint(&c, "cp \"$REVIEW_NEXT\" \"$REVIEW_CHECKOUT_FILE\"");
    let mut env = plant_jobs(&c, Some(&request_naming(Some(PACKET))), &p);
    env.push((
        "REVIEW_NEXT",
        c.root.join("next.toml").display().to_string(),
    ));
    env.push(("REVIEW_CHECKOUT_FILE", kind_file.display().to_string()));
    let (rc, out) = c.run_env(&[KIND], &env);
    assert_ne!(kind_file_sha(&c), signed, "the hook moved the checkout");
    assert_eq!(rc, 0, "{out}");
    let published = c.publishes();
    assert_eq!(published.len(), 1, "{:?}", c.boss_calls());
    assert!(
        !published[0].contains(&kind_file.display().to_string()),
        "the publish read the mutable checkout path, not the run's copy: {published:?}"
    );
    contains_all(
        &out,
        &[
            &format!("sha256 {signed}"),
            "maintenance-widget v1 -> v2 live",
            "(equal)",
        ],
        "the signed bytes, published and read back",
    );
}

/// The copy lives outside the checkout, so the CLI's tenant lookup —
/// the nearest ancestor holding `tenant.toml` or `seeds/tenant.toml`
/// (boss-cli tenant.rs `manifest_of`) — walks the TEMP directory's
/// ancestry instead. A manifest planted there (a shared /tmp) would
/// publish a platform row as that tenant's, and the read-back compare
/// leaves the loader-stamped owning_team out. Refused, before the CLI.
#[test]
fn a_tenant_manifest_above_the_runs_copy_is_refused() {
    if !ready() {
        return;
    }
    let c = Case::new("tmp-manifest");
    let tmpdir = c.root.join("tmpdir");
    std::fs::create_dir_all(&tmpdir).unwrap();
    write_file(
        &tmpdir.join("tenant.toml"),
        "[meta]\ntenant_id = \"planted\"\n",
    );
    let (rc, out) = c.run_env(&[KIND], &[("TMPDIR", tmpdir.display().to_string())]);
    assert_eq!(rc, 78, "{out}");
    assert!(c.boss_calls().is_empty(), "{:?}", c.boss_calls());
    contains_all(&out, &["tenant.toml", "nothing published"], "the refusal");
}

/// §9a: the two manifest names the refusal above looks for are the CLI's
/// own (`manifest_of`). A name the CLI learns and the script does not is
/// a planted manifest the script cannot see.
#[test]
fn the_tenant_manifest_names_are_the_clis() {
    let tenant_rs =
        std::fs::read_to_string(repo_root().join("crates/orchestrators/boss-cli/src/tenant.rs"))
            .unwrap();
    let body = tenant_rs
        .split("pub fn manifest_of(")
        .nth(1)
        .expect("boss-cli tenant.rs defines manifest_of");
    let list = &body[body.find('[').unwrap() + 1..body.find(']').unwrap()];
    let cli: Vec<&str> = list
        .split(',')
        .map(|s| s.trim().trim_matches('"'))
        .filter(|s| !s.is_empty())
        .collect();
    let script = std::fs::read_to_string(repo_root().join(SCRIPT)).unwrap();
    let line = script
        .lines()
        .find(|l| l.starts_with("TENANT_MANIFESTS=\""))
        .expect("publish-workflow.sh declares TENANT_MANIFESTS");
    let ours: Vec<&str> = line
        .trim_start_matches("TENANT_MANIFESTS=\"")
        .trim_end_matches('"')
        .split_whitespace()
        .collect();
    assert_eq!(ours, cli, "publish-workflow.sh's TENANT_MANIFESTS");
}

/// FAIL CLOSED, here too: holds that cannot be read refuse EVERY mode
/// (78), naming the file, before the CLI or the registry is touched.
#[test]
fn holds_that_cannot_be_read_refuse_every_mode_of_the_one_kind_verb() {
    if !ready() {
        return;
    }
    let c = Case::new("held-unreadable");
    hold_file(&c, &format!("{KIND}.toml"), "drift_publish = \"held\"\n");
    for mode in [
        &[KIND][..],
        &[KIND, "--force-tree"][..],
        &[KIND, "--check"][..],
    ] {
        let (rc, out) = c.run(mode);
        assert_eq!(rc, 78, "{mode:?}: {out}");
        contains_all(
            &out,
            &[
                "REFUSED",
                "workflow-holds/maintenance-widget.toml",
                "`why`",
                "nothing published",
            ],
            &format!("{mode:?}"),
        );
        assert!(c.boss_calls().is_empty(), "{mode:?}: {:?}", c.boss_calls());
    }
    // A hold for ANOTHER kind that cannot be read refuses this one too:
    // the reader answers whole or not at all.
    let c = Case::new("held-unreadable-other");
    hold_file(&c, "some-other-kind.toml", HOLD);
    let (rc, out) = c.run(&[KIND]);
    assert_eq!(rc, 78, "{out}");
    assert!(c.boss_calls().is_empty(), "{:?}", c.boss_calls());
}

/// No default hold (backlog a4b57aca): a row that declares a field
/// `writer` was held with no file at all until that car, and a
/// `released` file handed it back. Whether its publish needs a person is
/// the server's passkey rule now, so it publishes exactly as any row does.
#[test]
fn a_row_declaring_a_writer_is_not_held_by_default() {
    if !ready() {
        return;
    }
    let c = Case::new("held-default");
    let with_writer = REV2_KIND_FILE.replacen(
        "fields = [{ name = \"result\", field_type = \"string\", required = true }]",
        "fields = [{ name = \"result\", field_type = \"string\", required = true, writer = \"signer\" }]",
        1,
    );
    assert_ne!(
        with_writer, REV2_KIND_FILE,
        "the fixture row gained a writer"
    );
    write_file(
        &c.repo.join(format!("infra/platform/workflows/{KIND}.toml")),
        &with_writer,
    );
    // What the stub registry holds after the publish. Left as the plain
    // rev2 row — no writer — the read-back is NOT CONFIRMED (7): the
    // version moved and the refusal did not go live. Until backlog
    // aa28f921 that row read "confirmed (equal)", and this test passed
    // over exactly the publish it should have refused to vouch for.
    let (rc, out) = c.run(&[KIND]);
    assert_eq!(rc, 7, "{out}");
    contains_all(
        &out,
        &[
            "NOT CONFIRMED",
            "steps[run].fields[result].writer",
            "tree=signer",
            "live=<absent>",
        ],
        "a publish whose writer did not go live is not confirmed",
    );
    // And with the writer live, it is.
    write_file(&c.live, &live_row(1, REV1_DESC, REV1_STEPS));
    let with_writer_live = REV2_STEPS.replacen(
        r#"{"name":"result","field_type":"string","required":true}"#,
        r#"{"name":"result","field_type":"string","required":true,"writer":"signer"}"#,
        1,
    );
    assert_ne!(with_writer_live, REV2_STEPS);
    write_file(&c.live_after, &live_row(2, REV2_DESC, &with_writer_live));
    std::fs::remove_file(&c.boss_log).unwrap();
    let (rc, out) = c.run(&[KIND]);
    assert_eq!(rc, 0, "{out}");
    contains_all(&out, &["v1 -> v2", "confirmed"], "the writer row");
    assert_eq!(c.publishes().len(), 1, "{:?}", c.boss_calls());
}

/// The earned shipped release reaches the one-kind road too. Restoring
/// an explicit hold refuses both ordinary and force-tree modes before
/// any publish: a rollback must rehold before its deliberate publication.
#[test]
fn the_shipped_evidence_row_is_held_and_only_a_lifted_hold_reaches_drift() {
    if !ready() {
        return;
    }
    let c = Case::new("held-shipped-signer");
    let shipped = |rel: &str| std::fs::read_to_string(repo_root().join(rel));
    write_file(
        &c.repo.join("infra/platform/workflows/ops-request.toml"),
        &shipped("infra/platform/workflows/ops-request.toml").expect("the shipped ops-request row"),
    );
    hold_file(
        &c,
        "ops-request.toml",
        &shipped("infra/platform/workflow-holds/ops-request.toml")
            .expect("the shipped tree declares what it says about ops-request"),
    );
    // The stub registry carries the unrelated synthetic maintenance row.
    // Check-only must reach the comparison's drift refusal, rather than
    // bypass it merely because the shipped publication hold was released.
    let (rc, out) = c.run(&["ops-request"]);
    assert_eq!(rc, 9, "{out}");
    contains_all(
        &out,
        &["'ops-request' is HELD", "6b8e4e5a"],
        "protected evidence publication is owed",
    );
    assert!(c.boss_calls().is_empty());
    // Lifting the hold is deleting its file (no `released` state since
    // backlog a4b57aca).
    std::fs::remove_file(
        c.repo
            .join("infra/platform/workflow-holds")
            .join("ops-request.toml"),
    )
    .unwrap();
    let (rc, out) = c.run(&["ops-request", "--check"]);
    assert_eq!(rc, 6, "{out}");
    assert!(
        !out.contains("'ops-request' is HELD"),
        "the earned shipped release must not retain the publication hold: {out}"
    );
    contains_all(
        &out,
        &["carries what the tree never said"],
        "the release preserves the independent drift refusal",
    );
    assert!(c.publishes().is_empty(), "check-only never publishes");

    hold_file(&c, "ops-request.toml", HOLD);
    for mode in [&["ops-request"][..], &["ops-request", "--force-tree"][..]] {
        let (rc, out) = c.run(mode);
        assert_eq!(rc, 9, "{mode:?}: {out}");
        contains_all(
            &out,
            &[
                "REFUSED",
                "'ops-request' is HELD out of every unattended publish",
                "declared in infra/platform/workflow-holds/ops-request.toml",
                "6c9183de",
                "boss workflow publish ops-request infra/platform/workflows/ops-request.toml",
                "nothing published",
            ],
            &format!("{mode:?}"),
        );
        assert!(
            c.boss_calls().is_empty(),
            "{mode:?}: the signer row reached the CLI: {:?}",
            c.boss_calls()
        );
    }
}

/// `--check` reaches the same verdict and stops short of writing: the
/// lint runs, no publish does, and the output says what would happen.
#[test]
fn check_reaches_the_verdict_without_publishing() {
    if !ready() {
        return;
    }
    let c = Case::new("check");
    let (rc, out) = c.run(&[KIND, "--check"]);
    assert_eq!(rc, 0, "{out}");
    contains_all(
        &out,
        &["--check", "would publish", "v1"],
        "the check report",
    );
    assert!(c.publishes().is_empty(), "--check published: {out}");
    assert_eq!(
        c.boss_calls().len(),
        1,
        "--check lints once: {:?}",
        c.boss_calls()
    );
    // And a check over an operator edit reports the refusal, non-zero.
    write_file(&c.live, &live_row(7, REV1_DESC, OPERATOR_STEPS));
    let (rc, out) = c.run(&[KIND, "--check"]);
    assert_eq!(rc, 6, "{out}");
    contains_all(&out, &["REFUSED", "never said"], "the check refusal");
}

/// `--force-tree` is the approve: it publishes over a live row the tree
/// never said, and says in the output that it did so over named drift.
#[test]
fn force_tree_publishes_over_an_operator_edit_and_says_so() {
    if !ready() {
        return;
    }
    let c = Case::new("force");
    write_file(&c.live, &live_row(7, REV1_DESC, OPERATOR_STEPS));
    write_file(&c.live_after, &live_row(8, REV2_DESC, REV2_STEPS));
    let (rc, out) = c.run(&[KIND, "--force-tree"]);
    assert_eq!(rc, 0, "{out}");
    contains_all(
        &out,
        &[
            "FORCED",
            "never said",
            "steps[run].fields.names",
            "v7 -> v8",
            "confirmed",
        ],
        "the forced publish report",
    );
    assert_eq!(c.publishes().len(), 1, "{:?}", c.boss_calls());
}

/// A publish that `boss` reports as done but that the registry does not
/// show is not a success: the read-back is the verdict.
#[test]
fn a_publish_the_registry_does_not_show_is_not_reported_as_one() {
    if !ready() {
        return;
    }
    let c = Case::new("unconfirmed");
    let (rc, out) = c.run_env(&[KIND], &[("STUB_NO_EFFECT", "1".into())]);
    assert_eq!(rc, 7, "{out}");
    contains_all(&out, &["NOT CONFIRMED", "v1"], "the unconfirmed report");
    let (rc, out) = c.run_env(&[KIND], &[("STUB_PUBLISH_FAIL", "1".into())]);
    assert_eq!(rc, 7, "{out}");
    contains_all(
        &out,
        &["boss workflow publish", "500"],
        "the failed publish carries boss's words",
    );
}

/// A registry that cannot be read is 75 — cannot answer — never a
/// verdict about the tree; and no system of record is a configuration
/// fault, refused before anything runs.
#[test]
fn an_unreadable_registry_cannot_answer_and_no_sor_is_a_config_fault() {
    if !ready() {
        return;
    }
    let c = Case::new("down");
    let (rc, out) = c.run_env(&[KIND], &[("STUB_REGISTRY_DOWN", "1".into())]);
    assert_eq!(rc, 75, "{out}");
    contains_all(
        &out,
        &["could not read", "/api/workflows/"],
        "the cannot-answer report",
    );
    assert!(
        c.boss_calls().is_empty(),
        "boss ran without a registry: {out}"
    );
    let (rc, out) = c.run_env(&[KIND], &[("BOSS_JOBS_URL", String::new())]);
    assert_eq!(rc, 78, "{out}");
    contains_all(&out, &["BOSS_JOBS_URL"], "the config refusal");
}

/// The kind is pattern-checked in the script too, and a second arg
/// outside the two modes is refused by name — the runner's check and
/// the script's agree on the shape.
#[test]
fn a_malformed_kind_or_a_foreign_mode_is_refused_before_anything_runs() {
    if !ready() {
        return;
    }
    let c = Case::new("args");
    for (args, needle) in [
        (vec!["Maintenance Widget"], "kind"),
        (vec![KIND, "--now"], "--check"),
        (vec![], "usage"),
    ] {
        let (rc, out) = c.run(&args);
        assert_eq!(rc, 2, "{args:?}: {out}");
        assert!(
            out.contains(needle),
            "{args:?}: expected `{needle}` in {out}"
        );
    }
    assert!(c.boss_calls().is_empty());
}

// ---------------------------------------------------------------------------
// The comparator applies the loader's audience projection.
// ---------------------------------------------------------------------------

/// A file that declares `audience = { role = "platform-admin" }` and no
/// bare `authority_role` renders — through the seed loader's projection
/// (boss-jobs/src/audience.rs `selectors_for`) — to a row carrying BOTH.
/// The comparator must read the file the same way, or a correct publish
/// reads as NOT CONFIRMED, which happened on 2026-09-16 02:10Z (backlog-
/// item v8, ops-request deb264ed): `steps[1].authority_role tree=<absent>
/// live=platform-admin`. With the projection the two compare EQUAL.
#[test]
fn a_declared_audience_compares_equal_to_its_projected_authority_role() {
    if !ready() {
        return;
    }
    let c = Case::new("audience");
    let file = c.repo.join(format!("infra/platform/workflows/{KIND}.toml"));
    let with_audience = REV2_KIND_FILE.replace(
        "authority_role = \"platform-admin\"",
        "audience = { role = \"platform-admin\" }",
    );
    assert_ne!(
        with_audience, REV2_KIND_FILE,
        "the fixture must declare an audience"
    );
    write_file(&file, &with_audience);
    // Live: the projected row — audience AND authority_role, as the
    // loader writes it (REV2 steps with the audience key added).
    let projected = REV2_STEPS.replace(
        "\"authority_role\":\"platform-admin\"",
        "\"authority_role\":\"platform-admin\",\"audience\":{\"role\":\"platform-admin\"}",
    );
    assert_ne!(projected, REV2_STEPS);
    write_file(&c.live, &live_row(2, REV2_DESC, &projected));
    let (rc, out) = c.run(&[KIND, "--check"]);
    assert_eq!(
        rc, 5,
        "a projected row equals its file — nothing to publish:\n{out}"
    );
    contains_all(&out, &["nothing to publish"], "the equal verdict");
    assert!(
        !out.contains("authority_role"),
        "the projection must not surface as a diff: {out}"
    );
}

/// A step's `agent` block is part of what the tree says (design
/// c87fb59b car 1, 2026-09-18): a tree step that gains one over an
/// otherwise-equal live row is the tree AHEAD, and the same block on
/// both sides is equal. Measured the day the block landed: the live
/// backlog-item v2 carried no agent block while its file did, this
/// comparison answered "equal — nothing to publish", the lint agreed,
/// and `boss dispatch` refused every build step for want of the block
/// nobody had published. A field the comparison does not read cannot
/// reach the registry through this door.
#[test]
fn a_step_that_gains_an_agent_block_is_the_tree_ahead_and_an_equal_block_is_equal() {
    if !ready() {
        return;
    }
    let c = Case::new("agent-block");
    let file = c.repo.join(format!("infra/platform/workflows/{KIND}.toml"));
    let with_agent = REV2_KIND_FILE.replace(
        "authority_role = \"platform-admin\"",
        "authority_role = \"platform-admin\"\nagent = { profile = \"builder\", model = \"opus-5[1m]\", budget_usd = 5, effort = \"high\" }",
    );
    assert_ne!(
        with_agent, REV2_KIND_FILE,
        "the fixture must declare an agent block"
    );
    write_file(&file, &with_agent);
    // Live: REV2 without the block — the tree is ahead by the block alone.
    write_file(&c.live, &live_row(2, REV2_DESC, REV2_STEPS));
    let (rc, out) = c.run(&[KIND, "--check"]);
    assert_eq!(
        rc, 0,
        "a step that gained an agent block is the tree ahead:\n{out}"
    );
    contains_all(&out, &["would publish"], "the ahead verdict");
    // Live: the same block projected — equal, nothing to publish.
    let projected = REV2_STEPS.replace(
        "\"authority_role\":\"platform-admin\"",
        "\"authority_role\":\"platform-admin\",\"agent\":{\"profile\":\"builder\",\"model\":\"opus-5[1m]\",\"budget_usd\":5.0,\"effort\":\"high\"}",
    );
    assert_ne!(projected, REV2_STEPS);
    write_file(&c.live, &live_row(2, REV2_DESC, &projected));
    let (rc, out) = c.run(&[KIND, "--check"]);
    assert_eq!(rc, 5, "the same block on both sides is equal:\n{out}");
    contains_all(&out, &["nothing to publish"], "the equal verdict");
}

// ---------------------------------------------------------------------------
// The comparison covers what decides WHO MAY WRITE (backlog aa28f921).
// ---------------------------------------------------------------------------

/// The fixture row with a refusal on its `run` step: a field `writer`, a
/// step `executor`, a raised `assurance_required` and a sign-off.
fn refusal_row_file() -> String {
    let out = REV2_KIND_FILE.replacen(
        "fields = [{ name = \"result\", field_type = \"string\", required = true }]",
        "executor = \"agent\"\nassurance_required = \"presence\"\nsign_offs_required = [\"platform-admin\"]\nfields = [{ name = \"result\", field_type = \"string\", required = true, writer = \"signer\" }]",
        1,
    );
    assert_ne!(out, REV2_KIND_FILE, "the fixture row gained its refusals");
    out
}

/// The same row as the registry hands it back, each refusal a separate
/// fragment so a case can drop exactly one.
fn refusal_row_live(writer: &str, executor: &str, assurance: &str, sign_offs: &str) -> String {
    let run = format!(
        r#"{{"title":"run","kind":"task","ready_when":"steps.scheduled.done","title_template":"Sweep the widgets","sign_offs_required":[{sign_offs}],"fields":[{{"name":"result","field_type":"string","required":true,"filled_by":"executor"{writer}}}],"authority_role":"platform-admin","metadata_defaults":null{executor}{assurance}}}"#
    );
    let plain_run = r#"{"title":"run","kind":"task","ready_when":"steps.scheduled.done","title_template":"Sweep the widgets","sign_offs_required":[],"fields":[{"name":"result","field_type":"string","required":true}],"authority_role":"platform-admin","metadata_defaults":null}"#;
    let steps = REV2_STEPS.replacen(plain_run, &run, 1);
    assert_ne!(
        steps, REV2_STEPS,
        "the live fixture's run step was replaced"
    );
    live_row(2, REV2_DESC, &steps)
}

const LIVE_WRITER: &str = r#","writer":"signer""#;
const LIVE_EXECUTOR: &str = r#","executor":"agent""#;
const LIVE_ASSURANCE: &str = r#","assurance_required":"presence""#;
const LIVE_SIGN_OFFS: &str = r#""platform-admin""#;

/// THE FINDING (backlog aa28f921; review 4746c046, F1). The comparator
/// read a field as (name, type, required) and a step as nine named keys,
/// so a live row that kept its fields and lost only its `writer` read
/// EQUAL — "nothing to publish", forever — and the same for a step's
/// `executor`, `assurance_required` and `sign_offs_required`. Those are
/// the keys that decide who may write a field, who may run a step and
/// what stamp it takes, so the one drift nothing could see was the drift
/// of a refusal. Each is its own case: the tree declares all four, the
/// live row lacks exactly one, and the verb must read DRIFT and name the
/// step and the key. A live row the tree never said is refused (6), and
/// the refusal is where the names are read.
#[test]
fn a_live_row_that_lost_a_writer_an_executor_an_assurance_or_a_sign_off_reads_as_drift() {
    if !ready() {
        return;
    }
    let c = Case::new("lost-refusal");
    write_file(
        &c.repo.join(format!("infra/platform/workflows/{KIND}.toml")),
        &refusal_row_file(),
    );
    // No default hold since backlog a4b57aca: a row declaring a writer
    // or an executor is not held, so the comparison is reached directly.

    // Control: the live row carrying all four is the tree's row.
    write_file(
        &c.live,
        &refusal_row_live(LIVE_WRITER, LIVE_EXECUTOR, LIVE_ASSURANCE, LIVE_SIGN_OFFS),
    );
    let (rc, out) = c.run(&[KIND, "--check"]);
    assert_eq!(rc, 5, "the row with every refusal equals its file:\n{out}");

    for (what, live, path, tree_says) in [
        (
            "writer",
            refusal_row_live("", LIVE_EXECUTOR, LIVE_ASSURANCE, LIVE_SIGN_OFFS),
            "steps[run].fields[result].writer",
            "tree=signer",
        ),
        (
            "executor",
            refusal_row_live(LIVE_WRITER, "", LIVE_ASSURANCE, LIVE_SIGN_OFFS),
            "steps[run].executor",
            "tree=agent",
        ),
        (
            "assurance_required",
            refusal_row_live(LIVE_WRITER, LIVE_EXECUTOR, "", LIVE_SIGN_OFFS),
            "steps[run].assurance_required",
            "tree=presence",
        ),
        (
            "sign_offs_required",
            refusal_row_live(LIVE_WRITER, LIVE_EXECUTOR, LIVE_ASSURANCE, ""),
            "steps[run].sign_offs_required",
            "tree=[\"platform-admin\"]",
        ),
    ] {
        write_file(&c.live, &live);
        let (rc, out) = c.run(&[KIND, "--check"]);
        assert_eq!(
            rc, 6,
            "a live row that lost its {what} is a row the tree never said, not an equal one:\n{out}"
        );
        contains_all(
            &out,
            &["differs from", path, tree_says, "live=<absent>"],
            &format!("the lost {what} is named by step and key"),
        );
        // Exactly that key: one lost refusal is one finding.
        assert_eq!(
            out.matches("live=").count(),
            1,
            "the lost {what} is the only finding:\n{out}"
        );
    }
    assert!(c.publishes().is_empty(), "--check published");
}

/// The other two shapes the review measured: a writer whose VALUE
/// changed, and a key the LIVE row states that the file does not. The old
/// comparison walked only the tree's keys, so a live-only key was never
/// named even where the rows compared unequal — on 2026-10-08 ten live
/// kinds were REFUSED on every publish-drift check with an EMPTY list of
/// fields (ops-request cd348af1), over an agent block's defaulted
/// `executor_provenance` that only the registry side spelled.
#[test]
fn a_changed_writer_and_a_key_only_the_live_row_states_are_both_named() {
    if !ready() {
        return;
    }
    let c = Case::new("changed-writer");
    write_file(
        &c.repo.join(format!("infra/platform/workflows/{KIND}.toml")),
        &refusal_row_file(),
    );
    write_file(
        &c.live,
        &refusal_row_live(
            r#","writer":"runner:ops""#,
            r#","executor":"agent","labor_hours":2.0"#,
            LIVE_ASSURANCE,
            LIVE_SIGN_OFFS,
        ),
    );
    let (rc, out) = c.run(&[KIND, "--check"]);
    assert_eq!(rc, 6, "{out}");
    contains_all(
        &out,
        &[
            "steps[run].fields[result].writer",
            "tree=signer",
            "live=runner:ops",
            "steps[run].labor_hours",
            "tree=<absent>",
            "live=2.0",
        ],
        "a changed writer and a live-only key",
    );
}

/// NO LIST TO EXTEND. The keys compared are whatever either side states,
/// so a key nobody has thought of yet is compared the day it is written:
/// one on the workflow, one on a step and one on a field, each present on
/// the live row alone, are each named. (What the loader's own defaults do
/// to that rule is pinned over the real bundle and the real loader in
/// workflow_row_compare_py.rs.)
#[test]
fn a_key_nobody_listed_is_compared_the_day_it_is_written() {
    if !ready() {
        return;
    }
    let c = Case::new("unlisted-key");
    let steps = REV2_STEPS
        .replacen(
            r#""title":"run","#,
            r#""title":"run","a_step_key_of_tomorrow":"x","#,
            1,
        )
        .replacen(
            r#""name":"result","#,
            r#""name":"result","a_field_key_of_tomorrow":"y","#,
            1,
        );
    let live = live_row(2, REV2_DESC, &steps).replacen(
        r#""status":"active","#,
        r#""status":"active","a_row_key_of_tomorrow":"z","#,
        1,
    );
    write_file(&c.live, &live);
    let (rc, out) = c.run(&[KIND, "--check"]);
    assert_eq!(rc, 6, "{out}");
    contains_all(
        &out,
        &[
            "a_row_key_of_tomorrow",
            "steps[run].a_step_key_of_tomorrow",
            "steps[run].fields[result].a_field_key_of_tomorrow",
        ],
        "each unlisted key is named",
    );
}

// ---------------------------------------------------------------------------
// The host's CLI must be able to read what it is asked to publish.
// ---------------------------------------------------------------------------

/// The first live run (ops-request 25cb2f71, 2026-09-15 16:36Z; backlog
/// fec2851f): boss-gcp's `/usr/local/bin/boss` predated the bundle
/// loader (c17827f3, 2026-09-08), rejected the kind file as "is not
/// JSON", and the script reported exit 4 — "the tree's file does not
/// lint clean" — about a file that lints clean. The binary is read
/// BEFORE the registry: a CLI built from a commit older than the floor
/// is a host-configuration refusal (78, where "no boss CLI" already
/// lives) that names the binary, its commit, the floor and the refresh
/// path, and nothing is compared or published.
#[test]
fn a_host_cli_older_than_the_bundle_loader_is_refused_by_name_before_the_registry_is_read() {
    if !ready() {
        return;
    }
    let c = Case::new("stale-cli");
    let (rc, out) = c.run_env(
        &[KIND, "--check"],
        &[
            ("STUB_BUILT_FROM", c.rev1.clone()),
            ("BOSS_PUBLISH_CLI_FLOOR", c.rev2.clone()),
            // The registry is dark too: the CLI refusal must come first,
            // or this would read 75 and send an operator to the SoR.
            ("STUB_REGISTRY_DOWN", "1".into()),
        ],
    );
    assert_eq!(rc, 78, "{out}");
    contains_all(
        &out,
        &[
            "REFUSED",
            &c.bin.join("boss").display().to_string(),
            "built from",
            &c.rev1[..8],
            &c.rev2[..8],
            "boss-gcp-converge",
        ],
        "the stale-CLI refusal names the binary, its commit, the floor and the refresh path",
    );
    assert!(
        !out.contains("does not lint"),
        "a stale binary was blamed on the tree: {out}"
    );
    assert!(c.boss_calls().is_empty(), "boss acted: {out}");
}

/// A binary that cannot say what it was built from, or names a commit
/// this checkout does not hold, is refused the same way — the verb
/// does not guess that an unplaceable binary reads a bundle.
#[test]
fn a_host_cli_of_unknown_or_unplaceable_provenance_is_refused_not_guessed() {
    if !ready() {
        return;
    }
    let c = Case::new("unknown-cli");
    for (built, needle) in [
        ("unknown".to_string(), "cannot say"),
        ("deadbeef".repeat(5), "not in the history"),
    ] {
        let (rc, out) = c.run_env(&[KIND, "--check"], &[("STUB_BUILT_FROM", built.clone())]);
        assert_eq!(rc, 78, "{built}: {out}");
        contains_all(&out, &["REFUSED", needle], "the provenance refusal");
        assert!(c.boss_calls().is_empty(), "{built}: boss acted: {out}");
    }
}

/// The floor the script ships is the commit that taught the CLI to read
/// a bundle: at it `workflow.rs` calls the seed loader, and at its
/// parent it does not. Skips honestly where the checkout has no history
/// to read (a shallow gate clone); the fixture cases above cover the
/// mechanism either way.
#[test]
fn the_shipped_floor_is_the_commit_that_taught_the_cli_to_read_a_bundle() {
    let script = std::fs::read_to_string(repo_root().join(SCRIPT)).unwrap();
    let floor = script
        .lines()
        .find_map(|l| l.strip_prefix("CLI_FLOOR_DEFAULT="))
        .expect("the script names CLI_FLOOR_DEFAULT")
        .trim_matches('"')
        .to_string();
    assert_eq!(floor.len(), 40, "the floor is a full sha: {floor}");
    let show = |rev: &str| {
        Command::new("git")
            .args([
                "show",
                &format!("{rev}:crates/orchestrators/boss-cli/src/workflow.rs"),
            ])
            .current_dir(repo_root())
            .output()
            .expect("git runs")
    };
    let at = show(&floor);
    if !at.status.success() {
        eprintln!("skipping: this checkout does not hold {floor} (shallow?)");
        return;
    }
    assert!(
        String::from_utf8_lossy(&at.stdout).contains("seed_loader::load_workflows"),
        "at the floor the CLI reads a bundle"
    );
    let before = show(&format!("{floor}~1"));
    if before.status.success() {
        assert!(
            !String::from_utf8_lossy(&before.stdout).contains("seed_loader::load_workflows"),
            "the floor's parent already read a bundle — the floor is later than it needs to be"
        );
    }
}

// ---------------------------------------------------------------------------
// THROUGH THE RUNNER, with the real allowlist, as boss-gcp.
// ---------------------------------------------------------------------------

fn shipped_verbs(root: &Path) -> PathBuf {
    let dst = root.join("verbs");
    std::fs::create_dir_all(&dst).unwrap();
    for e in std::fs::read_dir(repo_root().join("infra/ops/verbs")).expect("infra/ops/verbs/") {
        let p = e.unwrap().path();
        if p.extension().is_some_and(|x| x == "json") {
            std::fs::copy(&p, dst.join(p.file_name().unwrap())).unwrap();
        }
    }
    dst
}

/// One open ops-request for boss-gcp carrying the verb and args, run
/// through `ops-runner.sh` against a stubbed system of record: the stub
/// `curl` answers the jobs read with the packet, keeps what it recorded on the step, and
/// serves the registry row the script reads.
fn run_runner(c: &Case, verbs: &Path, args: &str) -> (String, Option<serde_json::Value>) {
    write_exec(
        &c.bin.join("curl"),
        &[
            "#!/bin/sh\n",
            boss_testing::ops_runner_stub::RECORD_STEP_METADATA,
            r#"out=""; code=0; url=""
while [ $# -gt 0 ]; do
  case "$1" in -o) out="$2"; shift ;; -w) code=1 ;; http*) url="$1" ;; esac
  shift
done
case "$url" in
  */passkey) if [ -n "$out" ]; then cp "$STUB_PASSKEY" "$out"; else cat "$STUB_PASSKEY"; fi; [ "$code" = 1 ] && printf '200'; exit 0 ;;
  */api/workflows/*) if [ -n "$out" ]; then cp "$STUB_LIVE" "$out"; else cat "$STUB_LIVE"; fi; [ "$code" = 1 ] && printf '200'; exit 0 ;;
esac
cat "$STUB_JOBS"
"#,
        ]
        .concat(),
    );
    write_file(
        &c.root.join("jobs.json"),
        &format!(
            r#"{{"data":[{{"id":"aaaaaaaa-0000-4000-8000-000000000000","status":"open","metadata":{{"host":"boss-gcp","verb":"publish-workflow","args":{args}}},"steps":[{{"id":"s-execute","spec_slug":"execute","status":"ready","metadata":{{"authority_role":"platform-admin"}}}}]}}]}}"#
        ),
    );
    let step_md = c.root.join("step-metadata.json");
    let _ = std::fs::remove_file(&step_md);
    let out = Command::new("sh")
        .arg(repo_root().join("infra/ops/ops-runner.sh"))
        .env_clear()
        .env(
            "PATH",
            format!(
                "{}:{}",
                c.bin.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("HOST_ID", "boss-gcp")
        .env("BOSS_JOBS_URL", "http://sor.invalid")
        .env("OPS_VERBS_DIR", verbs)
        .env("STUB_JOBS", c.root.join("jobs.json"))
        .env("STUB_STEP_METADATA", &step_md)
        .env("BOSS_PUBLISH_WORKFLOW_REPO", &c.repo)
        .env("STUB_LIVE", &c.live)
        .env("STUB_LIVE_AFTER", &c.live_after)
        .env("STUB_BOSS_LOG", &c.boss_log)
        .env("STUB_PASSKEY", c.root.join("passkey.json"))
        .env("STUB_BUILT_FROM", &c.rev2)
        .env("BOSS_PUBLISH_CLI_FLOOR", &c.rev1)
        .output()
        .expect("ops-runner.sh runs");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let meta = boss_testing::ops_runner_stub::step_metadata_written(&step_md);
    (text, meta)
}

/// The allowlist's own validation: a kind outside the pattern, or a
/// mode outside the two literals, never reaches the script, and the
/// refusal names the param on the step.
#[test]
fn the_allowlist_refuses_a_malformed_kind_or_a_foreign_mode() {
    if !ready() {
        return;
    }
    let c = Case::new("runner-refuses");
    let verbs = shipped_verbs(&c.root);
    for (args, needle) in [
        ("[]", "missing required arg kind"),
        (r#"["Maintenance Widget"]"#, "does not match"),
        (
            r#"["maintenance-widget","--now"]"#,
            "is not one of --check, --force-tree",
        ),
    ] {
        let (text, meta) = run_runner(&c, &verbs, args);
        let meta = meta.unwrap_or_else(|| panic!("no step completed for {args}: {text}"));
        assert_eq!(meta["disposition"], "refused", "{args}: {meta}");
        let reason = meta["reason"].as_str().unwrap_or_default();
        assert!(
            reason.contains(needle),
            "{args}: `{needle}` not in `{reason}`"
        );
        assert!(
            c.boss_calls().is_empty(),
            "{args} reached the script: {text}"
        );
    }
}

/// `--check` through the runner is ANSWERED (the script ran, the verdict
/// and exit code ride the step); a bare publish through the runner
/// runs the real sequence against the stubs and reports the movement.
#[test]
fn through_the_runner_check_is_answered_and_a_publish_reports_its_movement() {
    if !ready() {
        return;
    }
    let c = Case::new("runner-answers");
    let verbs = shipped_verbs(&c.root);
    let (text, meta) = run_runner(&c, &verbs, r#"["maintenance-widget","--check"]"#);
    let meta = meta.unwrap_or_else(|| panic!("no step completed: {text}"));
    assert_eq!(meta["disposition"], "answered", "{meta}");
    assert_eq!(meta["exit_code"], "0", "{meta}");
    let out = meta["output"].as_str().unwrap_or_default();
    contains_all(out, &["would publish"], "the --check answer");
    assert!(
        c.publishes().is_empty(),
        "--check published through the runner"
    );

    let (text, meta) = run_runner(&c, &verbs, r#"["maintenance-widget"]"#);
    let meta = meta.unwrap_or_else(|| panic!("no step completed: {text}"));
    assert_eq!(meta["disposition"], "answered", "{meta}");
    assert_eq!(meta["exit_code"], "0", "{meta}");
    let out = meta["output"].as_str().unwrap_or_default();
    contains_all(out, &["v1 -> v2", "confirmed"], "the publish answer");
    assert_eq!(c.publishes().len(), 1, "{:?}", c.boss_calls());
}

/// The verb file itself: MUTATING, boss-gcp only, the script this test
/// runs, a kind pattern that refuses whitespace and a leading dash, the
/// two literal modes optional, and a timeout above the runner's default
/// (a history walk plus two `boss` runs against the registry).
#[test]
fn the_verb_file_has_the_reviewed_shape() {
    let v: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(repo_root().join("infra/ops/verbs/publish-workflow.json"))
            .expect("infra/ops/verbs/publish-workflow.json"),
    )
    .expect("the verb file is JSON");
    let about = v["about"].as_str().unwrap_or_default();
    contains_all(
        about,
        &["MUTATING", "David", "--check", "--force-tree"],
        "the verb's about",
    );
    assert!(
        about.to_lowercase().contains("never said"),
        "the about names the load-bearing refusal"
    );
    assert_eq!(v["hosts"], serde_json::json!(["boss-gcp"]));
    assert_eq!(v["argv"][0], SCRIPT);
    assert_eq!(v["argv"], serde_json::json!([SCRIPT, "{1}", "{2}"]));
    let params = v["params"].as_array().expect("params");
    assert_eq!(params[0]["name"], "kind");
    let pat = params[0]["pattern"].as_str().unwrap().to_string();
    let matches = |s: &str| {
        Command::new("sh")
            .args([
                "-c",
                r#"printf '%s' "$2" | grep -Eqx -- "$1""#,
                "sh",
                &pat,
                s,
            ])
            .status()
            .is_ok_and(|st| st.success())
    };
    for ok in ["ship-a-change", "maintenance-sweep", "pr-train"] {
        assert!(matches(ok), "the kind pattern refuses {ok}");
    }
    for bad in ["-x", "a b", "Ship", "a", "kind/x"] {
        assert!(!matches(bad), "the kind pattern admits {bad:?}");
    }
    assert_eq!(params[1]["name"], "mode");
    assert_eq!(
        params[1]["one_of"],
        serde_json::json!(["--check", "--force-tree"])
    );
    assert_eq!(params[1]["optional"], true);
    assert!(v["timeout"].as_u64().unwrap_or(0) >= 120);
    // WHO MAY SIGN A HELD PUBLISH (design b1f319bc): a named list read by
    // the script, never a role — and not `requires_approval`: the
    // passkey is on the publish-a-protocol packet, not on this request,
    // so a request that names none still runs every non-held kind.
    assert_eq!(v["approvers"], serde_json::json!(["emp-david"]));
    assert!(v.get("requires_approval").is_none(), "{v}");
}
