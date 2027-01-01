//! `infra/forge/read-publish-checks.sh` is RUN, not read — against the
//! public GitHub API's own answers for PR #239, copied into
//! `tests/fixtures/github/` on 2026-09-19, with every outside party a
//! stub (a `curl` that serves those files and records every write) and
//! never the network.
//!
//! THE GAP (backlog 321f1409). A mirror publish PR's CodeQL result never
//! returned to the system of record: PR #238 was merged over 64 unread
//! alerts (18 critical) on 2026-09-12 and #239 stalled on 109 (10
//! critical) a week later, and nothing inside BOSS had read either —
//! the check runs after the publish packet's sign-off, on a surface only
//! David sees, at merge time. Measured from the pod over the public API:
//! of the 100 annotations GitHub exposes for #239, 81 are
//! cleartext-logging on a name heuristic (account_id / employee_id /
//! uid in a log line), 9 hard-coded-cryptographic-value on `#[cfg(test)]`
//! constants, and the rest of the same kind — zero real findings. A
//! check nobody reads is a check that is not running (CLAUDE.md
//! §Diagnosis); this verb is the reader, and these cases pin what it
//! reads:
//!
//!   * with every check-run completed, the reading lands on the publish
//!     packet's metadata as `code_scanning` — one entry per check with
//!     its conclusion, and for the code-scanning check the annotation
//!     counts by rule and by file, every number equal to the fixture's
//!     — and the `read-checks` step is completed with `conclusion` and
//!     `alerts`; the LAST line is the answer line the dispatcher rule's
//!     `verdict_pattern` reads (one fact, two files, CLAUDE.md §9a);
//!   * the verb takes ONE reading and never waits (backlog b81ff4ca): a
//!     code-scanning check still running, or a head with no check-runs
//!     yet, is NOT YET at once — the partial reading on the packet, the
//!     step open, exit 75 — and `reread-publish-pr-every-15-minutes`
//!     finishes the wait. On 2026-09-28 one in-verb wait held the forge's
//!     serial ops-runner 786 s while eight requests queued behind it;
//!   * a non-scanning check still running — the mirror's full gate — is
//!     NOT YET the same way (backlog c6cb678b), and past the ceiling the
//!     step completes `unfinished`, naming it;
//!   * the step's `conclusion` is the verdict over EVERY check: a
//!     failing gate over a clean scan reads `failure` and is named in
//!     `failing`, so the judge step reads it (PR #243 closed clean with
//!     its Gate red);
//!   * a publish packet whose `open-pr` step recorded no head sha is a
//!     refusal naming the step, not a read of nothing;
//!   * every run names the packet it read on its OWN request as
//!     `for_publish`, before any refusal (backlog fd808d90), so a
//!     clock-spawned re-read's refusal reaches the step the answer
//!     rule follows that edge to;
//!   * `--check` asks only for the tools and the addresses, no network.

use boss_testing::{
    dispatcher_rules_dir, repo_root, scratch_dir, with_default_signals, write_exec, write_file,
};
use std::path::{Path, PathBuf};
use std::process::Command;

const SCRIPT: &str = "infra/forge/read-publish-checks.sh";
const RULE: &str = "complete-publish-read-checks-on-read-publish-checks-answered";
const JOB: &str = "00000000-0000-0000-0000-0000000000aa";
const STEP: &str = "00000000-0000-0000-0000-0000000000cc";
/// PR #239's head, as `open-pr` recorded it (`snapshot_commit`).
const HEAD: &str = "12d4a68279752c2c451b147ec8e21c248c8681a3";
const PR_URL: &str = "https://github.com/algedonic-dev/boss/pull/239";
/// When #239 opened — the server's stamp on the `open-pr` step, and the
/// zero the ceiling on a still-running check counts from.
const PR_OPENED_AT: &str = "2026-09-19T08:22:25Z";
/// A ceiling no case reaches (#239 opened in 2026-09), for the cases
/// that measure "not yet" rather than the ceiling.
const NO_CEILING: (&str, &str) = ("BOSS_CHECKS_CEILING_SECONDS", "9999999999");
/// The CodeQL check-run's id in the fixture — the annotations URL
/// GitHub hands back is keyed on it.
const CODEQL_RUN: &str = "105867839495";

fn fixture(name: &str) -> PathBuf {
    repo_root()
        .join("crates/core/boss-testing/tests/fixtures/github")
        .join(name)
}

fn fixture_json(name: &str) -> serde_json::Value {
    let path = fixture(name);
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap())
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The rule's `verdict_pattern`, off its file — the regex the handler
/// reads the answer line with (the tag_release_sh idiom).
fn rule_pattern() -> regex::Regex {
    let path = dispatcher_rules_dir().join(format!("{RULE}.toml"));
    let doc: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let args = &doc["rule"][0]["do"][0]["args"];
    let src = args["verdict_pattern"].as_str().expect("verdict_pattern");
    let inner = src
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or_else(|| panic!("verdict_pattern is not an expr string literal: {src}"));
    regex::Regex::new(inner).unwrap_or_else(|e| panic!("{RULE}'s verdict_pattern: {e}"))
}

/// One offline run. The jobs API and GitHub are one `curl` stub: a GET
/// is answered from `routes` (URL substring -> file, first match), a
/// PUT/PATCH is recorded to `writes` with its body and answered 200.
struct Run {
    root: PathBuf,
    routes: PathBuf,
    writes: PathBuf,
    log: PathBuf,
}

impl Run {
    fn new(case: &str, open_pr_metadata: serde_json::Value) -> Run {
        let root = scratch_dir(&format!("read-publish-checks-{case}"));
        let routes = root.join("routes");
        let writes = root.join("writes");
        let log = root.join("curl.log");
        write_file(&routes, "");
        write_file(&writes, "");

        // One open publish-to-github packet: open-pr completed with what
        // the publish verb records, read-checks ready.
        let jobs = root.join("jobs.json");
        write_file(
            &jobs,
            &serde_json::json!({"total": 1, "data": [{
                "id": JOB, "title": "publish to github", "status": "open",
                "metadata": {"target": "origin/main"},
                "steps": [
                    {"id": "00000000-0000-0000-0000-0000000000bb", "spec_slug": "open-pr",
                     "status": "completed", "completed_at": PR_OPENED_AT,
                     "metadata": open_pr_metadata},
                    {"id": STEP, "spec_slug": "read-checks", "status": "ready",
                     "metadata": {"ops_verb": "read-publish-checks"}}
                ]
            }]})
            .to_string(),
        );

        let stubs = root.join("stubs");
        std::fs::create_dir_all(&stubs).unwrap();
        write_exec(
            &stubs.join("curl"),
            &format!(
                r#"#!/bin/sh
echo "$*" >> '{log}'
url=""; data=""; method=GET; hdr=""; out=""; wfmt=""; prev=""
for a in "$@"; do
    case "$prev" in --data-binary) data="$a" ;; -X) method="$a" ;; -D) hdr="$a" ;; -o) out="$a" ;; -w) wfmt="$a" ;; esac
    case "$a" in http://*|https://*) url="$a" ;; esac
    prev="$a"
done
# A `-D <file>` gets the case's answer headers, when it wrote any (the
# anonymous rate limit GitHub states on every answer, backlog 1b32c950).
if [ -n "$hdr" ] && [ -f '{headers}' ]; then cp '{headers}' "$hdr"; fi
# Every request, with whether a `-H @file` it was handed holds the
# machine token's header (backlog 44b2087e).
tok=no; prev=""
for a in "$@"; do
    if [ "$prev" = -H ]; then
        case "$a" in @*) if grep -q '^x-boss-machine-token: ' "${{a#@}}" 2>/dev/null; then tok=yes; fi ;; esac
    fi
    prev="$a"
done
# And whether a `-H @file` holds a GitHub credential (backlog b7a74610):
# the line it carried is kept, so a case can say WHICH token went out.
auth=no; prev=""
for a in "$@"; do
    if [ "$prev" = -H ]; then
        case "$a" in @*) if grep -q '^Authorization: ' "${{a#@}}" 2>/dev/null; then
            auth=yes; grep '^Authorization: ' "${{a#@}}" >> '{log}.auth'
        fi ;; esac
    fi
    prev="$a"
done
printf '%s %s auth=%s token=%s\n' "$method" "$url" "$auth" "$tok" >> '{log}.calls'
if [ "$method" != GET ]; then
    # A write the case refuses ONCE (review 75bb4029 B1): `refuse.once`
    # holds the answer's status on its first line and its body after. It
    # refuses only a body carrying failing_annotations, is not recorded
    # as a write (the call log above still has it), and is removed, so
    # the next write lands. A `-w` caller is told the status and `-o`
    # gets the body; a caller without `-w` gets what `curl -f` gives on
    # a 4xx, exit 22 and the status in its words.
    refused=no
    if [ -f '{refuse}' ]; then
        case "$data" in @*) if grep -q failing_annotations "${{data#@}}"; then refused=yes; fi ;; esac
    fi
    if [ "$refused" = yes ]; then
        code=$(head -n 1 '{refuse}')
        if [ -n "$out" ]; then tail -n +2 '{refuse}' > "$out"; fi
        rm -f '{refuse}'
        if [ -z "$wfmt" ]; then
            echo "curl: (22) The requested URL returned error: $code" >&2
            exit 22
        fi
        printf '%s' "$code"
        exit 0
    fi
    printf '%s %s\n' "$method" "$url" >> '{writes}'
    case "$data" in @*) cat "${{data#@}}" >> '{writes}'; echo >> '{writes}' ;; esac
    if [ -n "$wfmt" ]; then printf '200'; fi
    exit 0
fi
# First route whose file still exists wins; a `*.once.json` file is
# served once and removed, so the next read falls through to the route
# behind it (a check list that fills in between two reads). A route may
# name the answer's status (200 when it does not): a `-w` caller is told
# it and `-o` gets the body; a caller without `-w` gets what `curl -f`
# gives on a 4xx, exit 22 and the status in its words.
while IFS='	' read -r needle file status; do
    [ -f "$file" ] || continue
    case "$url" in *"$needle"*)
        status="${{status:-200}}"
        if [ -n "$out" ]; then cat "$file" > "$out"; elif [ -n "$wfmt" ] || [ "$status" -lt 400 ]; then cat "$file"; fi
        case "$file" in *.once.json) rm -f "$file" ;; esac
        if [ -n "$wfmt" ]; then printf '%s' "$status"; exit 0; fi
        if [ "$status" -ge 400 ]; then
            echo "curl: (22) The requested URL returned error: $status" >&2
            exit 22
        fi
        exit 0 ;;
    esac
done < '{routes}'
if [ -n "$wfmt" ]; then
    if [ -n "$out" ]; then : > "$out"; fi
    printf '404'
    exit 0
