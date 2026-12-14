//! `infra/ops/grant-lifecycle-observer.sh`: the ops runner's half of an
//! observer grant — it renders the plan the platform owner's passkey
//! signs, and once he has, files that grant at the jobs API's grant door
//! naming the request it rides, and reads it back (design 38d4db5b Q2,
//! answered as proposed by David 2026-12-08 14:47Z; backlog 7bfa8db1).
//!
//! WHAT IS PINNED. The plan is the request's own words and the request
//! id, byte-stable, hashed on stderr as the runner reads it; a request in
//! any other shape — another adapter's observer, an adapter no credential
//! could present, no request id — renders nothing; a plan that moved since
//! it was signed files nothing; the one write is `POST
//! /api/jobs/observer-grants` with exactly `{adapter, approval}`, the
//! approval being `OPS_REQUEST_ID`, signed as the runner's account; and
//! the verb's declared `effect` matches only the line printed after a
//! later POST read the standing grant back as `already-granted` — the
//! third, when the second was the one that granted (review c11b4f56 F1).
//!
//! The jobs API is a stub `curl` here; the door's own judgement of the
//! approval runs against a private TestDb in boss-jobs
//! (`root_invocation::observer::http`).

use boss_testing::{repo_root, scratch_dir, write_exec, write_file};
use std::path::PathBuf;
use std::process::{Command, Output};

const SCRIPT: &str = "infra/ops/grant-lifecycle-observer.sh";
const VERB: &str = "infra/ops/verbs/grant-lifecycle-observer.json";
const ADAPTER: &str = "factory-loop";
const OBSERVER: &str = "automation:observer:factory-loop";
const REQUEST: &str = "5eed0000-1111-4222-8333-444455556666";

fn has(tool: &str) -> bool {
    Command::new("sh")
        .args(["-c", &format!("command -v {tool} >/dev/null 2>&1")])
        .status()
        .is_ok_and(|s| s.success())
}

/// jq and sha256sum are on the gate image and the hosts; a box without
/// them skips loudly rather than passing.
fn tools() -> bool {
    for t in ["jq", "sha256sum", "bash"] {
        if !has(t) {
            eprintln!(
                "grant_lifecycle_observer_sh: SKIPPED — no {t} on this box; the gate image has it"
            );
            return false;
        }
    }
    true
}

/// The stub curl: the N-th call answers `$STUB_ANSWERS/<N>.code` as the
/// `-w '%{http_code}'` text and `<N>.body` into the `-o` file; a missing
/// code file is a system of record that did not answer (exit 7). Each
/// call logs its method, URL, `x-boss-user` and body.
const CURL_STUB: &str = r#"#!/bin/sh
n=$(( $(cat "$STUB_ANSWERS/count" 2>/dev/null || echo 0) + 1 ))
echo "$n" > "$STUB_ANSWERS/count"
url=""; out=""; method=GET; user=""; body=""; prev=""
for a in "$@"; do
  case "$prev" in
    -o) out="$a" ;;
    -X) method="$a" ;;
    -H) case "$a" in "x-boss-user: "*) user="${a#x-boss-user: }" ;; esac ;;
    --data-binary) body=$(cat "${a#@}") ;;
  esac
  case "$a" in http://*|https://*) url="$a" ;; esac
  prev="$a"
done
printf '%s %s %s %s\n' "$method" "$url" "$user" "$body" >> "$STUB_LOG"
[ -r "$STUB_ANSWERS/$n.code" ] || { echo "curl: (7) Failed to connect (stub)" >&2; exit 7; }
[ -n "$out" ] && cp "$STUB_ANSWERS/$n.body" "$out"
cat "$STUB_ANSWERS/$n.code"
exit 0
"#;

struct Host {
    root: PathBuf,
    bin: PathBuf,
    answers: PathBuf,
    log: PathBuf,
}

