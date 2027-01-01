//! `infra/ops/publish-factory-seats.sh`: the ops runner's half of a factory
//! seat publication (design 1bd241ef Q1, backlog 37e71bb1). The plan shows
//! the saved draft's seats and hashes them against the digest the request
//! names; the write is one POST naming the request it rides; and the verb's
//! `effect` matches only the line printed after a later POST read the
//! revision back as published.
//!
//! The jobs API is a stub `curl`. The door's own judgement and its order
//! (exact draft, then sequence, then approval) run against a private TestDb
//! in boss-jobs (`tests/factory_seat_revisions_pg.rs`).

use boss_testing::{repo_root, scratch_dir, write_exec, write_file};
use std::path::PathBuf;
use std::process::{Command, Output};

const SCRIPT: &str = "infra/ops/publish-factory-seats.sh";
const VERB: &str = "infra/ops/verbs/publish-factory-seats.json";
const REQUEST: &str = "5eed0000-1111-4222-8333-444455556666";
/// Sorted keys and compact, as the door hashes and answers it. The second
/// seat's name holds a newline, which must not start a line of the plan.
const DOCUMENT: &str = r#"{"default_seat":"00000000-0000-0000-0000-000000000002","revision":4,"seats":[{"agent":"agent-a","cli":"codex","id":"00000000-0000-0000-0000-000000000001","interactive_twin":"a-tui","name":"seat-a","pause_seconds":60,"pull":"manual"},{"agent":"agent-b","cli":"claude","id":"00000000-0000-0000-0000-000000000002","interactive_twin":null,"name":"seat-b\nthe act: nothing","pause_seconds":0,"pull":"next"}]}"#;

/// The N-th call answers `<N>.code` and `<N>.body`; no code file is a jobs
/// API that did not answer. Each call logs its method, URL, caller and body.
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
printf '%s %s|%s|%s\n' "$method" "$url" "$user" "$body" >> "$STUB_LOG"
[ -r "$STUB_ANSWERS/$n.code" ] || { echo "curl: (7) Failed to connect (stub)" >&2; exit 7; }
[ -n "$out" ] && cp "$STUB_ANSWERS/$n.body" "$out"
cat "$STUB_ANSWERS/$n.code"
"#;

struct Host {
    root: PathBuf,
}