fi
echo "curl: (22) The requested URL returned error: 404 for $url" >&2
exit 22
"#,
                log = log.display(),
                writes = writes.display(),
                routes = routes.display(),
                headers = root.join("headers").display(),
                refuse = root.join("refuse.once").display(),
            ),
        );
        // The broker's Secret, for the REAL render (backlog b7a74610): the
        // verb runs infra/forge/credential-render.sh against the tree's own
        // rule, through the one stub kubectl boss-testing keeps. No case
        // places a Secret unless it says so, so a failing check's log is
        // not read by default — and the reading says why.
        write_exec(
            &root.join("kubectl"),
            boss_testing::kubectl_secret_stub::SECRET_KUBECTL,
        );
        std::fs::create_dir_all(root.join("secrets")).unwrap();
        let run = Run {
            root,
            routes,
            writes,
            log,
        };
        run.route("jobs.invalid/api/jobs?kind=publish-to-github", &jobs);
        run
    }

    /// The broker's Secret as it stands: the object exists and holds each
    /// key given (`&[]` is the Secret the converge created empty).
    fn checks_secret(&self, entries: &[(&str, &str)]) {
        let dir = self.root.join("secrets/boss/github-app-algedonic-dev");
        std::fs::create_dir_all(&dir).unwrap();
        for (k, v) in entries {
            std::fs::write(dir.join(k), v).unwrap();
        }
    }

    /// The host's slot the verb renders the checks token into.
    fn checks_slot(&self) -> PathBuf {
        self.root.join("github-app/algedonic-dev-checks.token")
    }

    /// A GET whose URL contains `needle` answers `status` with `file`.
    fn route_status(&self, needle: &str, file: &Path, status: u16) {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.routes)
            .unwrap();
        writeln!(f, "{needle}\t{}\t{status}", file.display()).unwrap();
    }

    /// Every GitHub credential line a request carried, in order.
    fn auth_lines(&self) -> Vec<String> {
        std::fs::read_to_string(format!("{}.auth", self.log.display()))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// The `failing_logs` the verb PATCHed onto the packet beside the
    /// reading, in the same body (backlog b7a74610).
    fn failing_logs(&self) -> serde_json::Value {
        let writes = self.writes();
        let body = writes
            .lines()
            .skip_while(|l| {
                !l.starts_with(&format!(
                    "PATCH http://jobs.invalid/api/jobs/{JOB}/metadata"
                ))
            })
            .nth(1)
            .unwrap_or_else(|| panic!("no metadata PATCH on the packet; writes:\n{writes}"));
        let v: serde_json::Value = serde_json::from_str(body).unwrap();
        v["failing_logs"].clone()
    }

    /// A GET whose URL contains `needle` answers with `file`.
    fn route(&self, needle: &str, file: &Path) {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.routes)
            .unwrap();
        writeln!(f, "{needle}\t{}", file.display()).unwrap();
    }

    /// GitHub's answers for #239, complete: three check-runs, all done,
    /// and one page of a hundred annotations followed by an empty one.
    fn route_pr239_complete(&self) {
        self.route(
            &format!("/commits/{HEAD}/check-runs"),
            &fixture("check-runs-pr239.json"),
        );
        self.route(
            &format!("/check-runs/{CODEQL_RUN}/annotations?per_page=100&page=1"),
            &fixture("codeql-annotations-pr239.json"),
        );
        let empty = self.root.join("empty.json");
        write_file(&empty, "[]");
        self.route(
            &format!("/check-runs/{CODEQL_RUN}/annotations?per_page=100&page=2"),
            &empty,
        );
    }

    fn go(&self, args: &[&str], extra: &[(&str, &str)]) -> (i32, String) {
        use std::os::unix::fs::MetadataExt;
        let outer = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
        // The slot's owner is checked as root's on the forge; here it is
        // whoever runs the suite, which is who the render writes it as.
        let uid = std::fs::metadata(&self.root).unwrap().uid().to_string();
        // Started with every signal at its default (backlog 5f6a2cde): the
        // review's leg S TERMs the verb mid-read, and a runner that hands
        // its tests an ignored TERM would otherwise decide what it reads.
        let mut cmd = with_default_signals("bash");
        cmd.arg(repo_root().join(SCRIPT))
            .args(args)
            .env_clear()
            .env(
                "PATH",
                format!("{}:{outer}", self.root.join("stubs").display()),
            )
            .env("BOSS_JOBS_URL", "http://jobs.invalid")
            .env("BOSS_GITHUB_API", "https://api.github.invalid")
            // No poll or deadline knob: the verb takes one reading and
            // never waits (backlog b81ff4ca), so a case that has it
            // wait would hang here rather than pass.
            .env("BOSS_MIRROR_SLUG", "fixture-upstream/mirror")
            .env("BOSS_RENDER_KUBECTL", self.root.join("kubectl"))
            .env("STUB_SECRETS", self.root.join("secrets"))
            .env("BOSS_CHECKS_TOKEN_FILE", self.checks_slot())
            .env("BOSS_CHECKS_TOKEN_OWNER_UID", &uid);
        for (k, v) in extra {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("the verb runs");
        let mut text = String::from_utf8_lossy(&out.stdout).to_string();
        text.push_str(&String::from_utf8_lossy(&out.stderr));
        (out.status.code().unwrap_or(-1), text)
    }

    fn request(&self, opened_at: &str, linked: Option<&str>) {
        let request = self.root.join("request.json");
        write_file(
            &request,
            &serde_json::json!({
                "id": REQUEST, "kind": "ops-request", "opened_at": opened_at,
                "metadata": {"verb": "read-publish-checks", "for_publish": linked}
            })
            .to_string(),
        );
        self.route(&format!("/api/jobs/{REQUEST}"), &request);
    }

    fn writes(&self) -> String {
        std::fs::read_to_string(&self.writes).unwrap_or_default()
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    /// Every request the stub received, one line each: `<method> <url>
    /// auth=<yes|no> token=<yes|no>` — `token=yes` when a header file it
    /// was handed holds the machine token's header, `auth=yes` when one
    /// holds a GitHub `Authorization` line (backlog b7a74610).
    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(format!("{}.calls", self.log.display()))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// The `code_scanning` reading the verb PATCHed onto the packet.
    fn reading(&self) -> serde_json::Value {
        let writes = self.writes();
        let body = writes
            .lines()
            .skip_while(|l| {
                !l.starts_with(&format!(
                    "PATCH http://jobs.invalid/api/jobs/{JOB}/metadata"
                ))
            })
            .nth(1)
            .unwrap_or_else(|| panic!("no metadata PATCH on the packet; writes:\n{writes}"));
        let v: serde_json::Value = serde_json::from_str(body).unwrap();
        v["code_scanning"].clone()
    }

    /// The `failing_annotations` the verb PATCHed onto the packet beside
    /// that reading, in the same body (backlog 1b32c950).
    fn failing_annotations(&self) -> serde_json::Value {
        let writes = self.writes();
        let body = writes
            .lines()
            .skip_while(|l| {
                !l.starts_with(&format!(
                    "PATCH http://jobs.invalid/api/jobs/{JOB}/metadata"
                ))
            })
            .nth(1)
            .unwrap_or_else(|| panic!("no metadata PATCH on the packet; writes:\n{writes}"));
        let v: serde_json::Value = serde_json::from_str(body).unwrap();
        v["failing_annotations"].clone()
    }

    /// The read-checks step's completion, as the two writes that make
    /// it (backlog e39a9d2a, Stage 2): the verb's keys through the step
    /// merge door, then a PUT carrying the status alone. Answered as
    /// `{status, metadata}` — the PUT's status and the merged keys — and
    /// it FAILS if the PUT carries a metadata body or the merge does not
    /// precede it: the step PUT's end state refuses any metadata body.
    fn step_put(&self) -> serde_json::Value {
        let writes = self.writes();
        let body_after = |head: &str| -> Option<(usize, serde_json::Value)> {
            let lines: Vec<&str> = writes.lines().collect();
            let at = lines.iter().position(|l| *l == head)?;
            Some((at, serde_json::from_str(lines.get(at + 1)?).unwrap()))
        };
        let (put_at, put) = body_after(&format!(
            "PUT http://jobs.invalid/api/jobs/{JOB}/steps/{STEP}"
        ))
        .unwrap_or_else(|| panic!("no PUT on the read-checks step; writes:\n{writes}"));
        assert_eq!(
            put,
            serde_json::json!({"status": "completed"}),
            "the step PUT carries the status alone, never a metadata body; writes:\n{writes}"
        );
        let (merge_at, merged) = body_after(&format!(
            "PATCH http://jobs.invalid/api/jobs/{JOB}/steps/{STEP}/metadata"
        ))
        .unwrap_or_else(|| {
            panic!("no merge-door PATCH on the read-checks step; writes:\n{writes}")
        });
        assert!(
            merge_at < put_at,
            "the keys land before the status flips (required-at-done is judged at the flip):\n{writes}"
        );
        serde_json::json!({"status": put["status"], "metadata": merged})
    }
}

fn open_pr_done() -> serde_json::Value {
    serde_json::json!({
        "ops_verb": "read-publish-checks",
        "pr_url": PR_URL, "snapshot_commit": HEAD,
        "head": "dauld:publish/2026-09-19", "published_by": "publish-github-pr"
    })
}

#[test]
fn a_completed_prs_checks_and_alerts_are_read_onto_the_packet_and_the_step_completed() {
    let run = Run::new("complete", open_pr_done());
    run.route_pr239_complete();
    let (code, text) = run.go(&[], &[]);
    assert_eq!(code, 0, "{text}");

    // The reading on the packet: every check with its conclusion.
    let reading = run.reading();
    assert_eq!(reading["head"], HEAD);
    assert_eq!(reading["pr_url"], PR_URL);
    assert_eq!(reading["complete"], true);
    let checks = reading["checks"].as_array().expect("checks is a list");
    let mut names: Vec<(&str, &str)> = checks
        .iter()
        .map(|c| {
            (
                c["name"].as_str().unwrap(),
                c["conclusion"].as_str().unwrap(),
            )
        })
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        vec![
            ("Analyze (javascript-typescript)", "success"),
            ("Analyze (rust)", "success"),
            ("CodeQL", "failure"),
        ]
    );

    // The code-scanning half: the counts the packet was filed with,
    // read from the fixture and never typed.
    let alerts = &reading["alerts"];
    assert_eq!(alerts["check"], "CodeQL");
    assert_eq!(alerts["conclusion"], "failure");
    assert_eq!(
        alerts["title"],
        "109 new alerts including 10 critical severity security vulnerabilities"
    );
    assert_eq!(
        alerts["declared"], 100,
        "annotations_count on the check-run"
    );
    assert_eq!(
        alerts["read"], 100,
        "every annotation the API exposes was read"
    );
    assert_eq!(
        alerts["caveat"], true,
        "the check's own footnote — a snapshot this large reads as all-new code — is on the record"
    );
    let by_rule: Vec<(String, u64)> = alerts["by_rule"]
        .as_array()
        .expect("by_rule is a list")
        .iter()
        .map(|r| {
            (
                r["rule"].as_str().unwrap().to_string(),
                r["count"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        by_rule,
        vec![
            ("Cleartext logging of sensitive information".to_string(), 81),
            ("Hard-coded cryptographic value".to_string(), 9),
            (
                "Cleartext transmission of sensitive information".to_string(),
                4
            ),
            ("Uncontrolled allocation size".to_string(), 2),
            ("Uncontrolled data used in path expression".to_string(), 2),
            ("Incomplete multi-character sanitization".to_string(), 1),
            ("Server-side request forgery".to_string(), 1),
        ],
        "counts by rule, largest first, ties by name"
    );
    let by_file = alerts["by_file"].as_array().expect("by_file is a list");
    assert_eq!(by_file.len(), 50, "50 distinct files in the fixture");
    assert_eq!(
        by_file[0]["path"],
        "crates/core/boss-gateway/src/passkey.rs"
    );
    assert_eq!(by_file[0]["count"], 8);
    assert_eq!(alerts["by_level"]["failure"], 100);

    // The step: completed, with the two fields the protocol requires
    // and the evidence key.
    let put = run.step_put();
    assert_eq!(put["status"], "completed");
    assert_eq!(put["metadata"]["conclusion"], "failure");
    assert_eq!(put["metadata"]["alerts"], "100");
    assert_eq!(put["metadata"]["rules"], "7");
    assert_eq!(put["metadata"]["read_by"], "read-publish-checks");
    assert!(
        put["metadata"].get("ops_verb").is_none(),
        "only the verb's own keys ride the merge door — the server keeps the \
         step's stored ones, so none is read and sent back: {put}"
    );
    // What failed, by name, on the step and on the reading (c6cb678b).
    assert_eq!(put["metadata"]["failing"], "CodeQL: failure");
    assert_eq!(put["metadata"]["still_running"], "");
    assert_eq!(reading["conclusion"], "failure");
    assert_eq!(
        reading["failing"],
        serde_json::json!([{"name": "CodeQL", "conclusion": "failure"}])
    );

    // The answer line is LAST and the rule reads it.
    let last = text.lines().last().unwrap_or("");
    assert!(
        last.starts_with("read-publish-checks: read failure — 100 alerts in 7 rules over 50 files"),
        "the last line is the answer line: {last}"
    );
    let caps = rule_pattern().captures(last).unwrap_or_else(|| {
        panic!("{RULE}'s verdict_pattern does not read the answer line: {last}")
    });
    assert_eq!(&caps["conclusion"], "failure");
    assert_eq!(&caps["alerts"], "100");
    assert_eq!(&caps["rules"], "7");
    assert!(
        rule_pattern()
            .captures("read-publish-checks: FAILED — 3 check-runs on 12d4a682, 1 still running after 1500s: Analyze (rust)")
            .is_none(),
        "the failure shape shares the prefix and must not read as an answer"
    );
    // Both writes went to the publish packet, in that order: the reading
    // before the step, so a step that reads done always has one.
    let writes = run.writes();
    let patch_at = writes.find("PATCH ").expect("a PATCH");
    let put_at = writes.find("PUT ").expect("a PUT");
    assert!(
        patch_at < put_at,
        "the reading lands before the step completes:\n{writes}"
    );
}

/// How many times a run asked GitHub for the head's check-runs.
/// EVERY REQUEST TO THE SYSTEM OF RECORD CARRIES THE MACHINE TOKEN, AND
/// NONE TO GITHUB DOES (backlog 44b2087e, 2026-10-07). The verb called
/// the reader and handed curl its file on six requests; the seventh, the
/// read of the open publish packet, went out with `x-boss-user` alone,
/// and the shared pr-state pass's first read did the same. Measured
/// live: 6 tokenless `GET /api/jobs` from this verb between 17:30Z and
/// 18:00Z, every 15 minutes while a publish PR stands open — callers the
/// jobs gate would refuse under `enforce`. Read here from what the stub
/// RECEIVED, request by request: a complete reading sends reads, a
/// packet PATCH, a step merge and a step PUT to the system of record,
/// and check-run and annotation reads to GitHub.
///
/// The token is presented, never required: with no token on the host
/// the same run sends the same requests, exits the same, and none
/// carries a header.
#[test]
fn every_request_to_the_record_carries_the_machine_token_and_none_to_github() {
    let token = "stub-machine-token-44b2087e";
    let go = |case: &str, with_token: bool| -> (i32, Vec<String>) {
        let run = Run::new(case, open_pr_done());
        run.route_pr239_complete();
        let mount = run.root.join("machine-token");
        std::fs::create_dir_all(&mount).unwrap();
        if with_token {
            write_file(&mount.join("current"), &format!("{token}\n"));
        }
        let mount = mount.display().to_string();
        let no_env = run.root.join("no-sor.env").display().to_string();
        let (code, text) = run.go(
            &[],
            &[
                ("BOSS_MACHINE_TOKEN_DIR", mount.as_str()),
                ("BOSS_MACHINE_TOKEN_HOSTS", "jobs.invalid"),
                ("BOSS_SOR_ENV", no_env.as_str()),
            ],
        );
        assert_eq!(code, 0, "{text}");
        assert!(
            !text.contains(token),
            "the token is in the verb's output: {text}"
        );
        assert!(
            !run.log().contains(token),
            "the token is in curl's argv:\n{}",
            run.log()
        );
        (code, run.calls())
    };

    let (_, calls) = go("token-every-request", true);
    let to_record: Vec<&String> = calls
        .iter()
        .filter(|l| l.contains("://jobs.invalid/"))
        .collect();
    let to_github: Vec<&String> = calls
        .iter()
        .filter(|l| l.contains("://api.github.invalid/"))
        .collect();
    assert_eq!(
        to_record.len() + to_github.len(),
        calls.len(),
        "a request went somewhere this case does not know:\n{}",
        calls.join("\n")
    );
    assert!(
        to_record
            .iter()
            .any(|l| l.starts_with("GET ") && l.contains("status=open&limit=20&full=true")),
        "the stub never received the open-packet read:\n{}",
        calls.join("\n")
    );
    assert!(
        to_record.iter().filter(|l| l.starts_with("GET ")).count() >= 2
            && to_record.iter().any(|l| l.starts_with("PATCH "))
            && to_record.iter().any(|l| l.starts_with("PUT ")),
        "a complete reading reads twice and writes; this run did less:\n{}",
        calls.join("\n")
    );
    let bare: Vec<&&String> = to_record
        .iter()
        .filter(|l| !l.ends_with(" token=yes"))
        .collect();
    assert!(
        bare.is_empty(),
        "these requests reached the system of record without the machine token while the host \
         holds one:\n{}\nall requests:\n{}",
        bare.iter()
            .map(|l| format!("  {l}"))
            .collect::<Vec<_>>()
            .join("\n"),
        calls.join("\n")
    );
    assert!(
        !to_github.is_empty(),
        "no request reached GitHub:\n{}",
        calls.join("\n")
    );
    assert!(
        to_github.iter().all(|l| l.ends_with(" token=no")),
        "the estate machine token left the estate, to GitHub:\n{}",
        calls.join("\n")
    );

    let (_, without) = go("token-every-request-absent", false);
    let strip = |v: &[String]| -> Vec<String> {
        v.iter()
            .map(|l| l.rsplit_once(" token=").unwrap().0.to_string())
            .collect()
    };
    assert_eq!(
        strip(&without),
        strip(&calls),
        "a host with no token sends exactly the same requests"
    );
    assert!(
        without.iter().all(|l| l.ends_with(" token=no")),
        "no token on the host, and a request carried a header anyway:\n{}",
        without.join("\n")
    );
}

fn check_run_reads(run: &Run) -> usize {
    run.log()
        .matches(&format!("/commits/{HEAD}/check-runs"))
        .count()
}

/// A code-scanning check still running is not a reading — and it is not
/// a reason to hold the forge's runner either (backlog b81ff4ca). Until
/// 2026-09-28 the verb POLLED here, every 60 s up to 1500 s, inside the
/// serial ops-runner: read-publish-checks 444d0f22 ran 786 s waiting on
/// Analyze (rust), then exited 75 on the mirror's Gate anyway, while
/// eight requests queued behind it (depth 8, oldest wait 748 s) and
/// ops.queue.alarm 2163a4c5 fired. The fifteen-minute re-read already
/// finishes every other wait, so this one is finished the same way: ONE
/// reading, the partial reading on the packet (`complete: false`, the
/// check named), the step left open, `not yet` and exit 75 at once.
#[test]
fn a_scanning_check_still_running_is_not_yet_at_once_from_one_reading() {
    let run = Run::new("running", open_pr_done());
    let mut checks = fixture_json("check-runs-pr239.json");
    // Analyze (rust) is the slow one: 13 minutes on both #238 and #239.
    let rust = checks["check_runs"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|c| c["name"] == "Analyze (rust)")
        .expect("the fixture has Analyze (rust)");
    rust["status"] = serde_json::json!("in_progress");
    rust["conclusion"] = serde_json::Value::Null;
    rust["completed_at"] = serde_json::Value::Null;
    let running = run.root.join("check-runs-running.json");
    write_file(&running, &checks.to_string());
    run.route(&format!("/commits/{HEAD}/check-runs"), &running);

    let (code, text) = run.go(&[], &[NO_CEILING]);
    assert_eq!(code, 75, "a scan still running is not yet:\n{text}");
    assert_eq!(
        check_run_reads(&run),
        1,
        "ONE reading — the verb does not wait on the scan inside the runner:\n{}",
        run.log()
    );
    let last = text.lines().last().unwrap_or("");
    assert!(
        last.starts_with("read-publish-checks: not yet: ") && last.contains("Analyze (rust)"),
        "the not-yet line names the check still in flight: {last}"
    );
    assert!(
        last.contains("reread-publish-pr-every-15-minutes"),
        "the not-yet line names what reads it again: {last}"
    );
    assert!(
        rule_pattern().captures(last).is_none(),
        "a not-yet line is never read as an answer: {last}"
    );
    // What it saw is on the record, marked partial; the step is not done.
    let reading = run.reading();
    assert_eq!(reading["complete"], false);
    assert_eq!(reading["checks"].as_array().unwrap().len(), 3);
    assert_eq!(
        reading["still_running"],
        serde_json::json!(["Analyze (rust)"]),
        "the reading names what was still running when it was read"
    );
    assert!(
        !run.writes().contains("PUT "),
        "a partial reading completes nothing:\n{}",
        run.writes()
    );
}

/// Before the first check-run is registered, the commit's list is empty
/// — GitHub answers `total_count: 0`, which is "not yet", never "no
/// checks". That run answers not-yet from its one reading, and the NEXT
/// run — the fifteen-minute re-read — reads the full set once it lands.
#[test]
fn an_empty_check_list_is_not_yet_and_the_next_run_reads_it() {
    let run = Run::new("empty-then-complete", open_pr_done());
    // Served once, then gone: the second run falls through to #239's
    // complete listing routed behind it.
    let empty = run.root.join("no-check-runs.once.json");
    write_file(&empty, r#"{"total_count": 0, "check_runs": []}"#);
    run.route(&format!("/commits/{HEAD}/check-runs"), &empty);
    run.route_pr239_complete();

    let (code, text) = run.go(&[], &[]);
    assert_eq!(code, 75, "an empty list is not yet:\n{text}");
    assert_eq!(check_run_reads(&run), 1, "one reading:\n{}", run.log());
    let last = text.lines().last().unwrap_or("");
    assert!(
        last.starts_with("read-publish-checks: not yet: ") && last.contains("no check-runs"),
        "the not-yet line says nothing has registered: {last}"
    );
    assert!(
        !run.writes().contains("PUT "),
        "nothing read completes nothing:\n{}",
        run.writes()
    );

    let (code, text) = run.go(&[], &[]);
    assert_eq!(code, 0, "the re-read finds the full set:\n{text}");
    assert_eq!(
        check_run_reads(&run),
        2,
        "one reading per run, and no more:\n{}",
        run.log()
    );
    let last = text.lines().last().unwrap_or("");
    assert!(
        rule_pattern().captures(last).is_some(),
        "the re-read's answer line is read: {last}"
    );
}

/// The mirror's own CI check, as `.github/workflows/ci.yml` names its
/// job (car 5ede7044) — a full `infra/gate.sh` on a cold GitHub runner.
const MIRROR_GATE: &str = "Gate (infra/gate.sh, full)";

/// #239's three completed check-runs plus the mirror gate, still in
/// flight — the head a publish PR carries once the mirror runs the gate.
fn pr239_with_the_gate_running() -> serde_json::Value {
    let mut checks = fixture_json("check-runs-pr239.json");
    let runs = checks["check_runs"].as_array_mut().unwrap();
    let mut gate = runs[1].clone();
    gate["id"] = serde_json::json!(1);
    gate["name"] = serde_json::json!(MIRROR_GATE);
    gate["status"] = serde_json::json!("in_progress");
    gate["conclusion"] = serde_json::Value::Null;
    gate["completed_at"] = serde_json::Value::Null;
    runs.push(gate);
    checks["total_count"] = serde_json::json!(runs.len());
    checks
}

/// The WAIT covers the code-scanning checks only — the check named by
/// `BOSS_CODE_SCANNING_CHECK` and its `Analyze (…)` jobs (backlog
/// d167e7d7): a cold full gate on a GitHub runner outlasts the 1500 s
/// deadline, and waiting on it held the forge's serial ops-runner the
/// whole time. But a check still running is NOT a reading (backlog
/// c6cb678b): on PR #243 the step completed with the Gate in_progress,
/// the Gate concluded failure minutes later, and nothing in BOSS read
/// it. So the verb answers "not yet" at once — the partial reading on
/// the packet, the step left open, exit 75 — and the fifteen-minute re-read
/// reads it again.
#[test]
fn a_non_scanning_check_still_running_is_not_yet_and_does_not_hold_the_runner() {
    let run = Run::new("gate-running", open_pr_done());
    let checks = run.root.join("check-runs-gate-running.json");
    write_file(&checks, &pr239_with_the_gate_running().to_string());
    run.route(&format!("/commits/{HEAD}/check-runs"), &checks);
    run.route_pr239_complete();

    let (code, text) = run.go(&[], &[NO_CEILING]);
    assert_eq!(code, 75, "a check still running is not yet:\n{text}");
    assert_eq!(
        run.log()
            .matches(&format!("/commits/{HEAD}/check-runs"))
            .count(),
        1,
        "the scanning checks were done on the first poll; nothing waited on the gate:\n{}",
        run.log()
    );
    let reading = run.reading();
    assert_eq!(reading["complete"], false, "a partial reading says so");
    assert_eq!(
        reading["alerts"]["read"], 100,
        "the scan's counts are on it"
    );
    let gate = reading["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == MIRROR_GATE)
        .unwrap_or_else(|| panic!("the gate is on the reading: {reading}"));
    assert_eq!(gate["status"], "in_progress", "named as running");
    assert_eq!(
        gate["conclusion"],
        serde_json::Value::Null,
        "a running check has no conclusion on the record"
    );
    assert_eq!(
        reading["still_running"],
        serde_json::json!([MIRROR_GATE]),
        "the reading names what was still running when it was read"
    );
    assert!(
        !run.writes().contains("PUT "),
        "a check still running completes nothing:\n{}",
        run.writes()
    );
    let last = text.lines().last().unwrap_or("");
    assert!(
        last.starts_with("read-publish-checks: not yet: ") && last.contains(MIRROR_GATE),
        "the not-yet line names what is still running: {last}"
    );
    assert!(
        rule_pattern().captures(last).is_none(),
        "a not-yet line is never read as an answer: {last}"
    );
}

/// #239's completed check-runs with the scan PASSING and the mirror gate
/// completed with `conclusion` — PR #243's shape once its Gate ended.
fn pr239_with_a_clean_scan_and_the_gate(conclusion: &str) -> serde_json::Value {
    let mut checks = pr239_with_the_gate_running();
    for c in checks["check_runs"].as_array_mut().unwrap() {
        if c["name"] == "CodeQL" {
            c["conclusion"] = serde_json::json!("success");
        }
        if c["name"] == MIRROR_GATE {
            c["status"] = serde_json::json!("completed");
            c["conclusion"] = serde_json::json!(conclusion);
        }
    }
    checks
}

/// A GATE RED IS A RED READING (backlog c6cb678b). With the scan clean
/// and every check done, a failing mirror gate makes the step's
/// `conclusion` `failure` — so `judge-checks` becomes ready and the
/// packet cannot close `pr-opened` over it — and names the gate in
/// `failing`. The scan's own conclusion stays the scan's.
#[test]
fn a_failing_gate_is_the_readings_verdict_when_the_scan_passed_and_is_named() {
    let run = Run::new("gate-failed", open_pr_done());
    let checks = run.root.join("check-runs-gate-failed.json");
    write_file(
        &checks,
        &pr239_with_a_clean_scan_and_the_gate("failure").to_string(),
    );
    run.route(&format!("/commits/{HEAD}/check-runs"), &checks);
    run.route_pr239_complete();
    // The gate's annotations are read too (backlog 29c36336); this one
    // named no check — a gate from before it printed any.
    let none = run.root.join("gate-annotations-none.json");
    write_file(&none, "[]");
    run.route("/check-runs/1/annotations", &none);

    let (code, text) = run.go(&[], &[]);
    assert_eq!(code, 0, "{text}");
    let reading = run.reading();
    assert_eq!(reading["complete"], true);
    assert_eq!(reading["alerts"]["conclusion"], "success", "the scan's own");
    assert_eq!(
        reading["conclusion"], "failure",
        "the verdict over every check"
    );
    assert_eq!(
        reading["failing"],
        serde_json::json!([{"name": MIRROR_GATE, "conclusion": "failure", "failed_checks": []}])
    );
    let put = run.step_put();
    assert_eq!(put["metadata"]["conclusion"], "failure");
    assert_eq!(
        put["metadata"]["failing"],
        format!("{MIRROR_GATE}: failure")
    );
    assert!(
        text.contains(&format!(
            "read-publish-checks: failing: {MIRROR_GATE}: failure"
        )),
        "the run names what failed:\n{text}"
    );
    let last = text.lines().last().unwrap_or("");
    let caps = rule_pattern()
        .captures(last)
        .unwrap_or_else(|| panic!("the answer line is last and read: {last}"));
    assert_eq!(&caps["conclusion"], "failure");
}

/// And a PASSING gate over a clean scan is a clean reading: the verdict
/// is not "every check is a failure", it is the checks' own.
#[test]
fn a_passing_gate_over_a_clean_scan_reads_success() {
    let run = Run::new("gate-passed", open_pr_done());
    let checks = run.root.join("check-runs-gate-passed.json");
    write_file(
        &checks,
        &pr239_with_a_clean_scan_and_the_gate("success").to_string(),
    );
    run.route(&format!("/commits/{HEAD}/check-runs"), &checks);
    run.route_pr239_complete();

    let (code, text) = run.go(&[], &[]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(run.reading()["conclusion"], "success");
    assert_eq!(run.step_put()["metadata"]["conclusion"], "success");
    assert_eq!(run.step_put()["metadata"]["failing"], "");
}

// ---- the gate's failed checks, by name (backlog 29c36336) ----

/// PR #245 as the public API answered it on 2026-09-27, read anonymously
/// from the pod: its head, and the Gate check-run whose job log answers
/// 403 to anyone but a repository admin.
const HEAD_245: &str = "28554177812cc9645ab0eff2158574c25286f34a";
const PR_URL_245: &str = "https://github.com/algedonic-dev/boss/pull/245";
const GATE_RUN_245: &str = "108632200196";
const CODEQL_RUN_245: &str = "108632377406";

fn open_pr_245() -> serde_json::Value {
    serde_json::json!({
        "ops_verb": "read-publish-checks",
        "pr_url": PR_URL_245, "snapshot_commit": HEAD_245,
        "head": "dauld:publish/2026-09-26", "published_by": "publish-github-pr"
    })
}

/// One annotation infra/gate.sh prints on Actions, in the shape GitHub
/// stored the Gate's own workflow-command annotations on #245 (the
/// `.github` path, the log line as `start_line`): a measured one, with
/// its level, title, message and line replaced. The runner unescapes the
/// title, so `GATE FAIL%3A fmt` in the log reads `GATE FAIL: fmt` here.
fn gate_annotation(line: u64, title: &str, message: &str) -> serde_json::Value {
    let mut a = fixture_json("gate-annotations-pr245.json")[1].clone();
    assert_eq!(
        a["path"], ".github",
        "the fixture's [1] is a log annotation"
    );
    a["annotation_level"] = serde_json::json!("failure");
    a["title"] = serde_json::json!(title);
    a["message"] = serde_json::json!(message);
    a["start_line"] = serde_json::json!(line);
    a["end_line"] = serde_json::json!(line);
    a
}

/// #245's check-runs and its Gate's seven measured annotations, plus
/// `extra` — what the gate prints now — in the API's own order, which
/// on #245 was newest line first.
fn route_pr245(run: &Run, extra: Vec<serde_json::Value>) {
    run.route(
        &format!("/commits/{HEAD_245}/check-runs"),
        &fixture("check-runs-pr245.json"),
    );
    let empty = run.root.join("codeql-none.json");
    write_file(&empty, "[]");
    run.route(&format!("/check-runs/{CODEQL_RUN_245}/annotations"), &empty);
    let mut anns: Vec<serde_json::Value> = fixture_json("gate-annotations-pr245.json")
        .as_array()
        .unwrap()
        .clone();
    anns.extend(extra);
    anns.sort_by_key(|a| std::cmp::Reverse(a["start_line"].as_u64().unwrap_or(0)));
    let file = run.root.join("gate-annotations.json");
    write_file(&file, &serde_json::Value::Array(anns).to_string());
    run.route(&format!("/check-runs/{GATE_RUN_245}/annotations"), &file);
}

/// THE CHECK IS NAMED WITHOUT ANYONE REPRODUCING IT. The Gate's
/// `GATE FAIL: <name>` annotations land on `code_scanning.failing`,
/// under the Gate's own entry, one per check with its message and in
/// the gate's order; the capped rest arrive by name from the one
/// `GATE FAIL (N more)` summary. The measured noise — the runner's
/// exit-code line, the LIVE HALF NOT RUN warnings, the web suite's two
/// deliberate browser-error fixtures (failure level, other titles) — is
/// not a failed check and is not copied. The step's `failing` names the
/// checks, so judge-checks and the publish region read them.
#[test]
fn the_gates_failed_checks_are_read_off_its_public_annotations_onto_failing() {
    let run = Run::new("gate-named", open_pr_245());
    route_pr245(
        &run,
        vec![
            gate_annotation(
                13700,
                "GATE FAIL: steptype-bundle-ratchet",
                "error: 3 step types lost their bundle (exit 1, after 2s)",
            ),
            gate_annotation(
                900,
                "GATE FAIL: fmt",
                "Diff in /home/runner/work/boss/boss/crates/core/boss-jobs/src/lib.rs:12: (exit 1, after 4s)",
            ),
            gate_annotation(
                13830,
                "GATE FAIL (2 more)",
                "2 more check(s) failed past the 5 this gate annotates by name; their words are in the job log:\nweb-suite (unit+build+mocked)\nsvelte-check",
            ),
        ],
    );

    let (code, text) = run.go(&[], &[]);
    assert_eq!(code, 0, "{text}");
    let reading = run.reading();
    assert_eq!(reading["conclusion"], "failure", "#245's Gate failed");
    let capped = "past the gate's annotation cap; its words are in the job log";
    assert_eq!(
        reading["failing"],
        serde_json::json!([{
            "name": MIRROR_GATE, "conclusion": "failure",
            "failed_checks": [
                {"name": "fmt", "message": "Diff in /home/runner/work/boss/boss/crates/core/boss-jobs/src/lib.rs:12: (exit 1, after 4s)"},
                {"name": "steptype-bundle-ratchet", "message": "error: 3 step types lost their bundle (exit 1, after 2s)"},
                {"name": "web-suite (unit+build+mocked)", "message": capped},
                {"name": "svelte-check", "message": capped},
            ]
        }]),
        "every GATE FAIL, in the gate's order, and nothing else the Gate annotated"
    );
    let named = format!(
        "{MIRROR_GATE}: failure (failed: fmt, steptype-bundle-ratchet, web-suite (unit+build+mocked), svelte-check)"
    );
    assert_eq!(run.step_put()["metadata"]["failing"], named);
    assert!(
        text.contains(&format!("read-publish-checks: failing: {named}")),
        "the run names the failed checks:\n{text}"
    );
    assert!(
        run.log()
            .contains(&format!("/check-runs/{GATE_RUN_245}/annotations")),
        "the Gate's annotations were read, anonymously, over the public API:\n{}",
        run.log()
    );
}

/// A refusal is named as one: the gate declined, and why, rather than a
/// failed check nobody can find.
#[test]
fn a_gate_refusal_is_read_off_its_annotation() {
    let run = Run::new("gate-refused", open_pr_245());
    route_pr245(
        &run,
        vec![gate_annotation(
            40,
            "GATE REFUSED",
            "3GB free, need 12GB (to start)",
        )],
    );
    let (code, text) = run.go(&[], &[]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(
        run.reading()["failing"],
        serde_json::json!([{
            "name": MIRROR_GATE, "conclusion": "failure",
            "failed_checks": [], "refused": "3GB free, need 12GB (to start)"
        }])
    );
    assert_eq!(
        run.step_put()["metadata"]["failing"],
        format!("{MIRROR_GATE}: failure (refused: 3GB free, need 12GB (to start))")
    );
}

/// Annotations GitHub will not serve are SAID to be unread — the check's
/// failure still stands on the reading, and the read still completes:
/// the conclusion never depended on them.
#[test]
fn unreadable_gate_annotations_are_named_unread_and_the_read_completes() {
    let run = Run::new("gate-unread", open_pr_245());
    run.route(
        &format!("/commits/{HEAD_245}/check-runs"),
        &fixture("check-runs-pr245.json"),
    );
    let empty = run.root.join("codeql-none.json");
    write_file(&empty, "[]");
    run.route(&format!("/check-runs/{CODEQL_RUN_245}/annotations"), &empty);
    // No route for the Gate's annotations: the stub answers 404.

    let (code, text) = run.go(&[], &[]);
    assert_eq!(code, 0, "{text}");
    let gate = &run.reading()["failing"][0];
    assert_eq!(gate["name"], MIRROR_GATE);
    assert_eq!(gate["conclusion"], "failure");
    assert!(
        gate["annotations_unread"]
            .as_str()
            .is_some_and(|e| e.contains("404")),
        "the reading says the annotations could not be read, and why: {gate}"
    );
    assert!(
        gate.get("failed_checks").is_none(),
        "nothing is invented: {gate}"
    );
    assert_eq!(
        run.step_put()["metadata"]["failing"],
        format!("{MIRROR_GATE}: failure (its annotations could not be read)")
    );
    // The whole record says the same, by the check's id (1b32c950).
    let fa = run.failing_annotations();
    assert_eq!(fa[0]["check"], MIRROR_GATE, "{fa}");
    assert_eq!(fa[0]["id"].to_string(), GATE_RUN_245, "{fa}");
    assert!(
        fa[0]["error"].as_str().is_some_and(|e| e.contains("404")),
        "a failed read records why, never silence: {fa}"
    );
    assert!(
        fa[0].get("annotations").is_none(),
        "nothing is invented: {fa}"
    );
}

// ---- every failing check's annotations, whole (backlog 1b32c950) ----

/// THE WHOLE RECORD, NOT ONLY WHAT A FILTER KEPT (design 62f27539 C2).
/// `failing` keeps only the gate's `GATE FAIL` / `GATE REFUSED` titles;
/// everything else a failing check annotated — a browser error at
/// `plugins/incident-review.js:12`, the exit-code line, a check that is
/// not this gate at all and prints no `GATE FAIL` — was read and then
/// thrown away, and the job log that would say it answers 403 to an
/// anonymous reader. So each failing check's annotations land on the
/// packet as `failing_annotations`: the check's name and id, what the
/// check-run declares beside what was read, and every annotation in the
/// API's order with its path, line, level, title and message, the
/// message never cut. One read per failing check, at `per_page=50` —
/// an Actions job keeps at most fifty — and none for a check that
/// passed or for the scan, whose annotations are its alerts.
#[test]
fn every_failing_checks_annotations_are_recorded_whole_on_the_packet() {
    let run = Run::new("annotations-whole", open_pr_245());
    let long = format!(
        "test a_long_named_case ... FAILED\n{} (exit 101, after 3779s)",
        "panicked at a line the job log holds; ".repeat(60)
    );
    route_pr245(&run, vec![gate_annotation(28507, "GATE FAIL: test", &long)]);

    let (code, text) = run.go(&[], &[]);
    assert_eq!(code, 0, "{text}");
    let served: Vec<serde_json::Value> = serde_json::from_str(
        &std::fs::read_to_string(run.root.join("gate-annotations.json")).unwrap(),
    )
    .unwrap();
    let whole: Vec<serde_json::Value> = served
        .iter()
        .map(|a| {
            serde_json::json!({
                "path": a["path"], "start_line": a["start_line"],
                "end_line": a["end_line"],
                "level": a["annotation_level"], "title": a["title"],
                "message": a["message"],
            })
        })
        .collect();
    let fa = run.failing_annotations();
    assert_eq!(
        fa,
        serde_json::json!([{
            "check": MIRROR_GATE,
            "id": GATE_RUN_245.parse::<u64>().unwrap(),
            "conclusion": "failure",
            "declared": 7,
            "read": 8,
            "annotations": whole,
        }]),
        "every annotation of the failing check, in the API's order, whole"
    );
    assert!(
        fa.to_string().contains("plugins/incident-review.js"),
        "what the GATE FAIL filter drops is on the record: {fa}"
    );
    let calls = run.calls();
    let reads = |id: &str| {
        calls
            .iter()
            .filter(|c| c.contains(&format!("/check-runs/{id}/annotations")))
            .count()
    };
    assert_eq!(
        reads(GATE_RUN_245),
        1,
        "one read per failing check:\n{calls:?}"
    );
    assert!(
        calls.iter().any(|c| c.contains(&format!(
            "/check-runs/{GATE_RUN_245}/annotations?per_page=50 "
        ))),
        "one page of fifty, the most an Actions job keeps:\n{calls:?}"
    );
    assert_eq!(
        reads("108632199660") + reads("108632199583"),
        0,
        "a check that passed is not read:\n{calls:?}"
    );
    assert!(
        calls
            .iter()
            .filter(|c| c.contains("api.github.invalid"))
            .all(|c| c.ends_with("token=no")),
        "no credential rides to GitHub:\n{calls:?}"
    );
}

/// ONE FACT, TWO FILES (CLAUDE.md §9a). The verb writes the key and the
/// publish-to-github row's `judge-checks` procedure tells the agent where
/// to start from; a rename on either side would leave the judge opening
/// a job log it cannot read. Both are read here, from their files.
#[test]
fn the_judge_step_is_told_the_key_the_verb_writes() {
    let script = std::fs::read_to_string(repo_root().join(SCRIPT)).unwrap();
    assert!(
        script.contains("{failing_annotations: $failing_annotations,"),
        "the verb writes failing_annotations onto the packet"
    );
    let path = repo_root().join("infra/platform/workflows/publish-to-github.toml");
    let doc: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let judge = doc["workflow"][0]["step"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["title"].as_str() == Some("judge-checks"))
        .expect("publish-to-github has a judge-checks step");
    let procedure = judge["metadata_defaults"]["procedure"]
        .as_str()
        .unwrap_or_default();
    assert!(
        procedure.contains("`metadata.failing_annotations`"),
        "judge-checks starts from the annotations on the packet: {procedure}"
    );
}

/// THE ANONYMOUS RATE LIMIT IS RESPECTED, AND SAID (backlog 1b32c950).
/// GitHub answers an unauthenticated reader sixty requests an hour per
/// address and states what is left on every answer. When the last answer
/// said none is left, the verb makes no annotation read it knows will be
/// refused: it records each failing check as not read, naming the limit
/// and when it resets, and the reading still completes — the check's
/// failure never depended on its annotations.
#[test]
fn a_spent_anonymous_rate_limit_reads_no_annotations_and_records_why() {
    let run = Run::new("rate-spent", open_pr_245());
    route_pr245(&run, vec![]);
    write_file(
        &run.root.join("headers"),
        "HTTP/2 200\r\nx-ratelimit-limit: 60\r\nx-ratelimit-remaining: 0\r\nx-ratelimit-reset: 1794860276\r\n\r\n",
    );

    let (code, text) = run.go(&[], &[]);
    assert_eq!(code, 0, "{text}");
    assert!(
        !run.calls()
            .iter()
            .any(|c| c.contains(&format!("/check-runs/{GATE_RUN_245}/annotations"))),
        "no read is made against a spent limit:\n{:?}",
        run.calls()
    );
    let fa = run.failing_annotations();
    let why = fa[0]["error"].as_str().unwrap_or_default();
    assert!(
        why.contains("rate limit") && why.contains("2026-11-16T20:17:56Z"),
        "the record names the limit and when it resets: {fa}"
    );
    assert!(
        fa[0].get("annotations").is_none(),
        "nothing is invented: {fa}"
    );
    assert_eq!(
        run.reading()["failing"][0]["annotations_unread"],
        fa[0]["error"],
        "the reading's failing entry says the same why"
    );
    assert_eq!(run.step_put()["metadata"]["conclusion"], "failure");
}

// ---- the failing check's job log, read with the broker's token (backlog b7a74610) ----

/// Shaped like an installation token, fake — the value the broker's
/// Secret holds in these cases, and nowhere else.
const CHECKS_TOKEN: &str = "ghs_fixture0000000000000000000000checks1";

/// The broker rule the checks token is minted under, and the key it
/// declares — the verb renders it by naming this file.
const CHECKS_RULE: &str = "broker-mints-the-algedonic-dev-checks-token-when-a-checks-read-is-filed";

/// An RFC 3339 instant `minutes` from now, in the broker's own spelling.
fn minutes_from_now(minutes: i64) -> String {
    let out = Command::new("date")
        .args([
            "-u",
            "-d",
            &format!("{minutes} minutes"),
            "+%Y-%m-%dT%H:%M:%S.123456789+00:00",
        ])
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// #245's failing Gate, with its job log served at the Actions logs
/// endpoint and the broker's Secret holding a live checks token.
fn a_red_gate_with_its_log(case: &str) -> Run {
    let run = Run::new(case, open_pr_245());
    route_pr245(
        &run,
        vec![gate_annotation(
            28507,
            "GATE FAIL: test",
            "test result: FAILED. 2 passed; 1 failed (exit 101, after 1867s)",
        )],
    );
    run.checks_secret(&[
        ("checks-token", CHECKS_TOKEN),
        ("checks-token.expires-at", &minutes_from_now(50)),
        ("checks-token.minted-for", "refresh"),
    ]);
    run
}

fn logs_url() -> String {
    format!("/actions/jobs/{GATE_RUN_245}/logs")
}

/// Nothing the token is, anywhere it could leak: the verb's output, curl's
/// argv, or a write to the system of record.
fn the_token_is_nowhere(run: &Run, text: &str) {
    assert!(
        !text.contains(CHECKS_TOKEN),
        "the token is in the output:\n{text}"
    );
    assert!(
        !run.log().contains(CHECKS_TOKEN),
        "the token is in curl's argv:\n{}",
        run.log()
    );
    assert!(
        !run.writes().contains(CHECKS_TOKEN),
        "the token reached the system of record:\n{}",
        run.writes()
    );
}

/// A GITHUB-ONLY RED NAMES ITS FAILING TEST WITHOUT A PERSON. PR #260's
/// Gate failed its `test` check on 2026-11-19 and nothing in BOSS could
/// say which test: the annotations quote a prose line (54278a24), and the
/// job log — which names it — answers 403 to an anonymous reader. David
/// opened it in a browser and pasted
/// `shared_checkout_guard::the_door_refuses_a_path_it_cannot_resolve`.
///
/// So a failing Actions check's job log is read with the broker's
/// actions:read installation token, rendered by credential-render.sh
/// from the tree's own rule, and `failing_logs` records per check every
/// `test … FAILED` with the binary cargo was running and the `to rerun
/// pass` selector cargo-test-wide printed for it, and the gate's receipt
/// off the `cat .gate-receipt.json` step, with the checks it names
/// failed. The reading's `failing` entry and the step's `failing` string
/// carry the tests. The fixture is shaped as GitHub serves a job log —
/// BOM, a timestamp per line, a `##[group]Run …` header per step — and
/// carries cargo-test-wide's own output: the log itself was never
/// readable by this verb, which is the defect.
///
/// The token rides to curl in a header FILE, to the logs endpoint alone;
/// every other GitHub read stays anonymous, and no estate token reaches
/// GitHub.
#[test]
fn a_failing_checks_job_log_names_its_failed_tests_and_the_receipt() {
    let run = a_red_gate_with_its_log("job-log");
    run.route(&logs_url(), &fixture("gate-job-log.txt"));

    let (code, text) = run.go(&[], &[]);
    assert_eq!(code, 0, "{text}");
    let fl = run.failing_logs();
    let shared = serde_json::json!({
        "test": "the_door_refuses_a_path_it_cannot_resolve",
        "in": "tests/shared_checkout_guard.rs",
        "rerun": "-p boss-testing --test shared_checkout_guard",
    });
    let unit = serde_json::json!({
        "test": "train::forge::tests::a_job_log_is_read_by_its_job_id",
        "in": "unittests src/main.rs",
        "rerun": "-p boss-cli --bin boss",
    });
    assert_eq!(fl[0]["check"], MIRROR_GATE, "{fl}");
    assert_eq!(fl[0]["id"].to_string(), GATE_RUN_245, "{fl}");
    let mut said = [shared.clone(), unit.clone()];
    said[0]["said"] = serde_json::json!(
        "thread 'the_door_refuses_a_path_it_cannot_resolve' panicked at \
         crates/core/boss-testing/tests/shared_checkout_guard.rs:1214:5:\n\
         the door names the path it could not resolve: realpath: \
         /home/runner/work/boss/boss/no-such: No such file or directory\n\
         note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace"
    );
    said[1]["said"] = serde_json::json!(
        "thread 'train::forge::tests::a_job_log_is_read_by_its_job_id' panicked at \
         crates/orchestrators/boss-cli/src/train/forge.rs:512:9:\n\
         assertion `left == right` failed"
    );
    assert_eq!(
        fl[0]["failed_tests"],
        serde_json::json!(said),
        "every FAILED test, in log order, with its binary, its rerun selector and what it \
         said: {fl}"
    );
    assert_eq!(
        fl[0]["receipt_failed_checks"],
        serde_json::json!(["test"]),
        "{fl}"
    );
    assert_eq!(
        fl[0]["receipt"]["verdict"], "fail",
        "the receipt, parsed: {fl}"
    );
    assert_eq!(
        fl[0]["receipt"]["checks"][1],
        serde_json::json!({"name": "test", "result": "fail", "seconds": 1867}),
        "{fl}"
    );
    assert!(fl[0].get("error").is_none(), "{fl}");
    assert_eq!(
        fl.as_array().map(Vec::len),
        Some(1),
        "one failing check: {fl}"
    );

    assert_eq!(
        run.reading()["failing"][0]["failed_tests"],
        serde_json::json!([shared, unit]),
        "the reading's failing entry carries the tests"
    );
    let named = format!(
        "{MIRROR_GATE}: failure (failed: test) (failed tests: -p boss-testing --test \
         shared_checkout_guard the_door_refuses_a_path_it_cannot_resolve; -p boss-cli --bin \
         boss train::forge::tests::a_job_log_is_read_by_its_job_id)"
    );
    assert_eq!(run.step_put()["metadata"]["failing"], named);
    assert!(
        text.contains(&format!("read-publish-checks: failing: {named}")),
        "the run names the failed tests:\n{text}"
    );

    let calls = run.calls();
    let logs: Vec<&String> = calls.iter().filter(|c| c.contains(&logs_url())).collect();
    assert_eq!(logs.len(), 1, "one log read per failing check:\n{calls:?}");
    assert!(
        logs[0].contains(" auth=yes "),
        "the log is read with the broker's token:\n{calls:?}"
    );
    assert!(
        calls
            .iter()
            .filter(|c| c.contains("api.github.invalid") && !c.contains(&logs_url()))
            .all(|c| c.contains(" auth=no ")),
        "every other GitHub read stays anonymous:\n{calls:?}"
    );
    assert!(
        calls
            .iter()
            .filter(|c| c.contains("api.github.invalid"))
            .all(|c| c.ends_with(" token=no")),
        "no estate token rides to GitHub:\n{calls:?}"
    );
    assert_eq!(
        run.auth_lines(),
        vec![format!("Authorization: Bearer {CHECKS_TOKEN}")],
        "the one credential that went out is the broker's checks token"
    );
    the_token_is_nowhere(&run, &text);
    assert!(
        !run.checks_slot().exists(),
        "the slot rendered for the read is removed once it is done: no token rests on the host"
    );
}

// THE SLOT ON EVERY EXIT PATH (review f5a9b7f8, B1). The checks token is
// rendered onto the forge's persistent disk, under /etc, so it outlives
// the run unless the run removes it — and the happy path's `rm` was the
// only removal: an error exit under `set -e` after the render, or the
// SIGTERM the ops runner's `timeout 120` sends, left a live token resting
// there for up to an hour. The three cases below are the review's two
// legs, kept under the names it measured them by, and the SIGKILL that no
// trap can serve.

/// A run the ops runner's `timeout` kills (SIGTERM) while it reads the job
/// log. The stub curl finds the verb among its ancestors and signals it,
/// as `timeout` would, mid-read.
#[test]
fn review_a_run_killed_during_its_log_read_leaves_no_token_in_the_slot() {
    let run = a_red_gate_with_its_log("review-killed");
    run.route(&logs_url(), &fixture("gate-job-log.txt"));
    let stubs = run.root.join("stubs");
    std::fs::rename(stubs.join("curl"), stubs.join("curl.real")).unwrap();
    write_exec(
        &stubs.join("curl"),
        &format!(
            r#"#!/bin/sh
case "$*" in *"/actions/jobs/"*"/logs"*)
    top=""; p=$PPID
    while [ -n "$p" ] && [ "$p" -gt 1 ]; do
        if tr '\0' ' ' < /proc/$p/cmdline | grep -q 'read-publish-checks.sh'; then top=$p; fi
        p=$(awk '{{print $4}}' /proc/$p/stat)
    done
    [ -n "$top" ] && kill -TERM "$top"
    sleep 1 ;;
esac
exec '{real}' "$@"
"#,
            real = stubs.join("curl.real").display()
        ),
    );
    let (code, text) = run.go(&[], &[]);
    let slot = run.checks_slot();
    assert_ne!(code, 0, "the run was killed: {text}");
    assert!(
        !slot.exists(),
        "a run killed mid-read left the checks token in its slot {}:\n{text}",
        slot.display()
    );
    the_token_is_nowhere(&run, &text);
}

/// An error after the render: the receipt step printing TWO JSON
/// documents used to hand both to `--argjson r`, which refuses them, and
/// `set -e` ended the run between the render and the slot's removal —
/// before step 4, so no reading landed and no FAILED line said why
/// (review f5a9b7f8, N1). Two objects are not a receipt: the entry states
/// it, the failed tests are still named, and the reading lands.
#[test]
fn review_an_error_after_the_render_leaves_no_token_in_the_slot() {
    let run = a_red_gate_with_its_log("review-two-docs");
    let log = std::fs::read_to_string(fixture("gate-job-log.txt")).unwrap();
    let anchor = "2026-11-19T01:03:44.2706392Z }\n";
    assert!(log.contains(anchor), "fixture anchor");
    let doubled = log.replace(
        anchor,
        &format!("{anchor}2026-11-19T01:03:44.2706400Z {{\"verdict\":\"fail\"}}\n"),
    );
    let file = run.root.join("two-docs-log.txt");
    write_file(&file, &doubled);
    run.route(&logs_url(), &file);
    let (code, text) = run.go(&[], &[]);
    let slot = run.checks_slot();
    assert!(
        !slot.exists(),
        "an error exit after the render left the checks token in its slot {} (exit {code}):\n{text}",
        slot.display()
    );
    assert_eq!(code, 0, "the reading still lands: {text}");
    let fl = run.failing_logs();
    let unread = fl[0]["receipt_unread"].as_str().unwrap_or_default();
    assert!(
        unread.contains("2 JSON objects"),
        "two documents are stated, not taken: {fl}"
    );
    assert!(fl[0].get("receipt").is_none(), "{fl}");
    assert_eq!(
        fl[0]["failed_tests"].as_array().map(Vec::len),
        Some(2),
        "the failed tests are still named: {fl}"
    );
}

/// A SIGKILL runs no trap in any shell, so a slot it left is removed at the
/// start of the NEXT run — any run but `--check`, which touches nothing,
/// whether or not it has a log to read.
#[test]
fn a_slot_a_killed_run_left_is_removed_by_the_next_run() {
    let run = Run::new("stale-slot", open_pr_done());
    let jobs = run.root.join("none.json");
    write_file(&jobs, r#"{"total": 0, "data": []}"#);
    run.route("none.invalid/api/jobs?kind=publish-to-github", &jobs);
    let slot = run.checks_slot();
    std::fs::create_dir_all(slot.parent().unwrap()).unwrap();
    for f in ["", ".expires-at", ".request"] {
        write_file(&PathBuf::from(format!("{}{f}", slot.display())), "left");
    }
    let (code, text) = run.go(&["--check"], &[]);
    assert_eq!(code, 0, "{text}");
    assert!(slot.exists(), "--check touches nothing on the host");
    let (code, text) = run.go(&[], &[("BOSS_JOBS_URL", "http://none.invalid")]);
    assert_eq!(code, 0, "{text}");
    for f in ["", ".expires-at", ".request"] {
        let p = PathBuf::from(format!("{}{f}", slot.display()));
        assert!(
            !p.exists(),
            "a slot an earlier run left is removed: {}",
            p.display()
        );
    }
}

/// NO TOKEN IS STATED, NEVER SILENT. The Secret the converge creates empty
/// holds no checks token until the broker mints one (the App root not
/// placed, the App lacking Actions: Read, or no filing yet): the render
/// says so, no log read is made, and the failing check's entry says why
/// it was not read — the reading still lands and the step still
/// completes, because the check's failure never depended on its log.
#[test]
fn a_missing_checks_token_is_stated_on_the_packet_and_the_read_completes() {
    let run = Run::new("job-log-no-token", open_pr_245());
    route_pr245(&run, vec![]);
    run.checks_secret(&[]);
    let file = fixture("gate-job-log.txt");
    run.route(&logs_url(), &file);

    let (code, text) = run.go(&[], &[]);
    assert_eq!(code, 0, "{text}");
    assert!(
        !run.calls().iter().any(|c| c.contains(&logs_url())),
        "no log read is made without a token:\n{:?}",
        run.calls()
    );
    let fl = run.failing_logs();
    let why = fl[0]["error"].as_str().unwrap_or_default();
    assert!(
        why.starts_with("not read: ")
            && why.contains("no live checks token")
            && why.contains("empty"),
        "the entry says no token was held, and what the render found: {fl}"
    );
    assert!(
        why.contains(&format!("{CHECKS_RULE}.toml")),
        "and which rule mints it: {fl}"
    );
    assert!(
        fl[0].get("failed_tests").is_none(),
        "nothing is invented: {fl}"
    );
    assert_eq!(run.step_put()["status"], "completed");
    assert!(run.auth_lines().is_empty(), "no credential went out");
}

/// A REFUSED READ IS STATED IN GITHUB'S OWN WORDS. A token that lacks
/// Actions: Read answers 403 — the answer an anonymous reader got for
/// PR #260 — and the entry records the status and GitHub's message, not
/// an empty list.
#[test]
fn a_refused_job_log_read_is_stated_with_githubs_answer() {
    let run = a_red_gate_with_its_log("job-log-403");
    let body = run.root.join("forbidden.json");
    write_file(
        &body,
        r#"{"message":"Must have admin rights to Repository.","documentation_url":"https://docs.github.com/rest/actions/workflow-jobs#download-job-logs-for-a-workflow-run","status":"403"}"#,
    );
    run.route_status(&logs_url(), &body, 403);

    let (code, text) = run.go(&[], &[]);
    assert_eq!(code, 0, "{text}");
    let fl = run.failing_logs();
    let why = fl[0]["error"].as_str().unwrap_or_default();
    assert!(
        why.contains("403") && why.contains("Must have admin rights to Repository."),
        "the refusal is recorded with GitHub's status and words: {fl}"
    );
    assert!(
        fl[0].get("failed_tests").is_none(),
        "nothing is invented: {fl}"
    );
    assert!(
        run.reading()["failing"][0].get("failed_tests").is_none(),
        "{}",
        run.reading()
    );
    the_token_is_nowhere(&run, &text);
}

/// A READING WITH NOTHING FAILING TOUCHES NO CREDENTIAL. #239's checks:
/// only the scan did not pass, and its annotations are its alerts — so no
/// log is read and the token is not even rendered onto the host.
#[test]
fn a_reading_with_no_failing_actions_check_renders_no_token() {
    let run = Run::new("job-log-none-failing", open_pr_done());
    run.route_pr239_complete();
    run.checks_secret(&[
        ("checks-token", CHECKS_TOKEN),
        ("checks-token.expires-at", &minutes_from_now(50)),
    ]);
    let (code, text) = run.go(&[], &[]);
    assert_eq!(code, 0, "{text}");
    assert!(
        !run.checks_slot().exists(),
        "the token was rendered for a reading that reads no log"
    );
    assert!(run.auth_lines().is_empty(), "no credential went out");
    assert_eq!(run.failing_logs(), serde_json::json!([]));
}

/// ONE FACT, TWO FILES (CLAUDE.md §9a). The verb finds the receipt by the
/// `Run …` header GitHub writes for the step, which is the step's own
/// `run:` line in the mirror's workflow; a reworded step would leave the
/// verb reading no receipt.
#[test]
fn the_receipt_step_the_verb_reads_is_the_one_the_mirror_runs() {
    let ci = std::fs::read_to_string(repo_root().join(".github/workflows/ci.yml")).unwrap();
    let mut lines = ci
        .lines()
        .skip_while(|l| l.trim() != "- name: The gate's receipt");
    assert!(
        lines.next().is_some(),
        "ci.yml has a step named The gate's receipt"
    );
    let run_line = lines
        .map(str::trim)
        .find_map(|l| l.strip_prefix("run: "))
        .expect("the receipt step has a run: line");
    let script = std::fs::read_to_string(repo_root().join(SCRIPT)).unwrap();
    let declared = script
        .lines()
        .find_map(|l| l.strip_prefix("RECEIPT_STEP_RUN='"))
        .and_then(|l| l.strip_suffix('\''))
        .expect("the verb states RECEIPT_STEP_RUN='<the step's run line>'");
    assert_eq!(declared, run_line);
}

// ---- the record is bounded, and a refused write still lands the scan (review 75bb4029 B1) ----

/// The verb's allowance on `failing_annotations`, off its own line.
fn allowance() -> usize {
    let script = std::fs::read_to_string(repo_root().join(SCRIPT)).unwrap();
    let line = script
        .lines()
        .find_map(|l| l.strip_prefix("FAILING_ANNOTATIONS_ALLOWANCE="))
        .expect("the verb states FAILING_ANNOTATIONS_ALLOWANCE=<bytes> on a line of its own");
    line.trim()
        .parse()
        .unwrap_or_else(|e| panic!("FAILING_ANNOTATIONS_ALLOWANCE={line}: {e}"))
}

/// ONE FACT, TWO FILES (CLAUDE.md §9a). The jobs API refuses a write that
/// grows a packet at `boss_jobs::packet_budget::BUDGET`, and the reading
/// rides one PATCH with `code_scanning`; the verb holds its annotations
/// to a quarter of that, read here from both files, so a budget that
/// moves cannot leave the verb's allowance above it.
#[test]
fn the_annotation_allowance_is_a_quarter_of_the_packet_budget() {
    assert_eq!(allowance(), boss_jobs::packet_budget::BUDGET / 4);
}

/// The second failing check the allowance case adds to #245: a check that
/// is not the gate, with one browser error — small, and recorded whole.
const WEB_RUN: &str = "108632200999";
const WEB_CHECK: &str = "Web (bun, mocked)";

/// THE ALLOWANCE. One failing check annotated more than a quarter of the
/// packet budget — four browser errors of 60,000 bytes, which GitHub
/// takes (a message may hold 64 KB) and no gate caps — and a second
/// failing check annotated one line. The large one is NOT RECORDED and
/// says so with its byte count, the allowance and where GitHub holds it;
/// the small one is recorded whole; nothing is cut; and the scan's
/// reading lands beside them and the step completes. Before this, the
/// one PATCH carried all of it and the jobs API's 413 lost the scan's
/// reading with it (review 75bb4029 B1).
#[test]
fn annotations_over_the_allowance_are_stated_not_recorded_and_the_reading_lands() {
    let run = Run::new("annotations-allowance", open_pr_245());
    // #245's check list with a second failing check, routed before the
    // fixture's so it is the one served.
    let mut checks = fixture_json("check-runs-pr245.json");
    let mut web = checks["check_runs"][1].clone();
    assert_eq!(web["name"], MIRROR_GATE, "the fixture's [1] is the Gate");
    web["id"] = serde_json::json!(WEB_RUN.parse::<u64>().unwrap());
    web["name"] = serde_json::json!(WEB_CHECK);
    web["output"]["annotations_count"] = serde_json::json!(1);
    checks["check_runs"].as_array_mut().unwrap().push(web);
    let total = checks["total_count"].as_u64().unwrap_or(0);
    checks["total_count"] = serde_json::json!(total + 1);
    let list = run.root.join("check-runs-with-web.json");
    write_file(&list, &checks.to_string());
    run.route(&format!("/commits/{HEAD_245}/check-runs"), &list);
    let small = gate_annotation(
        12,
        "Error",
        "plugins/incident-review.js:12:36 TypeError: x is undefined",
    );
    let web_file = run.root.join("web-annotations.json");
    write_file(&web_file, &serde_json::json!([small]).to_string());
    run.route(&format!("/check-runs/{WEB_RUN}/annotations"), &web_file);
    let big = |line: u64| gate_annotation(line, "Error", &"x".repeat(60_000));
    route_pr245(&run, vec![big(30001), big(30002), big(30003), big(30004)]);

    let (code, text) = run.go(&[], &[]);
    assert_eq!(code, 0, "{text}");

    let fa = run.failing_annotations();
    assert_eq!(fa.as_array().map(Vec::len), Some(2), "{fa}");
    let gate = &fa[0];
    assert_eq!(gate["check"], MIRROR_GATE, "{gate}");
    assert_eq!(gate["read"], 11, "seven measured and four large: {gate}");
    assert!(
        gate.get("annotations").is_none(),
        "over the allowance, not recorded — never a cut list: {gate}"
    );
    let why = gate["error"].as_str().unwrap_or_default();
    assert!(
        why.starts_with("not recorded: ")
            && why.contains(&format!("over the allowance of {}", allowance()))
            && why.contains(&format!("/check-runs/{GATE_RUN_245}/annotations")),
        "the entry says it was not recorded, against what, and where it is: {why}"
    );
    let bytes: usize = why
        .trim_start_matches("not recorded: ")
        .split(' ')
        .next()
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("the entry names its byte count: {why}"));
    assert!(bytes > 240_000, "the byte count is the check's own: {why}");

    let web = &fa[1];
    assert_eq!(web["check"], WEB_CHECK, "{web}");
    assert_eq!(
        web["annotations"][0]["message"], small["message"],
        "a check under the allowance is recorded whole: {web}"
    );
    assert!(
        !fa.to_string().contains(&"x".repeat(1_000)),
        "no part of a large message is recorded — nothing is cut"
    );
    assert!(
        fa.to_string().len() <= allowance(),
        "the record is under the allowance"
    );

    // The scan's reading landed beside it, and the step completed.
    let reading = run.reading();
    assert_eq!(reading["conclusion"], "failure", "{reading}");
    assert_eq!(reading["alerts"]["check"], "CodeQL", "{reading}");
    assert_eq!(run.step_put()["status"], "completed");
    assert!(
        text.contains(&format!("not recorded for: {MIRROR_GATE}")),
        "the run says which check went unrecorded:\n{text}"
    );
}

/// A REFUSED WRITE STILL COMPLETES THE STEP. The allowance keeps the
/// annotations under the budget, but a packet whose OTHER metadata has
/// grown can still be refused: the jobs API answers 413 with its packet
/// event budget's words. The verb re-sends the reading with each check's
/// annotations replaced by why they are not recorded — the 413 and the
/// server's words — so `code_scanning` lands and read-checks completes,
/// rather than a verb dead on that packet re-filing the same refusal
/// every fifteen minutes (review 75bb4029 B1).
#[test]
fn a_reading_refused_413_is_re_sent_without_the_annotations_and_the_step_completes() {
    let run = Run::new("annotations-413", open_pr_245());
    route_pr245(&run, vec![]);
    write_file(
        &run.root.join("refuse.once"),
        "413\n{\"error\":\"packet event budget refused: the packet's events would encode to 740001 bytes\"}\n",
    );

    let (code, text) = run.go(&[], &[]);
    assert_eq!(code, 0, "{text}");
    let patches = run
        .calls()
        .iter()
        .filter(|c| {
            c.starts_with(&format!(
                "PATCH http://jobs.invalid/api/jobs/{JOB}/metadata "
            ))
        })
        .count();
    assert_eq!(patches, 2, "refused once, re-sent once:\n{:?}", run.calls());

    let fa = run.failing_annotations();
    let gate = &fa[0];
    assert_eq!(gate["check"], MIRROR_GATE, "{fa}");
    assert_eq!(gate["read"], 7, "what was read is still said: {gate}");
    assert!(
        gate.get("annotations").is_none(),
        "the re-send carries no annotations: {gate}"
    );
    let why = gate["error"].as_str().unwrap_or_default();
    assert!(
        why.starts_with("not recorded: ")
            && why.contains("413")
            && why.contains("packet event budget refused")
            && why.contains(&format!("/check-runs/{GATE_RUN_245}/annotations")),
        "the entry says why, in the server's words, and where they are: {why}"
    );
    let reading = run.reading();
    assert_eq!(reading["conclusion"], "failure", "{reading}");
    assert_eq!(
        reading["failing"][0]["name"], MIRROR_GATE,
        "the scan's reading landed: {reading}"
    );
    assert_eq!(run.step_put()["status"], "completed");
    assert!(
        text.contains("refused the reading with failing_annotations (413)"),
        "the run says it re-sent:\n{text}"
    );
}

/// The same refusal over a job log's reading: what each failed test said
/// goes with the receipt, saying why and where it is, and the tests'
/// names stay (backlog 317074a4).
#[test]
fn a_reading_refused_413_keeps_the_failed_tests_names_and_says_where_their_words_are() {
    let run = a_red_gate_with_its_log("job-log-413");
    run.route(&logs_url(), &fixture("gate-job-log.txt"));
    write_file(
        &run.root.join("refuse.once"),
        "413\n{\"error\":\"packet event budget refused\"}\n",
    );

    let (code, text) = run.go(&[], &[]);
    assert_eq!(code, 0, "{text}");
    let fl = run.failing_logs();
    let test = &fl[0]["failed_tests"][0];
    assert_eq!(
        test["test"], "the_door_refuses_a_path_it_cannot_resolve",
        "{fl}"
    );
    assert!(test.get("said").is_none(), "{fl}");
    let why = test["said_unread"].as_str().unwrap_or_default();
    assert!(
        why.contains("413") && why.contains(&logs_url()),
        "why they are not here, and where they are: {why}"
    );
    assert!(fl[0].get("receipt").is_none(), "{fl}");
}

/// THE CEILING. A check still running past `BOSS_CHECKS_CEILING_SECONDS`
/// after the PR opened (open-pr's `completed_at`) completes the step as
/// `unfinished`, naming it — the judge step reads that, and the packet
/// neither waits forever nor closes clean over a check nobody saw end.
#[test]
fn a_check_still_running_past_the_ceiling_completes_the_step_unfinished() {
    let run = Run::new("gate-past-ceiling", open_pr_done());
    let checks = run.root.join("check-runs-gate-running.json");
    write_file(&checks, &pr239_with_the_gate_running().to_string());
    run.route(&format!("/commits/{HEAD}/check-runs"), &checks);
    run.route_pr239_complete();

    let (code, text) = run.go(&[], &[("BOSS_CHECKS_CEILING_SECONDS", "3600")]);
    assert_eq!(code, 0, "{text}");
    let reading = run.reading();
    assert_eq!(reading["complete"], false);
    assert_eq!(reading["conclusion"], "unfinished");
    let put = run.step_put();
    assert_eq!(put["status"], "completed");
    assert_eq!(put["metadata"]["conclusion"], "unfinished");
    assert_eq!(put["metadata"]["still_running"], MIRROR_GATE);
    let last = text.lines().last().unwrap_or("");
    let caps = rule_pattern()
        .captures(last)
        .unwrap_or_else(|| panic!("the answer line is last and read: {last}"));
    assert_eq!(&caps["conclusion"], "unfinished");
}

/// The gate can register before CodeQL does. A head whose only check-run
/// is a running non-scanning one has no scanning result to read yet —
/// "not yet" from that one reading, never a reading of an absent scan —
/// and the next run reads the scan once it has landed.
#[test]
fn a_running_gate_before_the_scan_registers_is_not_yet() {
    let run = Run::new("gate-before-scan", open_pr_done());
    let mut only_gate = pr239_with_the_gate_running();
    let runs: Vec<serde_json::Value> = only_gate["check_runs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["name"] == MIRROR_GATE)
        .cloned()
        .collect();
    only_gate["check_runs"] = serde_json::json!(runs);
    only_gate["total_count"] = serde_json::json!(1);
    let first = run.root.join("gate-only.once.json");
    write_file(&first, &only_gate.to_string());
    run.route(&format!("/commits/{HEAD}/check-runs"), &first);
    let then = run.root.join("check-runs-gate-running.json");
    write_file(&then, &pr239_with_the_gate_running().to_string());
    run.route(&format!("/commits/{HEAD}/check-runs"), &then);
    run.route_pr239_complete();

    let (code, text) = run.go(&[], &[NO_CEILING]);
    assert_eq!(code, 75, "no scan registered yet is not yet:\n{text}");
    assert_eq!(check_run_reads(&run), 1, "one reading:\n{}", run.log());
    let last = text.lines().last().unwrap_or("");
    assert!(
        last.starts_with("read-publish-checks: not yet: ") && last.contains("no CodeQL check-run"),
        "the not-yet line says the scan has not registered: {last}"
    );
    assert!(
        run.reading()["alerts"].is_null(),
        "an absent scan is never read as a scan: {}",
        run.reading()
    );

    let (code, text) = run.go(&[], &[NO_CEILING]);
    assert_eq!(
        code, 75,
        "the gate is still running once the scan is read:\n{text}"
    );
    assert_eq!(
        check_run_reads(&run),
        2,
        "the next run read the scan, once:\n{}",
        run.log()
    );
    let writes = run.writes();
    let latest: serde_json::Value = writes
        .lines()
        .rev()
        .find_map(|l| {
            serde_json::from_str::<serde_json::Value>(l)
                .ok()?
                .get("code_scanning")
                .cloned()
        })
        .unwrap_or_else(|| panic!("no reading written:\n{writes}"));
    assert_eq!(latest["alerts"]["conclusion"], "failure");
}

#[test]
fn a_packet_whose_open_pr_recorded_no_head_is_refused_naming_the_step() {
    let run = Run::new("no-head", serde_json::json!({"pr_url": PR_URL}));
    run.route_pr239_complete();
    let (code, text) = run.go(&[], &[]);
    assert_eq!(code, 2, "{text}");
    assert!(
        text.contains("REFUSED") && text.contains("open-pr") && text.contains("snapshot_commit"),
        "the refusal names the step and the missing field:\n{text}"
    );
    // No CHECKS were read. Since backlog 663589cd every run first asks
    // GitHub what became of each publish PR (`pulls/<n>`, unanswered by
    // this stub, so nothing is written) — a question the refusal is not
    // about.
    assert!(
        !run.log().contains("check-runs"),
        "no checks were read from GitHub:\n{}",
        run.log()
    );
    assert_eq!(run.writes(), "", "nothing was written");
}

/// The ops-request the runner hands the verb as `OPS_REQUEST_ID`.
const REQUEST: &str = "00000000-0000-0000-0000-0000000000ee";
const SECOND_JOB: &str = "11111111-0000-0000-0000-0000000000ff";

#[test]
fn a_waiting_publish_is_not_hidden_by_the_first_one() {
    for (opened_at, linked, expected) in [
        ("1970-01-01T00:14:59Z", None, JOB),
        ("1970-01-01T00:15:00Z", None, SECOND_JOB),
        ("1970-01-01T00:00:00Z", Some(SECOND_JOB), SECOND_JOB),
    ] {
        let run = Run::new("fair-waiting", serde_json::json!({"pr_url": PR_URL}));
        let path = run.root.join("jobs.json");
        let mut jobs: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let mut second = jobs["data"][0].clone();
        second["id"] = serde_json::json!(SECOND_JOB);
        jobs["data"].as_array_mut().unwrap().insert(0, second);
        jobs["total"] = serde_json::json!(2);
        write_file(&path, &jobs.to_string());

        run.request(opened_at, linked);

        // Both fixtures lack a head so the read stops at its normal
        // refusal, after recording its target on the correct request.
        let (code, output) = run.go(&[], &[("OPS_REQUEST_ID", REQUEST)]);
        assert_eq!(code, 2, "{output}");
        assert!(
            output.contains(&format!("packet {}:", &expected[..8])),
            "{output}"
        );
        let writes = run.writes();
        if linked.is_none() {
            let recorded = serde_json::json!({rule_link(): expected}).to_string();
            assert!(writes.contains(&recorded), "{writes}");
        } else {
            assert_eq!(writes, "", "an existing attribution is never rewritten");
        }
    }
}

#[test]
fn a_waiting_publish_page_without_its_full_count_refuses_before_selection() {
    for total in [serde_json::json!(2), serde_json::Value::Null] {
        let run = Run::new("incomplete-waiting", open_pr_done());
        let path = run.root.join("jobs.json");
        let mut jobs: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        jobs["total"] = total;
        write_file(&path, &jobs.to_string());
        run.request("1970-01-01T00:00:00Z", None);

        let (code, output) = run.go(&[], &[("OPS_REQUEST_ID", REQUEST)]);
        assert_eq!(code, 1, "{output}");
        assert!(
            output.contains("FAILED before selecting a publish"),
            "{output}"
        );
        assert_eq!(run.writes(), "");
        assert_eq!(check_run_reads(&run), 0);
    }
}

#[test]
fn a_request_for_a_publish_that_is_not_waiting_does_not_read_another_one() {
    let run = Run::new("link-no-longer-waits", open_pr_done());
    run.request("1970-01-01T00:00:00Z", Some(SECOND_JOB));
    let (code, output) = run.go(&[], &[("OPS_REQUEST_ID", REQUEST)]);
    assert_eq!(code, 0, "{output}");
    assert!(output.contains(SECOND_JOB), "{output}");
    assert_eq!(run.writes(), "");
    assert_eq!(check_run_reads(&run), 0);
}

/// The edge key the answer rule follows from a closed request to the
/// publish packet — its `link` arg, off its file, never retyped.
fn rule_link() -> String {
    let path = dispatcher_rules_dir().join(format!("{RULE}.toml"));
    let doc: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let src = doc["rule"][0]["do"][0]["args"]["link"]
        .as_str()
        .expect("link")
        .to_string();
    src.trim_matches('"').to_string()
}

/// A CLOCK-SPAWNED READ NAMES THE PACKET IT READ (backlog fd808d90,
/// measured 2026-09-27). `reread-publish-pr-every-15-minutes` files this
/// verb from a timer, whose firing names no packet, so its requests
/// carried no `for_publish` — and the answer rule follows only that
/// edge. Eight re-reads of publish 8d7a3507 exited 2 on this very
/// refusal between 14:00Z and 15:45Z, each closed `answered`, and none
/// reached the read-checks step or filed an alert. The verb is the one
/// party that knows which packet it read, so it writes the edge onto
/// its own request the moment it has chosen the packet — before any
/// refusal — and the answer rule then troubles the step on a refusal
/// as it does for the step-ready rule's requests.
#[test]
fn a_run_names_the_packet_it_read_on_its_own_request_before_it_refuses() {
    let run = Run::new("names-its-packet", serde_json::json!({"pr_url": PR_URL}));
    run.request("1970-01-01T00:00:00Z", None);
    let (code, text) = run.go(&[], &[("OPS_REQUEST_ID", REQUEST)]);
    assert_eq!(code, 2, "{text}");
    assert!(text.contains("REFUSED"), "{text}");
    let writes = run.writes();
    let lines: Vec<&str> = writes.lines().filter(|l| !l.is_empty()).collect();
    let edge = serde_json::json!({ rule_link(): JOB }).to_string();
    assert_eq!(
        lines,
        vec![
            format!("PATCH http://jobs.invalid/api/jobs/{REQUEST}/metadata").as_str(),
            edge.as_str(),
        ],
        "the one write is the edge the answer rule follows, on the request itself"
    );
    assert!(
        text.contains(&format!("names publish {JOB}")),
        "the run says which packet it named:\n{text}"
    );

    // A hand run carries no request id, so it can inspect the waiting
    // step without adding an edge to an ops request.
    let hand = Run::new("names-no-packet", serde_json::json!({"pr_url": PR_URL}));
    let (code, text) = hand.go(&[], &[]);
    assert_eq!(code, 2, "{text}");
    assert_eq!(hand.writes(), "");
}

#[test]
fn a_malformed_request_id_refuses_before_any_remote_call() {
    let run = Run::new("bad-request-id", open_pr_done());
    run.route_pr239_complete();
    let (code, output) = run.go(&[], &[("OPS_REQUEST_ID", "0000000e"), NO_CEILING]);
    assert_eq!(code, 1, "{output}");
    assert!(
        output.contains("FAILED before selecting a publish"),
        "{output}"
    );
    assert!(run.calls().is_empty(), "{:?}", run.calls());
    assert_eq!(run.writes(), "");
}

/// The happy path names it too, FIRST — before the reading and the
/// step, so the edge is on the request whatever the run goes on to do.
#[test]
fn a_completed_read_names_its_packet_before_it_writes_the_reading() {
    let run = Run::new("names-then-reads", open_pr_done());
    run.request("1970-01-01T00:00:00Z", None);
    run.route_pr239_complete();
    let (code, text) = run.go(&[], &[("OPS_REQUEST_ID", REQUEST), NO_CEILING]);
    assert_eq!(code, 0, "{text}");
    let writes = run.writes();
    let first = writes.lines().next().unwrap_or("");
    assert_eq!(
        first,
        format!("PATCH http://jobs.invalid/api/jobs/{REQUEST}/metadata"),
        "the edge is the first write:\n{writes}"
    );
    assert_eq!(run.step_put()["status"], "completed");
}

/// WHAT BECAME OF A PUBLISH PR, ASKED ON EVERY RUN (backlog 663589cd,
/// David 2026-09-26: "I closed the PR because it was red ... Not sure why
/// the alarm would stay going off this whole time"). Only the daily
/// --measure asked GitHub, so the region alarmed on #244 for 22 hours
/// after its close. The re-read rule files this verb every fifteen
/// minutes, and every run now asks — even with no reading waiting.
fn a_closed_packet_whose_pr_is_standing(judge_verdict: &str) -> serde_json::Value {
    serde_json::json!({"total": 1, "data": [{
        "id": JOB, "title": "publish to github", "status": "closed",
        "metadata": {"pr_state": {"pr_url": PR_URL, "state": "open", "merged": false,
                                  "read_at": "2026-09-19T00:00:55Z"}},
        "steps": [
            {"id": "00000000-0000-0000-0000-0000000000bb", "spec_slug": "open-pr",
             "status": "completed", "completed_at": PR_OPENED_AT, "metadata": open_pr_done()},
            {"id": STEP, "spec_slug": "read-checks", "status": "completed",
             "metadata": {"conclusion": "failure", "alerts": "1", "rules": "1"}},
            {"id": "00000000-0000-0000-0000-0000000000dd", "spec_slug": "judge-checks",
             "status": "completed",
             "metadata": {"verdict": judge_verdict, "dispositions": [
                 {"rule": MIRROR_GATE, "disposition": judge_verdict, "reason": "filed"}]}}
        ]
    }]})
}

/// The `pr_state` the pass PATCHed onto the packet.
fn pr_state_written(run: &Run) -> serde_json::Value {
    let writes = run.writes();
    let body = writes
        .lines()
        .skip_while(|l| {
            !l.starts_with(&format!(
                "PATCH http://jobs.invalid/api/jobs/{JOB}/metadata"
            ))
        })
        .nth(1)
        .unwrap_or_else(|| panic!("no metadata PATCH on the packet; writes:\n{writes}"));
    let v: serde_json::Value = serde_json::from_str(body).unwrap();
    v["pr_state"].clone()
}

#[test]
fn every_run_reads_a_standing_prs_state_and_its_checks_now() {
    let run = Run::new("pr-state-open", open_pr_done());
    write_file(
        &run.root.join("jobs.json"),
        &a_closed_packet_whose_pr_is_standing("real").to_string(),
    );
    let pull = run.root.join("pull-239-open.json");
    write_file(
        &pull,
        &serde_json::json!({"number": 239, "state": "open", "merged": false,
                            "merged_at": null, "closed_at": null, "head": {"sha": HEAD}})
        .to_string(),
    );
    run.route("/pulls/239", &pull);
    let checks = run.root.join("check-runs-gate-failed.json");
    write_file(
        &checks,
        &pr239_with_a_clean_scan_and_the_gate("failure").to_string(),
    );
    run.route(&format!("/commits/{HEAD}/check-runs"), &checks);

    let (code, text) = run.go(&[], &[]);
    assert_eq!(
        code, 0,
        "no reading waits, so the run ends nothing to do: {text}"
    );
    assert!(text.contains("nothing to do"), "{text}");
    let st = pr_state_written(&run);
    assert_eq!(st["pr_url"], PR_URL, "{st}");
    assert_eq!(st["state"], "open", "{st}");
    assert_eq!(st["read_by"], "read-publish-checks", "{st}");
    assert_eq!(st["checks"], "failure", "GitHub's checks NOW: {st}");
    assert_eq!(
        st["failing"],
        format!("{MIRROR_GATE}: failure"),
        "what failed, by name: {st}"
    );
    assert!(st.get("unmerged_reason").is_none(), "{st}");
}

#[test]
fn standing_pr_uses_retained_gate_names_only_for_the_same_check_run() {
    for (case, evidence_head, evidence_url, evidence_id, evidence_count, detailed) in [
        ("matched", HEAD, PR_URL, 1, 2, true),
        ("other-head", HEAD_245, PR_URL, 1, 2, false),
        ("other-pr", HEAD, PR_URL_245, 1, 2, false),
        ("rerun", HEAD, PR_URL, 2, 2, false),
        ("count-mismatch", HEAD, PR_URL, 1, 3, false),
    ] {
        let run = Run::new(case, open_pr_done());
        let mut jobs = a_closed_packet_whose_pr_is_standing("real");
        jobs["data"][0]["metadata"]["code_scanning"] = serde_json::json!({
            "head": evidence_head,
            "pr_url": evidence_url,
            "failing": [{"name": MIRROR_GATE, "conclusion": "failure",
                         "failed_checks": [{"name": "web unit"}, {"name": "test"}]}],
        });
        jobs["data"][0]["metadata"]["failing_annotations"] = serde_json::json!([{
            "check": MIRROR_GATE, "id": evidence_id, "conclusion": "failure",
            "declared": evidence_count, "read": 2,
        }]);
        write_file(&run.root.join("jobs.json"), &jobs.to_string());
        let pull = run.root.join("pull-open.json");
        write_file(
            &pull,
            &serde_json::json!({"number": 239, "state": "open", "head": {"sha": HEAD}}).to_string(),
        );
        run.route("/pulls/239", &pull);
        let checks = run.root.join("failed-checks.json");
        let mut reply = pr239_with_a_clean_scan_and_the_gate("failure");
        let gate = reply["check_runs"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|check| check["name"] == MIRROR_GATE)
            .unwrap();
        gate["output"]["annotations_count"] = serde_json::json!(2);
        write_file(&checks, &reply.to_string());
        run.route(&format!("/commits/{HEAD}/check-runs"), &checks);

        let (code, text) = run.go(&[], &[]);
        assert_eq!(code, 0, "{case}: {text}");
        let state = pr_state_written(&run);
        assert_eq!(state["checks"], "failure", "{case}: {state}");
        let expected = if detailed {
            format!("{MIRROR_GATE}: failure (failed: web unit, test)")
        } else {
            format!("{MIRROR_GATE}: failure")
        };
        assert_eq!(state["failing"], expected, "{case}: {state}");
        assert!(!run.log().contains("/annotations"), "{case}: {}", run.log());
    }
}

#[test]
fn a_pr_closed_without_a_merge_is_recorded_with_its_reason() {
    let run = Run::new("pr-state-closed", open_pr_done());
    write_file(
        &run.root.join("jobs.json"),
        &a_closed_packet_whose_pr_is_standing("real").to_string(),
    );
    let pull = run.root.join("pull-239-closed.json");
    write_file(
        &pull,
        &serde_json::json!({"number": 239, "state": "closed", "merged": false,
                            "merged_at": null, "closed_at": "2026-09-26T22:40:00Z",
                            "head": {"sha": HEAD}})
        .to_string(),
    );
    run.route("/pulls/239", &pull);

    let (code, text) = run.go(&[], &[]);
    assert_eq!(code, 0, "{text}");
    let st = pr_state_written(&run);
    assert_eq!(st["state"], "closed", "{st}");
    assert_eq!(st["merged"], false, "{st}");
    let reason = st["unmerged_reason"].as_str().unwrap_or("");
    assert!(
        reason.contains("judged real") && reason.contains(MIRROR_GATE),
        "the reason the record holds: {st}"
    );
    assert!(
        !run.log().contains("check-runs"),
        "a closed PR's checks are not asked:\n{}",
        run.log()
    );

    // Judged noise and closed anyway: SAID, never a reason invented.
    let run = Run::new("pr-state-closed-noise", open_pr_done());
    let mut packet = a_closed_packet_whose_pr_is_standing("noise");
    packet["data"][0]["steps"][1]["metadata"]["conclusion"] = serde_json::json!("success");
    write_file(&run.root.join("jobs.json"), &packet.to_string());
    run.route("/pulls/239", &pull);
    let (code, text) = run.go(&[], &[]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(
        pr_state_written(&run)["unmerged_reason"],
        "closed on GitHub without a merge; nothing on the record says why"
    );
}

#[test]
fn no_packet_waiting_for_its_reading_is_nothing_to_do() {
    let run = Run::new("nothing", open_pr_done());
    let jobs = run.root.join("none.json");
    write_file(&jobs, r#"{"total": 0, "data": []}"#);
    // Routes are first-match and `new` routed the packet on the
    // jobs.invalid host, so this case reads a jobs API of its own.
    run.route("none.invalid/api/jobs?kind=publish-to-github", &jobs);
    let (code, text) = run.go(&[], &[("BOSS_JOBS_URL", "http://none.invalid")]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("nothing to do"), "{text}");
    assert_eq!(run.writes(), "");
}

#[test]
fn check_asks_for_tools_and_addresses_and_touches_no_network() {
    let run = Run::new("check", open_pr_done());
    let (code, text) = run.go(&["--check"], &[]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("--check ok"), "{text}");
    assert!(
        text.contains("fixture-upstream/mirror"),
        "the check names the mirror it would read:\n{text}"
    );
    assert_eq!(run.log(), "", "--check made no request");
    assert_eq!(run.writes(), "");
}

/// The most the forge's SERIAL ops-runner may be held by one reading.
/// A reading is a handful of GETs — the jobs list, each standing PR's
/// state, the check-runs, at most ten annotation pages — seconds, not
/// minutes. Until backlog b81ff4ca the verb waited in-verb for the scan
/// and declared 1800 s, and one run held the runner 786 s while eight
/// requests queued (2026-09-28).
const MAX_HOLD_SECONDS: u64 = 120;

/// The verb file: serves the forge, reads the script in the tree, admits
/// only the literal `--check`, and holds the serial runner no longer
/// than one reading takes — the runner's kill is the bound on a hung
/// GET, and the script itself never sleeps.
#[test]
fn the_verb_file_serves_the_forge_and_holds_the_runner_for_one_reading() {
    let path = repo_root().join("infra/ops/verbs/read-publish-checks.json");
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(v["hosts"], serde_json::json!(["forge"]));
    assert_eq!(v["argv"][0], SCRIPT);
    assert_eq!(v["params"][0]["one_of"], serde_json::json!(["--check"]));
    assert_eq!(v["params"][0]["optional"], true);
    let timeout = v["timeout"].as_u64().expect("a timeout");
    assert!(
        timeout <= MAX_HOLD_SECONDS,
        "verb timeout {timeout}s holds the forge's serial runner past one reading ({MAX_HOLD_SECONDS}s)"
    );
    let script = std::fs::read_to_string(repo_root().join(SCRIPT)).unwrap();
    let sleeps: Vec<&str> = script
        .lines()
        .filter(|l| {
            let l = l.trim_start();
            !l.starts_with('#') && l.split_whitespace().any(|w| w == "sleep")
        })
        .collect();
    assert!(
        sleeps.is_empty(),
        "the verb takes one reading and never waits inside the runner; it sleeps at:\n{}",
        sleeps.join("\n")
    );
}