impl Host {
    fn new(name: &str) -> Self {
        let root = scratch_dir(&format!("grant-lifecycle-observer-{name}"));
        let bin = root.join("bin");
        let answers = root.join("answers");
        for d in [&bin, &answers] {
            std::fs::create_dir_all(d).unwrap();
        }
        write_exec(&bin.join("curl"), CURL_STUB);
        Self {
            log: root.join("curl.log"),
            root,
            bin,
            answers,
        }
    }

    /// The `n`-th call's answer: an HTTP status and its JSON body.
    fn answer(&self, n: usize, code: u16, body: &str) {
        write_file(&self.answers.join(format!("{n}.code")), &code.to_string());
        write_file(&self.answers.join(format!("{n}.body")), body);
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn run(&self, args: &[&str], request: Option<&str>) -> Output {
        let mut cmd = Command::new("bash");
        cmd.arg(repo_root().join(SCRIPT))
            .args(args)
            .env_clear()
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.bin.display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            )
            .env("STUB_ANSWERS", &self.answers)
            .env("STUB_LOG", &self.log)
            .env("BOSS_JOBS_URL", "http://127.0.0.1:7900")
            // Hermetic: no host's sor.env and no host's machine token.
            .env("BOSS_SOR_ENV", self.root.join("absent-sor.env"))
            .env("BOSS_MACHINE_TOKEN_DIR", self.root.join("absent-token"))
            .env("BOSS_ACTOR", "automation:ops-runner")
            .env("TMPDIR", &self.root);
        if let Some(r) = request {
            cmd.env("OPS_REQUEST_ID", r);
        }
        cmd.output().expect("bash runs")
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn sha256(bytes: &[u8]) -> String {
    let dir = scratch_dir("grant-lifecycle-observer-sha");
    let f = dir.join("plan");
    std::fs::write(&f, bytes).unwrap();
    let out = Command::new("sha256sum").arg(&f).output().unwrap();
    text(&out.stdout).chars().take(64).collect()
}

/// The plan a request renders: (exit, stdout, its declared hash).
fn plan(h: &Host, adapter: &str, observer: &str, request: &str) -> (i32, String, String) {
    let out = h.run(&["--plan", adapter, observer], Some(request));
    let stderr = text(&out.stderr);
    let said = stderr
        .lines()
        .filter_map(|l| l.strip_prefix("plan-sha256: "))
        .next_back()
        .unwrap_or_default()
        .to_string();
    (out.status.code().unwrap_or(-1), text(&out.stdout), said)
}

/// The verb file's `effect`, judged by jq's `test` as the runner judges it.
fn effect_matches(line: &str) -> bool {
    let spec: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(repo_root().join(VERB)).unwrap()).unwrap();
    let re = spec["effect"]
        .as_str()
        .expect("the verb declares an effect");
    let args = ["-n", "--arg", "re", re, "--arg", "l", line];
    let out = Command::new("jq")
        .args(args)
        .arg("$l | test($re)")
        .output()
        .expect("jq runs");
    assert!(out.status.success(), "{}", text(&out.stderr));
    text(&out.stdout).trim() == "true"
}

#[test]
fn the_plan_is_the_request_byte_stable_and_reads_nothing() {
    if !tools() {
        return;
    }
    let h = Host::new("plan");
    let (rc, first, said) = plan(&h, ADAPTER, OBSERVER, REQUEST);
    assert_eq!(rc, 0, "{first}");
    for word in [ADAPTER, OBSERVER, REQUEST, "/api/jobs/observer-grants"] {
        assert!(
            first.contains(word),
            "the plan does not name {word}:\n{first}"
        );
    }
    assert_eq!(
        said,
        sha256(first.as_bytes()),
        "plan-sha256 is the stdout's own hash"
    );
    let (_, again, said_again) = plan(&h, ADAPTER, OBSERVER, REQUEST);
    assert_eq!(again, first, "two renders of one request differ");
    assert_eq!(said_again, said);
    // The request id is in the bytes: another request is another plan.
    let other_request = "0be00000-1111-4222-8333-444455556666";
    let (_, other, other_said) = plan(&h, ADAPTER, OBSERVER, other_request);
    assert_ne!(other_said, said, "{other}");
    assert!(
        h.calls().is_empty(),
        "the plan read the jobs API: {:?}",
        h.calls()
    );
}

#[test]
fn a_request_in_any_other_shape_renders_no_plan() {
    if !tools() {
        return;
    }
    let h = Host::new("shape");
    for (adapter, observer, request) in [
        (
            ADAPTER,
            "automation:observer:app-conversation",
            Some(REQUEST),
        ),
        (ADAPTER, "agent-claude-b", Some(REQUEST)),
        (
            "Factory-loop",
            "automation:observer:Factory-loop",
            Some(REQUEST),
        ),
        ("-loop", "automation:observer:-loop", Some(REQUEST)),
        (ADAPTER, OBSERVER, None),
        (ADAPTER, OBSERVER, Some("not-a-request")),
    ] {
        let out = h.run(&["--plan", adapter, observer], request);
        assert_eq!(
            out.status.code(),
            Some(78),
            "{adapter} {observer} {request:?}: {}",
            text(&out.stderr)
        );
        assert!(
            out.stdout.is_empty(),
            "{adapter} {observer}: rendered a plan"
        );
        assert!(
            text(&out.stderr).contains("REFUSED"),
            "{}",
            text(&out.stderr)
        );
    }
    assert!(h.calls().is_empty(), "{:?}", h.calls());
}

#[test]
fn a_plan_that_moved_since_it_was_signed_files_nothing() {
    if !tools() {
        return;
    }
    let h = Host::new("moved");
    let out = h.run(&[ADAPTER, OBSERVER, &"0".repeat(64)], Some(REQUEST));
    assert_eq!(out.status.code(), Some(78), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains("not the approved"),
        "{}",
        text(&out.stderr)
    );
    assert!(
        h.calls().is_empty(),
        "a moved plan reached the door: {:?}",
        h.calls()
    );
}

#[test]
fn the_signed_plan_files_the_grant_and_reads_it_back() {
    if !tools() {
        return;
    }
    let h = Host::new("granted");
    let (_, _, signed) = plan(&h, ADAPTER, OBSERVER, REQUEST);
    h.answer(
        1,
        201,
        &format!(
            r#"{{"outcome":"granted","observer":"{OBSERVER}","adapters":["{ADAPTER}"],"approval":"{REQUEST}","approved_by":["emp-david"]}}"#
        ),
    );
    h.answer(
        2,
        200,
        &format!(
            r#"{{"outcome":"already-granted","observer":"{OBSERVER}","adapters":["{ADAPTER}"],"approval":"{REQUEST}","approved_by":null}}"#
        ),
    );
    let out = h.run(&[ADAPTER, OBSERVER, &signed], Some(REQUEST));
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "{stdout}{stderr}");
    let calls = h.calls();
    assert_eq!(calls.len(), 2, "one grant and one read-back: {calls:?}");
    for call in &calls {
        // `<method> <url> <x-boss-user JSON> <body JSON>`: the body is last.
        let (head, body) = call.rsplit_once(" {").expect("a body");
        assert!(
            head.starts_with("POST http://127.0.0.1:7900/api/jobs/observer-grants "),
            "{call}"
        );
        assert!(head.contains(r#""id":"automation:ops-runner""#), "{call}");
        let body: serde_json::Value = serde_json::from_str(&format!("{{{body}")).unwrap();
        assert_eq!(
            body,
            serde_json::json!({"adapter": ADAPTER, "approval": REQUEST}),
            "the body chooses the adapter and its approval and nothing else"
        );
    }
    let last = stdout.lines().last().unwrap_or_default();
    assert!(effect_matches(last), "the effect line: {last:?}\n{stdout}");
    assert!(last.contains("approved by emp-david"), "{last}");
    // Nothing printed before the read-back passes for the effect.
    for line in stdout.lines().rev().skip(1) {
        assert!(!effect_matches(line), "{line:?} reads as the effect");
    }
    for line in stderr.lines() {
        assert!(!effect_matches(line), "{line:?} reads as the effect");
    }
}

/// The door's 201 for this grant, and its 200 for the standing row.
fn granted() -> String {
    format!(
        r#"{{"outcome":"granted","observer":"{OBSERVER}","adapters":["{ADAPTER}"],"approval":"{REQUEST}","approved_by":["emp-david"]}}"#
    )
}
fn already_granted() -> String {
    format!(
        r#"{{"outcome":"already-granted","observer":"{OBSERVER}","adapters":["{ADAPTER}"],"approval":"{REQUEST}","approved_by":null}}"#
    )
}

/// Review c11b4f56 F1: the first POST never reached the door, so the
/// reconciling POST is the one that grants and answers 201 `granted`. That
/// is an authorized, committed grant, and it used to exit 1 with no effect
/// line because only a 200 `already-granted` was read as proof. The
/// creation is now read back once more, and only that standing read prints
/// the effect; a creation the third POST cannot read back still fails, but
/// names the 201 that created it (builder rule 21.7). The 201-then-200
/// control is `the_signed_plan_files_the_grant_and_reads_it_back` above.
#[test]
fn a_grant_the_reconciling_post_creates_is_read_back_before_its_effect() {
    if !tools() {
        return;
    }
    let h = Host::new("lost-then-201");
    let (_, _, signed) = plan(&h, ADAPTER, OBSERVER, REQUEST);
    h.answer(2, 201, &granted());
    h.answer(3, 200, &already_granted());
    let out = h.run(&[ADAPTER, OBSERVER, &signed], Some(REQUEST));
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "{stdout}{stderr}");
    assert_eq!(
        h.calls().len(),
        3,
        "a lost grant, the POST that granted, and its read-back: {:?}",
        h.calls()
    );
    let last = stdout.lines().last().unwrap_or_default();
    assert!(effect_matches(last), "the effect line: {last:?}\n{stdout}");
    assert!(last.contains("nothing, transport exit 7"), "{last}");
    assert!(
        stdout.contains("HTTP 201 granted, approved by emp-david"),
        "the POST that granted is named: {stdout}"
    );
    for line in stdout.lines().rev().skip(1).chain(stderr.lines()) {
        assert!(!effect_matches(line), "{line:?} reads as the effect");
    }

    // The creation is acknowledged and its read-back is lost: no effect,
    // and the failure says the door answered 201 granted.
    let h = Host::new("lost-then-201-then-lost");
    h.answer(2, 201, &granted());
    let out = h.run(&[ADAPTER, OBSERVER, &signed], Some(REQUEST));
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(1), "{stdout}{stderr}");
    assert_eq!(h.calls().len(), 3, "{:?}", h.calls());
    assert!(stderr.contains("NOT proven"), "{stderr}");
    assert!(
        stderr.contains("HTTP 201 granted, approved by emp-david"),
        "the failure names the creation it could not read back: {stderr}"
    );
    for line in stdout.lines().chain(stderr.lines()) {
        assert!(!effect_matches(line), "{line:?} reads as the effect");
    }
}