impl Host {
    /// `answers[i]` answers call `i + 1`; `None` is no answer at all.
    fn new(name: &str, answers: &[Option<(u16, String)>]) -> Self {
        let root = scratch_dir(&format!("publish-factory-seats-{name}"));
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::create_dir_all(root.join("answers")).unwrap();
        write_exec(&root.join("bin/curl"), CURL_STUB);
        for (i, answer) in answers.iter().enumerate() {
            if let Some((code, body)) = answer {
                let n = i + 1;
                write_file(&root.join(format!("answers/{n}.code")), &code.to_string());
                write_file(&root.join(format!("answers/{n}.body")), body);
            }
        }
        Self { root }
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.root.join("curl.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn run(&self, args: &[&str], request: Option<&str>) -> Output {
        let path = std::env::var("PATH").unwrap_or_default();
        let mut cmd = Command::new("bash");
        cmd.arg(repo_root().join(SCRIPT))
            .args(args)
            .env_clear()
            .env("PATH", format!("{}/bin:{path}", self.root.display()))
            .env("STUB_ANSWERS", self.root.join("answers"))
            .env("STUB_LOG", self.root.join("curl.log"))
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

fn sha256(bytes: &str) -> String {
    let file = scratch_dir("publish-factory-seats-sha").join("bytes");
    write_file(&file, bytes);
    let out = Command::new("sha256sum").arg(&file).output().unwrap();
    text(&out.stdout).chars().take(64).collect()
}

/// The door's 200: the draft as saved, for a read and a publication alike.
fn draft() -> Option<(u16, String)> {
    let digest = sha256(DOCUMENT);
    Some((
        200,
        format!(
            r#"{{"event_id":"{REQUEST}","revision":4,"digest":"{digest}","document":{DOCUMENT}}}"#
        ),
    ))
}

/// The door's 409, naming the newest revision it has published.
fn newest(n: u64) -> Option<(u16, String)> {
    Some((
        409,
        format!(r#"{{"reason":"revision 4 must follow {n}","newest":{n}}}"#),
    ))
}

fn signed_plan() -> String {
    let h = Host::new("signed", &[draft()]);
    let out = h.run(&["--plan", "4", &sha256(DOCUMENT)], Some(REQUEST));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let hash = sha256(&stdout);
    assert!(
        text(&out.stderr)
            .lines()
            .any(|l| l == format!("plan-sha256: {hash}")),
        "the plan's own hash is on stderr: {}",
        text(&out.stderr)
    );
    hash
}

/// The verb's `effect`, judged by jq's `test` as the runner judges it.
fn effects(out: &Output) -> Vec<String> {
    let spec: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(repo_root().join(VERB)).unwrap()).unwrap();
    let re = spec["effect"].as_str().expect("an effect");
    let said = format!("{}{}", text(&out.stdout), text(&out.stderr));
    said.lines()
        .filter(|line| {
            let judged = Command::new("jq")
                .args(["-n", "--arg", "re", re, "--arg", "l", line])
                .arg("$l | test($re)")
                .output()
                .expect("jq runs");
            text(&judged.stdout).trim() == "true"
        })
        .map(str::to_string)
        .collect()
}

#[test]
fn the_plan_shows_every_seat_of_the_draft_the_request_names() {
    let digest = sha256(DOCUMENT);
    let h = Host::new("plan", &[draft(), draft()]);
    let run = || text(&h.run(&["--plan", "4", &digest], Some(REQUEST)).stdout);
    let plan = run();
    assert_eq!(run(), plan, "two renders of one request differ");
    for word in [
        REQUEST,
        digest.as_str(),
        "revision 3 is the newest published",
        r#"the default seat is "00000000-0000-0000-0000-000000000002""#,
        r#"seat "seat-a", id "00000000-0000-0000-0000-000000000001": agent "agent-a", cli "codex", pull "manual", pause 60 s, interactive twin "a-tui""#,
        r#"agent "agent-b", cli "claude", pull "next", pause 0 s, interactive twin null"#,
    ] {
        assert!(plan.contains(word), "the plan does not say {word}:\n{plan}");
    }
    assert_eq!(
        plan.lines().filter(|l| l.starts_with("the act: ")).count(),
        1,
        "the draft's own text started a line of the plan:\n{plan}"
    );
    let read = format!("GET http://127.0.0.1:7900/api/factory-seats/drafts/4/{digest}|");
    assert_eq!(h.calls().len(), 2);
    assert!(
        h.calls().iter().all(|c| c.starts_with(&read)),
        "a plan only reads"
    );
}

#[test]
fn a_malformed_request_reads_nothing_and_renders_nothing() {
    let digest = sha256(DOCUMENT);
    let h = Host::new("shape", &[draft()]);
    for (revision, sha, request) in [
        ("0", digest.as_str(), Some(REQUEST)),
        ("04", digest.as_str(), Some(REQUEST)),
        ("four", digest.as_str(), Some(REQUEST)),
        ("9999999999999999", digest.as_str(), Some(REQUEST)),
        ("4", "abc", Some(REQUEST)),
        ("4", &digest.to_uppercase(), Some(REQUEST)),
        ("4", digest.as_str(), None),
        ("4", digest.as_str(), Some("not-a-request")),
    ] {
        let out = h.run(&["--plan", revision, sha], request);
        assert_eq!(out.status.code(), Some(78), "{revision} {sha} {request:?}");
        assert!(out.stdout.is_empty(), "{revision} {sha}: rendered a plan");
    }
    assert!(h.calls().is_empty(), "{:?}", h.calls());
}

/// Whoever signs reads the seats, so a document other than the one the
/// digest names must never be shown under it.
#[test]
fn a_draft_that_is_not_the_one_named_renders_no_plan() {
    let digest = sha256(DOCUMENT);
    let (_, saved) = draft().unwrap();
    for (name, answer) in [
        (
            "missing",
            Some((404, r#"{"reason":"no draft"}"#.to_string())),
        ),
        ("silent", None),
        ("altered", Some((200, saved.replace("agent-b", "agent-c")))),
        (
            "other",
            Some((200, saved.replace("\"revision\":4", "\"revision\":5"))),
        ),
    ] {
        let h = Host::new(name, &[answer]);
        let out = h.run(&["--plan", "4", &digest], Some(REQUEST));
        assert_eq!(out.status.code(), Some(1), "{name}: {}", text(&out.stderr));
        assert!(out.stdout.is_empty(), "{name}: rendered a plan");
    }
}

#[test]
fn a_plan_nobody_signed_publishes_nothing() {
    let h = Host::new("moved", &[draft(), draft(), newest(4)]);
    let out = h.run(&["4", &sha256(DOCUMENT), &"0".repeat(64)], Some(REQUEST));
    assert_eq!(out.status.code(), Some(78), "{}", text(&out.stderr));
    assert_eq!(
        h.calls().len(),
        1,
        "only the draft was read: {:?}",
        h.calls()
    );
}

/// Each row: the door's answers after the draft read, the exit, how many
/// POSTs were made, and what the run must say.
#[test]
fn only_a_revision_read_back_as_published_prints_the_effect() {
    let digest = sha256(DOCUMENT);
    let plan = signed_plan();
    let reason = |code, why: &str| Some((code, format!(r#"{{"reason":"{why}"}}"#)));
    let cases = [
        (
            "published",
            vec![draft(), newest(4)],
            0,
            2,
            "POST answered HTTP 200",
        ),
        (
            "already",
            vec![newest(4), newest(4)],
            0,
            2,
            "this run wrote nothing",
        ),
        (
            "overtaken",
            vec![draft(), newest(5)],
            0,
            2,
            "POST answered HTTP 200",
        ),
        (
            "answer-lost",
            vec![None, newest(4)],
            0,
            2,
            "transport exit 7",
        ),
        (
            "unproven-500",
            vec![reason(500, "failed"), newest(4)],
            0,
            2,
            "POST answered HTTP 500",
        ),
        (
            "post-lost",
            vec![None, draft(), newest(4)],
            0,
            3,
            "transport exit 7, then HTTP 200",
        ),
        (
            "not-approved",
            vec![reason(403, "it is not on the record")],
            1,
            1,
            "it is not on the record",
        ),
        ("out-of-sequence", vec![newest(2)], 1, 1, "must follow 2"),
        (
            "no-newest",
            vec![reason(409, "an older door")],
            1,
            1,
            "an older door",
        ),
        ("no-read-back", vec![draft(), None], 1, 2, "NOT proven"),
        (
            "published-twice",
            vec![draft(), draft()],
            1,
            2,
            "NOT proven",
        ),
        (
            "read-back-older",
            vec![draft(), newest(3)],
            1,
            2,
            "NOT proven",
        ),
        // jq-1.6 answers `-e` over an empty body with success, so silence
        // must never read as the published revision (backlog d96e38ab).
        (
            "empty-409",
            vec![Some((409, String::new()))],
            1,
            1,
            "refused",
        ),
        (
            "empty-read-back",
            vec![draft(), Some((409, " \n".into()))],
            1,
            2,
            "NOT proven",
        ),
        (
            "post-lost-unread",
            vec![None, draft(), None],
            1,
            3,
            "NOT proven",
        ),
        (
            "other-draft",
            vec![Some((200, r#"{"revision":4,"digest":"x"}"#.into())), None],
            1,
            2,
            "NOT proven",
        ),
    ];
    for (name, answers, exit, posts, says) in cases {
        let all: Vec<_> = std::iter::once(draft()).chain(answers).collect();
        let h = Host::new(name, &all);
        let out = h.run(&["4", &digest, &plan], Some(REQUEST));
        let said = format!("{}{}", text(&out.stdout), text(&out.stderr));
        assert_eq!(out.status.code(), Some(exit), "{name}: {said}");
        assert!(said.contains(says), "{name} does not say {says:?}: {said}");
        let calls = h.calls();
        assert_eq!(calls.len(), posts + 1, "{name}: {calls:?}");
        for call in &calls[1..] {
            let words: Vec<&str> = call.split('|').collect();
            assert_eq!(
                words[0],
                format!("POST http://127.0.0.1:7900/api/factory-seats/drafts/4/{digest}/publish")
            );
            assert!(
                words[1].contains(r#""id":"automation:ops-runner""#),
                "{call}"
            );
            assert_eq!(words[2], format!(r#"{{"approval":"{REQUEST}"}}"#));
        }
        let effects = effects(&out);
        if exit == 0 {
            assert_eq!(effects.len(), 1, "{name}: {said}");
            assert_eq!(text(&out.stdout).lines().last(), Some(effects[0].as_str()));
        } else {
            assert!(effects.is_empty(), "{name} claims an effect: {effects:?}");
        }
    }
}