/// Review c11b4f56: the door answers 503 for two different things — a
/// refusal (`refused`, nothing was granted) and an unacknowledged commit
/// (`unknown`, grant again to learn). Only the second is reconciled.
#[test]
fn a_503_refusal_is_a_refusal_and_a_503_unknown_is_reconciled() {
    if !tools() {
        return;
    }
    let h = Host::new("503-refused");
    let (_, _, signed) = plan(&h, ADAPTER, OBSERVER, REQUEST);
    h.answer(
        1,
        503,
        r#"{"outcome":"refused","why":"the grant registry could not be written; nothing was granted"}"#,
    );
    let out = h.run(&[ADAPTER, OBSERVER, &signed], Some(REQUEST));
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(1), "{stdout}{stderr}");
    assert!(stderr.contains("nothing was granted"), "{stderr}");
    assert_eq!(
        h.calls().len(),
        1,
        "the door's refusal is not posted again: {:?}",
        h.calls()
    );

    let h = Host::new("503-unknown");
    h.answer(
        1,
        503,
        r#"{"outcome":"unknown","why":"the commit was not acknowledged; grant again: already-granted means it landed"}"#,
    );
    h.answer(2, 200, &already_granted());
    let out = h.run(&[ADAPTER, OBSERVER, &signed], Some(REQUEST));
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}{}", text(&out.stderr));
    assert_eq!(h.calls().len(), 2, "{:?}", h.calls());
    let last = stdout.lines().last().unwrap_or_default();
    assert!(effect_matches(last), "{last:?}");
}

/// Review c11b4f56 F2: a read-back that is not the standing row names its
/// answer once — `HTTP 201 granted`, never `HTTP 201201`.
#[test]
fn a_failed_read_back_names_its_answer_once() {
    if !tools() {
        return;
    }
    let h = Host::new("201-then-201");
    let (_, _, signed) = plan(&h, ADAPTER, OBSERVER, REQUEST);
    h.answer(1, 201, &granted());
    h.answer(2, 201, &granted());
    let out = h.run(&[ADAPTER, OBSERVER, &signed], Some(REQUEST));
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(1), "{stdout}{stderr}");
    assert!(stderr.contains("NOT proven"), "{stderr}");
    assert!(
        stderr.contains("reading it back answered HTTP 201 granted"),
        "{stderr}"
    );
    assert!(!stderr.contains("201201"), "{stderr}");
    for line in stdout.lines().chain(stderr.lines()) {
        assert!(!effect_matches(line), "{line:?} reads as the effect");
    }
}

#[test]
fn a_refused_grant_fails_with_the_doors_words_and_no_effect() {
    if !tools() {
        return;
    }
    let h = Host::new("refused");
    let (_, _, signed) = plan(&h, ADAPTER, OBSERVER, REQUEST);
    h.answer(
        1,
        403,
        r#"{"outcome":"refused","why":"approval 5eed0000 was already spent granting automation:observer:x"}"#,
    );
    let out = h.run(&[ADAPTER, OBSERVER, &signed], Some(REQUEST));
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(1), "{stdout}{stderr}");
    assert!(stderr.contains("already spent"), "{stderr}");
    assert!(stderr.contains("FAILED"), "{stderr}");
    assert_eq!(
        h.calls().len(),
        1,
        "a refusal is not read back: {:?}",
        h.calls()
    );
    for line in stdout.lines().chain(stderr.lines()) {
        assert!(!effect_matches(line), "{line:?} reads as the effect");
    }
}

#[test]
fn an_unanswered_grant_is_judged_by_its_read_back() {
    if !tools() {
        return;
    }
    // No answer to the grant: it may or may not have landed, and the
    // read-back says which.
    let h = Host::new("landed");
    let (_, _, signed) = plan(&h, ADAPTER, OBSERVER, REQUEST);
    h.answer(
        2,
        200,
        &format!(
            r#"{{"outcome":"already-granted","observer":"{OBSERVER}","adapters":["{ADAPTER}"]}}"#
        ),
    );
    let out = h.run(&[ADAPTER, OBSERVER, &signed], Some(REQUEST));
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}{}", text(&out.stderr));
    let last = stdout.lines().last().unwrap_or_default();
    assert!(effect_matches(last), "{last:?}");
    assert!(last.contains("nothing, transport exit 7"), "{last}");

    // A read-back that does not find the grant standing proves nothing.
    let h = Host::new("unproven");
    h.answer(
        2,
        403,
        r#"{"outcome":"refused","why":"approval 5eed0000 was already spent granting an earlier grant"}"#,
    );
    let out = h.run(&[ADAPTER, OBSERVER, &signed], Some(REQUEST));
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(1), "{stdout}{stderr}");
    assert!(stderr.contains("NOT proven"), "{stderr}");
    for line in stdout.lines().chain(stderr.lines()) {
        assert!(!effect_matches(line), "{line:?} reads as the effect");
    }
}
