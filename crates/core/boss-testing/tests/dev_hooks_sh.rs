//! `infra/dev/hooks/*.sh` — the Claude Code hooks that make an
//! operator's session and its dispatches a record (design 511fa7d4,
//! decided 2026-09-18; car 2b of c87fb59b, backlog da925366).
//!
//! `.claude/settings.json` (project scope, checked in) registers five
//! hooks; each is a script here, run by Claude Code with the hook's
//! payload on stdin. What they must do, and what this file pins:
//!
//! - `session-start.sh` files a `work-session` packet (`boss job file`)
//!   carrying the actor, host, cwd, instant and source, and remembers
//!   its id under the session's own id so the other hooks find it.
//!   A resumed session keeps its packet.
//! - `prompt-submit.sh` writes the heartbeat (`boss job patch`:
//!   `last_active_at`, `prompt_count`) and NEVER the prompt text —
//!   the one privacy rule this car ships, pinned below by planting a
//!   sentence and asserting it reaches nothing. Then it prints the
//!   session's working window, read off the packet by `boss session
//!   window` (backlog 37e3295c) — the one line it puts on the model's
//!   context, so the session's end comes from the record. A packet the
//!   clock has already ended gets a successor first, and the beat goes
//!   there (backlog 75c13c8f) — the open continuation already naming it
//!   when there is one, filed only when there is not (backlog 1dee1804).
//! - `agent-start.sh` pipes a PreToolUse payload into `boss dispatch
//!   <session> --from-hook`, prints the verb's stdout (the updatedInput
//!   answer) and nothing else, and stores the run id the verb names
//!   under the call's `tool_use_id`.
//! - `agent-stop.sh` reports that run when the Agent tool returns
//!   (`boss dispatch <run> --report --summary … --tokens IN,OUT`).
//! - `session-end.sh` completes the packet's `active` step with
//!   `ended = clean` through `boss-api`, inside SessionEnd's 1.5 s
//!   budget.
//!
//! THE RULE THEY ALL SHARE: exit 0, whatever happened. A hook that
//! exits 2 blocks the operator's action, and an unreachable system of
//! record, a missing `boss`, or an unparseable payload must never do
//! that — visibility is best-effort; the executor never waits on it
//! (CLAUDE.md §Diagnosis: an arm that needs the patient is not an
//! arm). Pinned by running every hook against a `boss` that fails, and
//! against no `boss` at all.
//!
//! A stub `boss` and `boss-api` on PATH record every call (argv, one
//! per line, and stdin) under scratch, so each assertion reads what the
//! hook actually asked the door to do. The stub `boss job file` answers
//! the real verb's confirmation line, because that line is what the
//! session-start hook parses the packet id from.

use boss_testing::{feed_stdin, repo_root, scratch_dir, write_exec};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const HOOKS: &str = "infra/dev/hooks";
const SETTINGS: &str = ".claude/settings.json";
const SESSION: &str = "7a1e2b3c-0000-4000-8000-00000000abcd";
const RUN: &str = "5b1d2c3e-0000-4000-8000-000000000001";
/// What the stub `boss session window` answers: the verb's own one line,
/// which the prompt hook hands to the model's context verbatim.
const WINDOW_LINE: &str =
    "work-session 7a1e2b3c window: until 2026-10-19T20:00:00Z (in 7h46m) — set by agent-claude";

struct Fixture {
    root: PathBuf,
    bin: PathBuf,
    state: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let root = scratch_dir(&format!("dev-hooks-{name}"));
        let bin = root.join("bin");
        let state = root.join("state");
        boss_testing::create_dir(&bin);
        boss_testing::create_dir(&state);
        Self { root, bin, state }
    }

    /// A `boss` that records argv and stdin, answers `job file` with
    /// the real confirmation line, and `dispatch --from-hook` with an
    /// updatedInput answer on stdout and the run line on stderr. With
    /// `fails`, every call exits 1 after recording.
    ///
    /// Each call claims its record directory with `mkdir`, which is
    /// atomic, so two hooks running at once never share a slot: the
    /// count a `ls | wc -l` took could hand both the same number, and
    /// the concurrent-prompt pin below would then read one filing where
    /// two were made. With a `filed-distinct` file present, `job file`
    /// answers an id of its own per call — the real verb never hands
    /// two filings one id (review of car 8e841219). With a `patch-hold`
    /// directory present, the first `job patch` stops before it reads the
    /// file it was handed, until `patch-hold/release` is there (thirty
    /// seconds at most).
    fn stub_boss(&self, fails: bool) {
        let log = self.root.join("boss-calls");
        let exit = if fails { "exit 1" } else { "exit 0" };
        write_exec(
            &self.bin.join("boss"),
            &format!(
                "#!/usr/bin/env bash\n\
                 mkdir -p \"{log}\"; n=0\n\
                 until mkdir \"{log}/$n\" 2>/dev/null; do n=$((n + 1)); done\n\
                 d=\"{log}/$n\"\n\
                 for a in \"$@\"; do printf '%s\\0' \"$a\"; done > \"$d/argv\"\n\
                 printf '%s' \"${{BOSS_SESSION_AGENT_DEFINITIONS:-}}\" > \"$d/definitions_env\"\n\
                 cat > \"$d/stdin\"\n\
                 if [ \"$2\" = patch ] && mkdir \"{hold}/taken\" 2>/dev/null; then\n\
                   i=0; while [ ! -e \"{hold}/release\" ] && [ $i -lt 300 ]; do sleep 0.1; i=$((i + 1)); done\n\
                 fi\n\
                 [ \"$2\" = patch ] && cp \"$4\" \"$d/body\"\n\
                 {exit_early}\n\
                 filed=$(cat \"{filed}\" 2>/dev/null || echo {SESSION})\n\
                 [ -e \"{distinct}\" ] && filed=$(printf '9c0d1e2f-0000-4000-8000-%012d' \"$n\")\n\
                 case \"$1 $2\" in\n\
                   'job file') echo \"boss job: filed $filed  \\\"Session: emp-david on boss-dev-0\\\" — confirmed by reading it back\" ;;\n\
                   'session window') echo '{WINDOW_LINE}' ;;\n\
                   'dispatch {SESSION}'|'dispatch -') \n\
                      if grep -q Packet: \"$d/stdin\"; then\n\
                        echo 'agent_run={RUN}' >&2\n\
                        printf '%s' '{{\"hookSpecificOutput\":{{\"hookEventName\":\"PreToolUse\",\"updatedInput\":{{\"prompt\":\"Packet: da925366\\n== THE RUN ==\"}}}}}}'\n\
                      else\n\
                        echo 'boss dispatch --from-hook: the prompt names no packet' >&2\n\
                      fi ;;\n\
                 esac\n\
                 exit 0\n",
                log = log.display(),
                hold = self.root.join("patch-hold").display(),
                filed = self.root.join("filed-id").display(),
                distinct = self.root.join("filed-distinct").display(),
                exit_early = if fails { exit } else { ":" },
            ),
        );
        // `get-answer.<id>` answers a GET of that one packet, ahead of
        // `get-answer` for any — `<id>` is the path's last segment, so
        // a list read's query is part of it — and `get-answer.<id>.fails`
        // makes that one GET fail. With `get-barrier` present, a GET of a
        // packet answered by its own file waits — up to two seconds —
        // until a second hook's GET of the same packet has arrived: the
        // interleaving the review of car 8e841219 reproduced, two
        // prompts each reading the one ended packet before either
        // remembers a successor.
        let api_log = self.root.join("api-calls");
        write_exec(
            &self.bin.join("boss-api"),
            &format!(
                "#!/usr/bin/env bash\n\
                 mkdir -p \"{log}\"; n=0\n\
                 until mkdir \"{log}/$n\" 2>/dev/null; do n=$((n + 1)); done\n\
                 d=\"{log}/$n\"\n\
                 for a in \"$@\"; do printf '%s\\0' \"$a\"; done > \"$d/argv\"\n\
                 [ -n \"$3\" ] && cp \"$3\" \"$d/body\"\n\
                 printf '%s' \"${{BOSS_DOOR_FRESHNESS:-}}\" > \"$d/freshness\"\n\
                 {exit_early}\n\
                 case \"$1\" in\n\
                   GET) if [ -e \"{get_fails}\" ]; then echo 'HTTP:503' >&2; exit 1; fi\n\
                        one=\"{get_answer}.${{2##*/}}\"\n\
                        if [ -e \"$one.fails\" ]; then echo 'HTTP:503' >&2; exit 1; fi\n\
                        if [ -s \"$one\" ] && [ -e \"{barrier}\" ]; then\n\
                          : > \"{barrier}.$$\"; i=0\n\
                          while [ \"$(ls \"{barrier}\".* | wc -l)\" -lt 2 ] && [ $i -lt 20 ]; do sleep 0.1; i=$((i + 1)); done\n\
                        fi\n\
                        if [ -s \"$one\" ]; then cat \"$one\"\n\
                        elif [ -s \"{get_answer}\" ]; then cat \"{get_answer}\"; else\n\
                        printf '%s' '{{\"id\":\"{SESSION}\",\"kind\":\"work-session\",\"status\":\"open\",\"steps\":[{{\"id\":\"st-opened\",\"spec_slug\":\"opened\",\"status\":\"completed\"}},{{\"id\":\"st-active\",\"spec_slug\":\"active\",\"status\":\"ready\",\"metadata\":{{\"authority_role\":\"platform-admin\"}}}}]}}'; fi ;;\n\
                 esac\n\
                 echo 'HTTP:200' >&2\n\
                 exit 0\n",
                log = api_log.display(),
                get_fails = self.root.join("get-fails").display(),
                get_answer = self.root.join("get-answer").display(),
                barrier = self.root.join("get-barrier").display(),
                exit_early = if fails { exit } else { ":" },
            ),
        );
    }

    fn calls(&self, which: &str) -> Vec<(Vec<String>, String)> {
        let dir = self.root.join(which);
        let mut n = 0;
        let mut out = Vec::new();
        while dir.join(n.to_string()).is_dir() {
            let d = dir.join(n.to_string());
            // NUL-separated: a summary spans lines.
            let argv = std::fs::read_to_string(d.join("argv"))
                .unwrap_or_default()
                .split('\0')
                .filter(|a| !a.is_empty())
                .map(str::to_string)
                .collect();
            // The file the verb was handed, else what it read on stdin.
            let body = std::fs::read_to_string(d.join("body"))
                .or_else(|_| std::fs::read_to_string(d.join("stdin")))
                .unwrap_or_default();
            out.push((argv, body));
            n += 1;
        }
        out
    }

    /// What `BOSS_SESSION_AGENT_DEFINITIONS` held for the n-th `boss`
    /// call — the snapshot the dispatch door reads (backlog e1c4dc93).
    fn definitions_env(&self, n: usize) -> String {
        std::fs::read_to_string(
            self.root
                .join("boss-calls")
                .join(n.to_string())
                .join("definitions_env"),
        )
        .unwrap_or_default()
    }

    /// What `BOSS_DOOR_FRESHNESS` held for the n-th `boss-api` call.
    fn api_freshness(&self, n: usize) -> String {
        std::fs::read_to_string(
            self.root
                .join("api-calls")
                .join(n.to_string())
                .join("freshness"),
        )
        .unwrap_or_default()
    }

    /// Put the stub `boss-api` where the pod's real one lives: behind
    /// a symlink into a checkout one commit behind an `origin/main`
    /// that changed it — so `door_is_stale` calls it stale, as it did
    /// the pod's copy for most of 2026-09-19 (backlog 0b36dd65).
    fn make_boss_api_stale(&self) {
        let checkout = self.root.join("checkout");
        boss_testing::create_dir(&checkout);
        let door = checkout.join("boss-api");
        std::fs::rename(self.bin.join("boss-api"), &door).expect("move the stub");
        git(&checkout, &["init", "-q", "-b", "main"]);
        git(&checkout, &["add", "-A"]);
        git(&checkout, &["commit", "-qm", "the door"]);
        let old = git(&checkout, &["rev-parse", "HEAD"]);
        let body = std::fs::read_to_string(&door).expect("read the stub");
        write_exec(&door, &format!("{body}# changed on origin/main\n"));
        git(&checkout, &["commit", "-qam", "the door, changed"]);
        let main = git(&checkout, &["rev-parse", "HEAD"]);
        git(
            &checkout,
            &["update-ref", "refs/remotes/origin/main", &main],
        );
        git(&checkout, &["reset", "-q", "--hard", &old]);
        std::os::unix::fs::symlink(&door, self.bin.join("boss-api")).expect("symlink the door");
    }

    /// Run one hook with `payload` on stdin and the stub bin dir on
    /// PATH (`with_bin`), or a PATH with no `boss` at all.
    fn run(&self, hook: &str, payload: &str, with_bin: bool) -> (i32, String, String) {
        self.run_with(hook, payload, with_bin, &[])
    }

    /// `run`, with `env` added to the hook's environment.
    fn run_with(
        &self,
        hook: &str,
        payload: &str,
        with_bin: bool,
        env: &[(&str, &str)],
    ) -> (i32, String, String) {
        let path = if with_bin {
            format!("{}:/usr/bin:/bin", self.bin.display())
        } else {
            "/usr/bin:/bin".to_string()
        };
        let mut child = Command::new(repo_root().join(HOOKS).join(hook))
            .env_clear()
            .env("PATH", path)
            .env("HOME", &self.root)
            .env("BOSS_HOOK_STATE", &self.state)
            .env("BOSS_ACTOR", "emp-david")
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("run {hook}: {e}"));
        // A hook that declines may exit before it reads the payload; the
        // closed pipe is its verdict, read from the status (backlog fec29a02).
        feed_stdin(&mut child, payload.as_bytes());
        let out = child.wait_with_output().expect("wait");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    /// What the stub `boss-api` answers a GET whose last path segment
    /// (query included) is `tail`.
    fn answer(&self, tail: &str, body: &str) {
        std::fs::write(self.root.join(format!("get-answer.{tail}")), body).unwrap();
    }

    /// The record a heartbeat reads when nothing continues `ended`, filed
    /// by `owner`: an agents registry that ties nothing to `owner`, the
    /// control read holding the ended packet itself, and each of the
    /// three link reads whole and empty — a CONFIRMED absence, the one
    /// answer that may file a successor (review b138eb0e, finding 2).
    fn no_continuation(&self, ended: &str, owner: &str) {
        self.answer("agents", r#"{"data":[],"total":0}"#);
        self.answer(
            &filed_by(owner),
            &format!(
                r#"{{"total":3,"data":[{{"id":"{ended}","status":"closed","metadata":{{"opened_by":"{owner}"}}}}]}}"#
            ),
        );
        for key in LINK_KEYS {
            self.answer(&naming(key, ended), r#"{"total":0,"data":[]}"#);
        }
    }
}

/// The three keys a work-session names its predecessor under today
/// (lib.sh `adopt_successor`).
const LINK_KEYS: [&str; 3] = ["previous_session", "predecessor", "previous_work_session"];

/// `s` percent-encoded the way jq's `@uri` encodes it: every byte but
/// the unreserved ones, upper-case hex.
fn uri(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// The list read of the open work-sessions naming `ended` under `key`.
fn naming(key: &str, ended: &str) -> String {
    format!(
        "jobs?kind=work-session&status=open&limit=50&metadata={}",
        uri(&format!(r#"{{"{key}":"{ended}"}}"#))
    )
}

/// The control read: one work-session `owner` filed, which the ended
/// packet itself guarantees exists.
fn filed_by(owner: &str) -> String {
    format!(
        "jobs?kind=work-session&limit=1&metadata={}",
        uri(&format!(r#"{{"opened_by":"{owner}"}}"#))
    )
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(["-c", "user.email=t@test", "-c", "user.name=test"])
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("git {args:?}: {e}"));
    assert!(
        out.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn start_payload(source: &str) -> String {
    format!(
        r#"{{"session_id":"s-1","transcript_path":"/x/t.jsonl","cwd":"/work/boss","hook_event_name":"SessionStart","source":"{source}"}}"#
    )
}

fn start_payload_in(source: &str, cwd: &Path) -> String {
    format!(
        r#"{{"session_id":"s-1","transcript_path":"/x/t.jsonl","cwd":"{cwd}","hook_event_name":"SessionStart","source":"{source}"}}"#,
        cwd = cwd.display()
    )
}

fn hook_scripts() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(repo_root().join(HOOKS))
        .expect("the hooks directory exists")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".sh") && n != "lib.sh")
        .collect();
    names.sort();
    names
}

/// The five hooks the design names, executable, each registered in
/// the project settings under the event it serves — and the settings
/// file is tracked (the `.claude/` ignore has an exception for it).
#[test]
fn the_five_hooks_are_in_the_tree_and_registered() {
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        hook_scripts(),
        vec![
            "agent-start.sh",
            "agent-stop.sh",
            "prompt-submit.sh",
            "session-end.sh",
            "session-start.sh",
        ]
    );
    for name in hook_scripts() {
        let path = repo_root().join(HOOKS).join(&name);
        let mode = std::fs::metadata(&path)
            .expect("hook exists")
            .permissions()
            .mode();
        assert!(mode & 0o111 != 0, "{name} must be executable");
    }
    let settings: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(repo_root().join(SETTINGS)).expect(".claude/settings.json"),
    )
    .expect("settings.json is JSON");
    let command_for = |event: &str| -> Vec<(String, String)> {
        settings["hooks"][event]
            .as_array()
            .unwrap_or_else(|| panic!("hooks.{event} is registered"))
            .iter()
            .flat_map(|group| {
                let matcher = group["matcher"].as_str().unwrap_or("").to_string();
                group["hooks"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(move |h| {
                        (
                            matcher.clone(),
                            h["command"].as_str().unwrap_or("").to_string(),
                        )
                    })
            })
            .collect()
    };
    let expect = [
        ("SessionStart", "", "session-start.sh"),
        ("UserPromptSubmit", "", "prompt-submit.sh"),
        ("PreToolUse", "Agent", "agent-start.sh"),
        ("PostToolUse", "Agent", "agent-stop.sh"),
        ("SessionEnd", "", "session-end.sh"),
    ];
    for (event, matcher, script) in expect {
        let found = command_for(event);
        assert!(
            found.iter().any(|(m, c)| m == matcher
                && c.contains(&format!("{HOOKS}/{script}"))
                && c.contains("$CLAUDE_PROJECT_DIR")),
            "{event} runs {script} (matcher {matcher:?}) from $CLAUDE_PROJECT_DIR: {found:?}"
        );
    }
    // Additive: the allow entries the operator's untracked copy held
    // on 2026-09-19 ride along, so replacing that file loses nothing.
    let allow = settings["permissions"]["allow"]
        .as_array()
        .expect("permissions.allow is kept");
    assert!(allow.iter().any(|a| a == "Bash(boss train cancel:*)"));
    let ignore = std::fs::read_to_string(repo_root().join(".gitignore")).expect(".gitignore");
    assert!(
        ignore.lines().any(|l| l == "!.claude/settings.json"),
        "the settings file is the one tracked thing under .claude/"
    );
    let tracked = Command::new("git")
        .current_dir(repo_root())
        .args(["ls-files", "--error-unmatch", SETTINGS])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("git");
    assert!(tracked.success(), "{SETTINGS} is tracked");
}

#[test]
fn session_start_files_the_packet_and_a_resume_keeps_it() {
    let f = Fixture::new("start");
    f.stub_boss(false);
    let (code, out, err) = f.run("session-start.sh", &start_payload("startup"), true);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        out, "",
        "nothing on stdout — it would be added to the model's context"
    );
    let calls = f.calls("boss-calls");
    assert_eq!(calls.len(), 1, "{calls:?}");
    let argv = &calls[0].0;
    assert_eq!(&argv[..4], ["job", "file", "--kind", "work-session"]);
    let md_path = argv
        .iter()
        .position(|a| a == "--metadata")
        .map(|i| &argv[i + 1])
        .expect("--metadata <file>");
    let md: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(md_path).expect("metadata file"))
            .expect("metadata is JSON");
    assert_eq!(md["actor"], "emp-david");
    assert_eq!(md["cwd"], "/work/boss");
    assert_eq!(md["session_id"], "s-1");
    assert_eq!(md["source"], "startup");
    assert!(md["host"].as_str().is_some_and(|h| !h.is_empty()));
    assert!(md["started_at"].as_str().is_some_and(|t| t.ends_with('Z')));
    assert_eq!(md["prompt_count"], 0);
    assert_eq!(
        std::fs::read_to_string(f.state.join("s-1").join("packet"))
            .expect("the packet id is remembered")
            .trim(),
        SESSION
    );
    assert!(
        err.contains(SESSION),
        "the journal line names the packet: {err}"
    );

    // A resume finds the packet and files nothing.
    let (code, _, err) = f.run("session-start.sh", &start_payload("resume"), true);
    assert_eq!(code, 0, "{err}");
    assert_eq!(f.calls("boss-calls").len(), 1, "no second packet");
}

#[test]
fn prompt_submit_heartbeats_without_the_prompt_text() {
    let f = Fixture::new("prompt");
    f.stub_boss(false);
    std::fs::create_dir_all(f.state.join("s-1")).unwrap();
    std::fs::write(f.state.join("s-1").join("packet"), format!("{SESSION}\n")).unwrap();
    let secret = "the tenant's bank balance is forty";
    let payload = format!(
        r#"{{"session_id":"s-1","cwd":"/work/boss","hook_event_name":"UserPromptSubmit","prompt":"{secret}"}}"#
    );
    for _ in 0..2 {
        let (code, out, err) = f.run("prompt-submit.sh", &payload, true);
        assert_eq!(code, 0, "{err}");
        // THE WINDOW, FROM THE PACKET (backlog 37e3295c): stdout here is
        // added to the model's context, so the ONE thing printed is the
        // window verb's own line — the session takes its end from its
        // packet on every prompt, never from an hour said in chat.
        assert_eq!(
            out,
            format!("{WINDOW_LINE}\n"),
            "stdout is the window verb's answer and nothing else"
        );
        assert!(!err.contains(secret));
    }
    let calls = f.calls("boss-calls");
    assert_eq!(
        calls.len(),
        4,
        "a heartbeat and a window read per prompt: {calls:?}"
    );
    let (heartbeats, windows): (Vec<_>, Vec<_>) =
        calls.iter().partition(|(argv, _)| argv[0] == "job");
    for (argv, _) in &windows {
        assert_eq!(
            argv,
            &["session", "window", SESSION],
            "read the session's own packet"
        );
    }
    for (i, (argv, body)) in heartbeats.iter().enumerate() {
        assert_eq!(&argv[..3], ["job", "patch", SESSION]);
        let patch: serde_json::Value =
            serde_json::from_str(body).expect("the patch file handed to the verb is JSON");
        assert_eq!(patch["prompt_count"], (i + 1) as u64);
        assert!(
            patch["last_active_at"]
                .as_str()
                .is_some_and(|t| t.ends_with('Z'))
        );
        let text = patch.to_string();
        assert!(
            !text.contains(secret),
            "the prompt text never reaches the record: {text}"
        );
        assert!(!text.contains("prompt\""), "{text}");
    }
    // Every planted file under state is checked too.
    for entry in walkdir(&f.state) {
        let text = std::fs::read_to_string(&entry).unwrap_or_default();
        assert!(
            !text.contains(secret),
            "{} holds the prompt",
            entry.display()
        );
    }
}

/// A LIVE SESSION ON AN ENDED PACKET OPENS ITS SUCCESSOR (backlog
/// 75c13c8f). Measured 2026-11-17: the clock rule ended work-session
/// 48c007cc at 14:02Z after 6.9 h without a prompt, and from 14:45Z
/// the same session's heartbeats landed on the closed packet — 18 by
/// 15:58Z — while every reader saw a session that had ended; 19d78f83
/// the same from 01:06Z. A closed packet is never reopened, so the
/// heartbeat that finds its packet's `active` step no longer open files
/// a successor (the same filing SessionStart does, `source =
/// successor`, `predecessor` naming the old packet), points the old
/// packet at it, remembers it, and beats THERE; the next prompt beats
/// the successor and files nothing.
#[test]
fn a_heartbeat_on_an_ended_packet_opens_its_successor() {
    const SUCCESSOR: &str = "9c0d1e2f-0000-4000-8000-00000000beef";
    let f = Fixture::new("successor");
    f.stub_boss(false);
    let s = f.state.join("s-1");
    std::fs::create_dir_all(&s).unwrap();
    std::fs::write(s.join("packet"), format!("{SESSION}\n")).unwrap();
    std::fs::write(s.join("prompts"), "253\n").unwrap();
    // The packet as the clock left it: closed, `active` completed silent.
    std::fs::write(
        f.root.join("get-answer"),
        format!(
            r#"{{"id":"{SESSION}","kind":"work-session","status":"closed","metadata":{{"opened_by":"emp-david"}},"steps":[{{"id":"st-opened","spec_slug":"opened","status":"completed"}},{{"id":"st-active","spec_slug":"active","status":"completed","metadata":{{"ended":"silent"}}}},{{"id":"st-ended","spec_slug":"ended","status":"completed"}}]}}"#
        ),
    )
    .unwrap();
    f.no_continuation(SESSION, "emp-david");
    std::fs::write(f.root.join("filed-id"), SUCCESSOR).unwrap();
    let payload = r#"{"session_id":"s-1","cwd":"/work/boss","hook_event_name":"UserPromptSubmit","prompt":"hi"}"#;
    let (code, out, err) = f.run("prompt-submit.sh", payload, true);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        out,
        format!("{WINDOW_LINE}\n"),
        "stdout is the window line only"
    );
    assert!(
        err.contains(SESSION) && err.contains(SUCCESSOR),
        "the journal names both packets: {err}"
    );

    let calls = f.calls("boss-calls");
    let argvs: Vec<&[String]> = calls.iter().map(|(a, _)| a.as_slice()).collect();
    assert_eq!(argvs.len(), 4, "file, point, beat, window: {argvs:?}");
    assert_eq!(&argvs[0][..4], ["job", "file", "--kind", "work-session"]);
    let title = argvs[0]
        .iter()
        .position(|a| a == "--title")
        .map(|i| argvs[0][i + 1].clone())
        .expect("--title");
    assert!(
        title.ends_with(&format!("(successor of {})", &SESSION[..8])),
        "{title}"
    );
    let md_path = argvs[0]
        .iter()
        .position(|a| a == "--metadata")
        .map(|i| argvs[0][i + 1].clone())
        .expect("--metadata <file>");
    let md: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(md_path).expect("metadata file"))
            .expect("metadata is JSON");
    assert_eq!(md["predecessor"], SESSION);
    assert_eq!(md["source"], "successor");
    assert_eq!(md["session_id"], "s-1");
    assert_eq!(md["actor"], "emp-david");
    assert_eq!(md["prompt_count"], 0);

    assert_eq!(
        &argvs[1][..3],
        ["job", "patch", SESSION],
        "the old packet points on"
    );
    let pointer: serde_json::Value = serde_json::from_str(&calls[1].1).expect("JSON");
    assert_eq!(pointer, serde_json::json!({ "successor": SUCCESSOR }));

    assert_eq!(
        &argvs[2][..3],
        ["job", "patch", SUCCESSOR],
        "the beat lands on the successor"
    );
    let beat: serde_json::Value = serde_json::from_str(&calls[2].1).expect("JSON");
    assert_eq!(
        beat["prompt_count"], 1,
        "the successor counts from its own start"
    );
    assert_eq!(argvs[3], ["session", "window", SUCCESSOR]);
    assert_eq!(
        std::fs::read_to_string(s.join("packet")).unwrap().trim(),
        SUCCESSOR,
        "the session remembers its successor, so SessionEnd and dispatch find it"
    );

    // The successor is live: the next prompt beats it and files nothing.
    std::fs::remove_file(f.root.join("get-answer")).unwrap();
    let (code, _, err) = f.run("prompt-submit.sh", payload, true);
    assert_eq!(code, 0, "{err}");
    let calls = f.calls("boss-calls");
    assert_eq!(calls.len(), 6, "{calls:?}");
    assert_eq!(&calls[4].0[..3], ["job", "patch", SUCCESSOR]);
    let beat: serde_json::Value = serde_json::from_str(&calls[4].1).expect("JSON");
    assert_eq!(beat["prompt_count"], 2);
}

/// A packet the door cannot read is not judged ended: the heartbeat
/// goes to the packet the session remembers and nothing is filed — an
/// unreadable answer is not a licence to open a second session.
#[test]
fn a_heartbeat_that_cannot_read_its_packet_files_no_successor() {
    let f = Fixture::new("unread");
    f.stub_boss(false);
    let s = f.state.join("s-1");
    std::fs::create_dir_all(&s).unwrap();
    std::fs::write(s.join("packet"), format!("{SESSION}\n")).unwrap();
    std::fs::write(f.root.join("get-fails"), "").unwrap();
    let payload = r#"{"session_id":"s-1","cwd":"/work/boss","hook_event_name":"UserPromptSubmit","prompt":"hi"}"#;
    let (code, _, err) = f.run("prompt-submit.sh", payload, true);
    assert_eq!(code, 0, "{err}");
    let calls = f.calls("boss-calls");
    assert_eq!(
        calls.len(),
        2,
        "a beat and a window, nothing filed: {calls:?}"
    );
    assert_eq!(&calls[0].0[..3], ["job", "patch", SESSION]);
    assert!(
        f.calls("api-calls").iter().any(|(a, _)| a[0] == "GET"),
        "the packet was asked for"
    );
}

/// TWO PROMPTS AT ONCE ON AN ENDED PACKET OPEN ONE SUCCESSOR (review of
/// car 8e841219, run 0789f632, 2026-11-18). Reproduced against the car
/// at 6a95ad46: two prompt hooks each read the one ended packet, each
/// filed a successor and beat it, and the session remembered only the
/// last — so the other stood open on the record with nothing that would
/// ever end it but the clock, and SessionEnd and dispatch could not see
/// it. The read, the filing and the remembering are one transition the
/// session owns: the second hook waits for the first, reads the packet
/// the session remembers NOW, finds the successor open, and beats it.
/// The stub holds the first GET of the ended packet until a second one
/// arrives (two seconds at most), so the interleaving the review
/// measured is what this test runs whenever the hook permits it.
#[test]
fn two_prompts_at_once_on_an_ended_packet_open_one_successor() {
    let f = Fixture::new("successor-race");
    f.stub_boss(false);
    let s = f.state.join("s-1");
    std::fs::create_dir_all(&s).unwrap();
    std::fs::write(s.join("packet"), format!("{SESSION}\n")).unwrap();
    std::fs::write(
        f.root.join(format!("get-answer.{SESSION}")),
        format!(
            r#"{{"id":"{SESSION}","kind":"work-session","status":"closed","metadata":{{"opened_by":"emp-david"}},"steps":[{{"id":"st-opened","spec_slug":"opened","status":"completed"}},{{"id":"st-active","spec_slug":"active","status":"completed","metadata":{{"ended":"silent"}}}},{{"id":"st-ended","spec_slug":"ended","status":"completed"}}]}}"#
        ),
    )
    .unwrap();
    f.no_continuation(SESSION, "emp-david");
    std::fs::write(f.root.join("filed-distinct"), "").unwrap();
    std::fs::write(f.root.join("get-barrier"), "").unwrap();
    // The lock is the real one and its wait is long. The hook's own is five
    // seconds, and the barrier keeps the holder two of them: on a busy node
    // the second prompt gave the wait up, counted nothing as it should, and
    // this test failed (gate fc3aa496). A prompt that loses the wait has a
    // test of its own.
    write_exec(
        &f.bin.join("flock"),
        "#!/usr/bin/env bash\n[ \"$1 $2\" = '-w 5' ] || exit 64\nPATH=/usr/bin:/bin exec flock -w 120 \"$3\"\n",
    );
    let payload = r#"{"session_id":"s-1","cwd":"/work/boss","hook_event_name":"UserPromptSubmit","prompt":"hi"}"#;
    let results = std::thread::scope(|t| {
        let a = t.spawn(|| f.run("prompt-submit.sh", payload, true));
        let b = t.spawn(|| f.run("prompt-submit.sh", payload, true));
        [a.join().expect("hook a"), b.join().expect("hook b")]
    });
    for (code, _, err) in &results {
        assert_eq!(*code, 0, "{err}");
    }

    let calls = f.calls("boss-calls");
    let filings: Vec<usize> = calls
        .iter()
        .enumerate()
        .filter(|(_, (argv, _))| argv.len() > 1 && argv[..2] == ["job", "file"])
        .map(|(i, _)| i)
        .collect();
    assert_eq!(
        filings.len(),
        1,
        "one ended packet, one successor — every filing is a session on the record: {calls:?}"
    );
    let successor = format!("9c0d1e2f-0000-4000-8000-{:012}", filings[0]);
    assert_eq!(
        std::fs::read_to_string(s.join("packet")).unwrap().trim(),
        successor,
        "the session remembers the one successor it filed"
    );
    let pointers: Vec<&str> = calls
        .iter()
        .filter(|(argv, body)| argv.len() > 2 && argv[1] == "patch" && body.contains("successor"))
        .map(|(argv, _)| argv[2].as_str())
        .collect();
    assert_eq!(pointers, [SESSION], "the ended packet points on once");
    let mut beats: Vec<(String, u64)> = calls
        .iter()
        .filter(|(argv, body)| {
            argv.len() > 2 && argv[1] == "patch" && body.contains("last_active_at")
        })
        .map(|(argv, body)| {
            let v: serde_json::Value = serde_json::from_str(body).expect("JSON");
            (
                argv[2].clone(),
                v["prompt_count"].as_u64().expect("prompt_count"),
            )
        })
        .collect();
    beats.sort_by_key(|(_, n)| *n);
    assert_eq!(
        beats,
        [(successor.clone(), 1), (successor.clone(), 2)],
        "both prompts beat the one successor, counted in turn"
    );
}

/// AN ENDED PACKET'S OPEN CONTINUATION IS ADOPTED, NOT DUPLICATED
/// (backlog 1dee1804, the behaviour 8228e66b asked for and car b007e3e3
/// carried, which never landed). A session's successor is not always
/// the hook's to file: `boss handoff` refuses a closed session and
/// sends its writer to "open a successor naming it as previous_session"
/// (handoff.rs; infra/dev/drain.md), and work-session 05b08868 stood
/// open on 2026-11-27 naming its predecessor that way. Continuation
/// c8918260 (2026-10-24) aged out six hours after it opened because no
/// heartbeat ever reached it; until this, a heartbeat on its ended
/// predecessor filed a SECOND successor beside it, so the continuation
/// holding the handoff still aged out. The hook now asks for the open
/// work-sessions naming the ended packet under each of the three link
/// keys written today (`previous_session` by hand, `predecessor` by
/// this hook, `previous_work_session` by the 10-24 continuation) and
/// adopts the newest one the same filer opened: no filing, the old
/// packet points at it, and the beat lands there.
///
/// WHO "THE SAME FILER" IS (review b138eb0e, finding 1): `opened_by`,
/// which admission stamps from the signed caller and no PATCH may set
/// (opened_by.rs; jobs.rs refuses the key) — never `metadata.actor`, a
/// free string any writer may PATCH. THEIRS below names the ended
/// packet, carries this session's `actor` and is the newest, and is
/// still another filer's. And the count (finding 3): the adopted
/// continuation keeps the prompts it already holds, so the beat is its
/// count plus one — not this session's local count, and never a reset
/// to 1 that would write a smaller number over a larger one.
#[test]
fn a_heartbeat_on_an_ended_packet_adopts_its_open_continuation() {
    const MINE: &str = "c8918260-665a-4aa6-814f-99bd07db9d57";
    const OLDER: &str = "c8918260-0000-4000-8000-0000000000aa";
    const THEIRS: &str = "c8918260-0000-4000-8000-0000000000bb";
    let f = Fixture::new("adopt");
    f.stub_boss(false);
    let s = f.state.join("s-1");
    std::fs::create_dir_all(&s).unwrap();
    std::fs::write(s.join("packet"), format!("{SESSION}\n")).unwrap();
    std::fs::write(s.join("prompts"), "7\n").unwrap();
    f.answer(
        SESSION,
        &format!(
            r#"{{"id":"{SESSION}","kind":"work-session","status":"closed","metadata":{{"actor":"emp-david","opened_by":"emp-david"}},"steps":[{{"id":"st-opened","spec_slug":"opened","status":"completed"}},{{"id":"st-active","spec_slug":"active","status":"completed","metadata":{{"ended":"silent"}}}}]}}"#
        ),
    );
    f.no_continuation(SESSION, "emp-david");
    f.answer(
        &naming("previous_session", SESSION),
        &format!(
            r#"{{"total":2,"data":[
              {{"id":"{THEIRS}","kind":"work-session","status":"open","metadata":{{"actor":"emp-david","opened_by":"agent-codex","previous_session":"{SESSION}","last_active_at":"2026-11-27T22:00:00Z","prompt_count":90}}}},
              {{"id":"{MINE}","kind":"work-session","status":"open","metadata":{{"opened_by":"emp-david","previous_session":"{SESSION}","last_active_at":"2026-11-27T21:00:00Z","prompt_count":41}}}}
            ]}}"#
        ),
    );
    f.answer(
        &naming("predecessor", SESSION),
        &format!(
            r#"{{"total":1,"data":[{{"id":"{OLDER}","kind":"work-session","status":"open","metadata":{{"opened_by":"emp-david","predecessor":"{SESSION}","last_active_at":"2026-11-27T20:00:00Z","prompt_count":3}}}}]}}"#
        ),
    );
    let payload = r#"{"session_id":"s-1","cwd":"/work/boss","hook_event_name":"UserPromptSubmit","prompt":"hi"}"#;
    let (code, out, err) = f.run("prompt-submit.sh", payload, true);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        out,
        format!("{WINDOW_LINE}\n"),
        "stdout is the window line only"
    );
    assert!(
        err.contains(SESSION) && err.contains(MINE) && err.contains("adopted"),
        "the journal names both packets and the adoption: {err}"
    );

    let calls = f.calls("boss-calls");
    let argvs: Vec<&[String]> = calls.iter().map(|(a, _)| a.as_slice()).collect();
    assert!(
        !argvs
            .iter()
            .any(|a| a.len() > 1 && a[..2] == ["job", "file"]),
        "a continuation already open is not filed again: {argvs:?}"
    );
    assert_eq!(argvs.len(), 3, "point, beat, window: {argvs:?}");
    assert_eq!(
        &argvs[0][..3],
        ["job", "patch", SESSION],
        "the old packet points on"
    );
    let pointer: serde_json::Value = serde_json::from_str(&calls[0].1).expect("JSON");
    assert_eq!(pointer, serde_json::json!({ "successor": MINE }));
    assert_eq!(
        &argvs[1][..3],
        ["job", "patch", MINE],
        "the beat lands on the newest continuation this filer opened, never one another filer opened under this actor's name"
    );
    let beat: serde_json::Value = serde_json::from_str(&calls[1].1).expect("JSON");
    assert_eq!(
        beat["prompt_count"], 42,
        "the adopted continuation keeps the 41 prompts it holds and counts this one"
    );
    assert_eq!(argvs[2], ["session", "window", MINE]);
    assert_eq!(
        std::fs::read_to_string(s.join("packet")).unwrap().trim(),
        MINE,
        "the session remembers the continuation it adopted"
    );
}

/// AN ALIAS IS THE SAME FILER ONLY BY THE REGISTRY'S SAY (review
/// b138eb0e, finding 1). One agent signs under its registry id and its
/// login — `GET /api/jobs/assignments?for=me` expands one to the other
/// the same way (me.rs) — so a continuation a session opened through
/// the website, stamped with the login, is that agent's. The hook reads
/// the agents registry whole and counts as the filer exactly the ids
/// the row holding the ended packet's `opened_by` ties together.
#[test]
fn a_continuation_opened_under_the_filers_registered_alias_is_adopted() {
    const MINE: &str = "c8918260-0000-4000-8000-0000000000cc";
    let f = Fixture::new("adopt-alias");
    f.stub_boss(false);
    let s = f.state.join("s-1");
    std::fs::create_dir_all(&s).unwrap();
    std::fs::write(s.join("packet"), format!("{SESSION}\n")).unwrap();
    f.answer(
        SESSION,
        &format!(
            r#"{{"id":"{SESSION}","kind":"work-session","status":"closed","metadata":{{"opened_by":"agent-claude-b"}},"steps":[{{"id":"st-active","spec_slug":"active","status":"completed"}}]}}"#
        ),
    );
    f.no_continuation(SESSION, "agent-claude-b");
    f.answer(
        "agents",
        r#"{"total":2,"data":[{"id":"agent-codex","aliases":["codex@algedonic.dev"]},{"id":"agent-claude-b","aliases":["claude-b@algedonic.dev"]}]}"#,
    );
    f.answer(
        &naming("previous_work_session", SESSION),
        &format!(
            r#"{{"total":1,"data":[{{"id":"{MINE}","status":"open","metadata":{{"opened_by":"claude-b@algedonic.dev","previous_work_session":"{SESSION}"}}}}]}}"#
        ),
    );
    let payload = r#"{"session_id":"s-1","cwd":"/work/boss","hook_event_name":"UserPromptSubmit","prompt":"hi"}"#;
    let (code, _, err) = f.run("prompt-submit.sh", payload, true);
    assert_eq!(code, 0, "{err}");
    let calls = f.calls("boss-calls");
    assert!(
        !calls
            .iter()
            .any(|(a, _)| a.len() > 1 && a[..2] == ["job", "file"]),
        "{calls:?}"
    );
    assert_eq!(&calls[1].0[..3], ["job", "patch", MINE], "{calls:?}");
    let beat: serde_json::Value = serde_json::from_str(&calls[1].1).expect("JSON");
    assert_eq!(
        beat["prompt_count"], 1,
        "a continuation holding no count starts at this prompt"
    );
}

/// A LOOKUP THAT CANNOT SAY "NONE" FILES NOTHING (review b138eb0e,
/// finding 2; builder rule 21.2). Only a CONFIRMED absence — every read
/// whole, the control read seeing the ended packet's own filer, and an
/// owner on every row — may file a successor: anything less could be
/// the continuation unread, and a fresh successor beside it is the
/// defect this car repairs. The car under review filed on each of these;
/// the first is its own `a_short_read_…` fixture, whose short page HELD
/// the continuation. Each case adopts nothing, files nothing, and beats
/// the packet the session remembers, as a heartbeat did before a
/// successor existed — the next prompt asks again.
#[test]
fn a_lookup_that_cannot_confirm_absence_files_no_successor() {
    const MINE: &str = "c8918260-665a-4aa6-814f-99bd07db9d57";
    let mine = |key: &str, opened_by: &str| {
        format!(
            r#"{{"id":"{MINE}","status":"open","metadata":{{"actor":"emp-david",{opened_by}"{key}":"{SESSION}"}}}}"#
        )
    };
    let ended_by = |md: &str| {
        format!(
            r#"{{"id":"{SESSION}","kind":"work-session","status":"closed","metadata":{md},"steps":[{{"id":"st-active","spec_slug":"active","status":"completed"}}]}}"#
        )
    };
    type Case = (&'static str, Box<dyn Fn(&Fixture)>);
    let cases: Vec<Case> = vec![
        (
            "a short page holding the continuation",
            Box::new(move |f| {
                f.answer(
                    &naming("previous_session", SESSION),
                    &format!(
                        r#"{{"total":2,"data":[{}]}}"#,
                        mine("previous_session", r#""opened_by":"emp-david","#)
                    ),
                )
            }),
        ),
        (
            "a link read that failed",
            Box::new(|f| f.answer(&format!("{}.fails", naming("predecessor", SESSION)), "x")),
        ),
        (
            "a link read that is not a list",
            Box::new(|f| {
                f.answer(
                    &naming("previous_work_session", SESSION),
                    r#"{"error":"x"}"#,
                )
            }),
        ),
        (
            "a link read whose rows ignore the filter",
            Box::new(|f| {
                f.answer(
                    &naming("predecessor", SESSION),
                    r#"{"total":1,"data":[{"id":"0d0d0d0d-0000-4000-8000-000000000000","status":"open","metadata":{"opened_by":"emp-david"}}]}"#,
                )
            }),
        ),
        (
            "an agents registry that could not be read",
            Box::new(|f| f.answer("agents.fails", "x")),
        ),
        (
            "an agents registry read short",
            Box::new(|f| f.answer("agents", r#"{"total":5,"data":[]}"#)),
        ),
        (
            "a control read that sees none of the filer's sessions",
            Box::new(|f| f.answer(&filed_by("emp-david"), r#"{"total":0,"data":[]}"#)),
        ),
        (
            "an ended packet whose filer is not on record",
            Box::new(move |f| {
                f.answer(SESSION, &ended_by(r#"{"actor":"emp-david"}"#));
                f.answer(
                    &naming("previous_session", SESSION),
                    &format!(r#"{{"total":1,"data":[{}]}}"#, mine("previous_session", "")),
                )
            }),
        ),
        (
            "a continuation whose filer is not on record",
            Box::new(move |f| {
                f.answer(
                    &naming("previous_session", SESSION),
                    &format!(r#"{{"total":1,"data":[{}]}}"#, mine("previous_session", "")),
                )
            }),
        ),
    ];
    for (i, (case, plant)) in cases.iter().enumerate() {
        let f = Fixture::new(&format!("adopt-undetermined-{i}"));
        f.stub_boss(false);
        let s = f.state.join("s-1");
        std::fs::create_dir_all(&s).unwrap();
        std::fs::write(s.join("packet"), format!("{SESSION}\n")).unwrap();
        f.answer(SESSION, &ended_by(r#"{"opened_by":"emp-david"}"#));
        f.no_continuation(SESSION, "emp-david");
        std::fs::write(
            f.root.join("filed-id"),
            "9c0d1e2f-0000-4000-8000-00000000beef",
        )
        .unwrap();
        plant(&f);
        let payload = r#"{"session_id":"s-1","cwd":"/work/boss","hook_event_name":"UserPromptSubmit","prompt":"hi"}"#;
        let (code, _, err) = f.run("prompt-submit.sh", payload, true);
        assert_eq!(code, 0, "{case}: {err}");
        let calls = f.calls("boss-calls");
        let argvs: Vec<&[String]> = calls.iter().map(|(a, _)| a.as_slice()).collect();
        assert_eq!(
            argvs.len(),
            2,
            "{case}: a beat and a window, nothing filed or adopted: {argvs:?}\n{err}"
        );
        assert_eq!(&argvs[0][..3], ["job", "patch", SESSION], "{case}");
        assert_eq!(
            std::fs::read_to_string(s.join("packet")).unwrap().trim(),
            SESSION,
            "{case}: the session still remembers the packet it had"
        );
        assert!(
            err.contains("nothing filed"),
            "{case}: the journal says why nothing was filed: {err}"
        );
    }
}

/// The stub `mv` the failing-persistence legs run behind: it acts on one
/// destination's last segment, the way `mv-plan` says, and says it did
/// (`mv-fired`), so a leg whose fault never fired cannot read as a pass.
/// Deterministic for any uid, where a mode bit is not: root ignores it.
fn stub_mv(f: &Fixture) {
    write_exec(
        &f.bin.join("mv"),
        &format!(
            "#!/usr/bin/env bash\n\
             plan=$(cat '{root}/mv-plan' 2>/dev/null)\n\
             for last; do :; done\n\
             case \"$plan:${{last##*/}}\" in\n\
               'fails packet:packet') : > '{root}/mv-fired'; exit 1 ;;\n\
               'dies before packet:packet') : > '{root}/mv-fired'; kill -9 $PPID; exit 1 ;;\n\
               'dies after packet:packet') /bin/mv \"$@\"; : > '{root}/mv-fired'; kill -9 $PPID; exit 1 ;;\n\
               'holds the count:prompts')\n\
                  for line; do case \"$line\" in */prompts.*) break ;; esac; done\n\
                  if grep -q ' 42$' \"$line\" && mkdir '{root}/mv-hold/taken' 2>/dev/null; then\n\
                    i=0; while [ ! -e '{root}/mv-hold/release' ] && [ $i -lt 300 ]; do sleep 0.1; i=$((i + 1)); done\n\
                  fi ;;\n\
               'fails the beat:prompts')\n\
                  if [ -e '{root}/mv-once' ]; then : > '{root}/mv-fired'; exit 1; fi\n\
                  : > '{root}/mv-once' ;;\n\
             esac\n\
             exec /bin/mv \"$@\"\n",
            root = f.root.display()
        ),
    );
}

/// THE TARGET AND ITS COUNT CHANGE AS ONE (review dfb11dd6, 2026-11-28).
/// Adoption wrote the packet it remembers, then the count, and ignored
/// the second write's failure: over a readable, unwritable counter at 7
/// it pointed the session at a continuation holding 41 and sent it 8,
/// and nothing later could see the half-made change, because the
/// remembered packet was already the new one. A hook that exits between
/// the two writes leaves the same state. Each leg plants one way that
/// transition does not finish, beside the writable control, and holds
/// the two halves of the rule: no beat ever lowers the continuation's
/// count, and once the fault is gone the next prompt is on the
/// continuation with every prompt it was told about counted.
#[test]
fn a_continuation_is_adopted_with_its_count_or_not_at_all() {
    use std::os::unix::fs::PermissionsExt;
    const MINE: &str = "c8918260-665a-4aa6-814f-99bd07db9d57";
    struct Leg {
        name: &'static str,
        break_it: fn(&Fixture, &Path),
        mend_it: fn(&Fixture, &Path),
        /// The fault is a stub `mv` that must have acted.
        fires: bool,
        /// What the faulted prompt beats: the packet and the count sent,
        /// or no beat at all because the hook died.
        beats: Option<(&'static str, Option<u64>)>,
        /// The count the next prompt, the fault gone, sends to MINE.
        then: u64,
    }
    fn plan(f: &Fixture, what: &str) {
        std::fs::write(f.root.join("mv-plan"), what).unwrap();
    }
    fn unplan(f: &Fixture, _: &Path) {
        std::fs::remove_file(f.root.join("mv-plan")).unwrap();
    }
    let legs = [
        Leg {
            name: "writable control",
            break_it: |_, _| {},
            mend_it: |_, _| {},
            fires: false,
            beats: Some((MINE, Some(42))),
            then: 43,
        },
        Leg {
            name: "a readable, unwritable counter (the review's fixture)",
            break_it: |_, s| {
                std::fs::set_permissions(s.join("prompts"), std::fs::Permissions::from_mode(0o444))
                    .unwrap()
            },
            mend_it: |_, _| {},
            fires: false,
            beats: Some((MINE, Some(42))),
            then: 43,
        },
        Leg {
            name: "a counter that cannot be saved",
            break_it: |_, s| {
                std::fs::remove_file(s.join("prompts")).unwrap();
                std::fs::create_dir(s.join("prompts")).unwrap();
            },
            mend_it: |_, s| std::fs::remove_dir(s.join("prompts")).unwrap(),
            fires: false,
            beats: Some((SESSION, None)),
            then: 42,
        },
        Leg {
            name: "a packet that cannot be saved",
            break_it: |f, _| plan(f, "fails packet"),
            mend_it: unplan,
            fires: true,
            beats: Some((SESSION, Some(8))),
            then: 42,
        },
        Leg {
            name: "an exit between the two writes",
            break_it: |f, _| plan(f, "dies before packet"),
            mend_it: unplan,
            fires: true,
            beats: None,
            then: 42,
        },
        Leg {
            name: "an exit after both writes, before the beat",
            break_it: |f, _| plan(f, "dies after packet"),
            mend_it: unplan,
            fires: true,
            beats: None,
            then: 42,
        },
        Leg {
            name: "an adoption saved whose beat could not be",
            break_it: |f, _| plan(f, "fails the beat"),
            mend_it: unplan,
            fires: true,
            beats: Some((MINE, None)),
            then: 42,
        },
    ];
    for (i, leg) in legs.iter().enumerate() {
        let name = leg.name;
        let f = Fixture::new(&format!("adopt-count-{i}"));
        f.stub_boss(false);
        stub_mv(&f);
        let s = f.state.join("s-1");
        std::fs::create_dir_all(&s).unwrap();
        std::fs::write(s.join("packet"), format!("{SESSION}\n")).unwrap();
        std::fs::write(s.join("prompts"), "7\n").unwrap();
        f.answer(
            SESSION,
            &format!(
                r#"{{"id":"{SESSION}","kind":"work-session","status":"closed","metadata":{{"opened_by":"emp-david","prompt_count":7}},"steps":[{{"id":"st-active","spec_slug":"active","status":"completed"}}]}}"#
            ),
        );
        f.answer(
            MINE,
            &format!(
                r#"{{"id":"{MINE}","kind":"work-session","status":"open","metadata":{{"opened_by":"emp-david","prompt_count":41}},"steps":[{{"id":"st-active","spec_slug":"active","status":"ready"}}]}}"#
            ),
        );
        f.no_continuation(SESSION, "emp-david");
        f.answer(
            &naming("previous_session", SESSION),
            &format!(
                r#"{{"total":1,"data":[{{"id":"{MINE}","status":"open","metadata":{{"opened_by":"emp-david","previous_session":"{SESSION}","prompt_count":41}}}}]}}"#
            ),
        );
        // Every beat so far: the packet, and the count it carried.
        let beats = || -> Vec<(String, Option<u64>)> {
            f.calls("boss-calls")
                .iter()
                .filter(|(a, _)| a.len() > 2 && a[..2] == ["job", "patch"])
                .map(|(a, body)| {
                    let v: serde_json::Value = serde_json::from_str(body).expect("JSON");
                    (a[2].clone(), v)
                })
                .filter(|(_, v)| v["last_active_at"].is_string())
                .map(|(packet, v)| (packet, v["prompt_count"].as_u64()))
                .collect()
        };
        let payload = r#"{"session_id":"s-1","cwd":"/work/boss","hook_event_name":"UserPromptSubmit","prompt":"hi"}"#;
        (leg.break_it)(&f, &s);
        let (code, _, err) = f.run("prompt-submit.sh", payload, true);
        assert_eq!(
            f.root.join("mv-fired").exists(),
            leg.fires,
            "{name}: the planted fault fired: {err}"
        );
        let first = beats();
        match leg.beats {
            Some((packet, count)) => {
                assert_eq!(code, 0, "{name}: {err}");
                assert_eq!(
                    first,
                    [(packet.to_string(), count)],
                    "{name}: the faulted prompt's beat: {err}"
                );
                assert_eq!(
                    std::fs::read_to_string(s.join("packet")).unwrap().trim(),
                    packet,
                    "{name}: the beat goes to the packet the session remembers"
                );
                if count.is_none() {
                    assert!(
                        err.contains("could not be saved"),
                        "{name}: the journal says what was not saved: {err}"
                    );
                }
            }
            None => assert!(
                code != 0 && first.is_empty(),
                "{name}: the hook died before its beat: {code} {first:?}"
            ),
        }
        (leg.mend_it)(&f, &s);
        let (code, _, err) = f.run("prompt-submit.sh", payload, true);
        assert_eq!(code, 0, "{name}: {err}");
        assert_eq!(
            beats()[first.len()..],
            [(MINE.to_string(), Some(leg.then))],
            "{name}: the next prompt is on the continuation, its count kept: {err}"
        );
        assert_eq!(
            std::fs::read_to_string(s.join("packet")).unwrap().trim(),
            MINE,
            "{name}"
        );
    }
}

/// The same rule for a successor the hook files (review dfb11dd6): the
/// filing is on the record before it can be remembered, so a filing the
/// session could not remember is named in the journal, beaten without a
/// count — the saved one is another packet's — and ADOPTED by the next
/// prompt, never filed twice.
#[test]
fn a_successor_that_could_not_be_remembered_is_adopted_by_the_next_prompt() {
    const SUCCESSOR: &str = "9c0d1e2f-0000-4000-8000-00000000beef";
    let f = Fixture::new("successor-unremembered");
    f.stub_boss(false);
    let s = f.state.join("s-1");
    std::fs::create_dir_all(s.join("prompts")).unwrap();
    std::fs::write(s.join("packet"), format!("{SESSION}\n")).unwrap();
    f.answer(
        SESSION,
        &format!(
            r#"{{"id":"{SESSION}","kind":"work-session","status":"closed","metadata":{{"opened_by":"emp-david","prompt_count":253}},"steps":[{{"id":"st-active","spec_slug":"active","status":"completed"}}]}}"#
        ),
    );
    f.no_continuation(SESSION, "emp-david");
    std::fs::write(f.root.join("filed-id"), SUCCESSOR).unwrap();
    let payload = r#"{"session_id":"s-1","cwd":"/work/boss","hook_event_name":"UserPromptSubmit","prompt":"hi"}"#;
    let (code, _, err) = f.run("prompt-submit.sh", payload, true);
    assert_eq!(code, 0, "{err}");
    assert!(
        err.contains(&format!("{SUCCESSOR} is filed and not remembered")),
        "the journal names what it left: {err}"
    );
    let calls = f.calls("boss-calls");
    assert_eq!(calls.len(), 4, "file, point, beat, window: {calls:?}");
    assert_eq!(&calls[2].0[..3], ["job", "patch", SUCCESSOR]);
    let beat: serde_json::Value = serde_json::from_str(&calls[2].1).expect("JSON");
    assert!(
        beat["last_active_at"].is_string() && beat.get("prompt_count").is_none(),
        "no count is sent that was not saved for this packet: {beat}"
    );

    f.answer(
        &naming("predecessor", SESSION),
        &format!(
            r#"{{"total":1,"data":[{{"id":"{SUCCESSOR}","status":"open","metadata":{{"opened_by":"emp-david","predecessor":"{SESSION}","prompt_count":0}}}}]}}"#
        ),
    );
    std::fs::remove_dir(s.join("prompts")).unwrap();
    let (code, _, err) = f.run("prompt-submit.sh", payload, true);
    assert_eq!(code, 0, "{err}");
    let calls = f.calls("boss-calls");
    assert_eq!(calls.len(), 7, "point, beat, window — no filing: {calls:?}");
    assert_eq!(&calls[5].0[..3], ["job", "patch", SUCCESSOR]);
    let beat: serde_json::Value = serde_json::from_str(&calls[5].1).expect("JSON");
    assert_eq!(beat["prompt_count"], 1);
    assert_eq!(
        std::fs::read_to_string(s.join("packet")).unwrap().trim(),
        SUCCESSOR
    );
}

/// ONE SESSION'S COUNT IS COUNTED UNDER ITS LOCK (review 1099f09f,
/// 2026-11-29). A prompt that waited five seconds and did not get its
/// session's lock went on to read, raise and save the same counter the
/// holder was saving, so two prompts both sent 42 and both retained 42,
/// on a packet already open and on the first beat after an adoption
/// alike; and both wrote the one payload file, so the late prompt's
/// could be what the holder's patch read. Each leg stops the holder at
/// one point inside the counted beat, with the real lock held, and runs
/// a second prompt to its timeout beside it: that prompt beats the
/// instant alone and saves nothing, the holder's beat carries the count
/// it saved, and the third prompt goes on from it. The control runs the
/// same three in turn, every one counted.
#[test]
fn a_prompt_without_its_sessions_lock_beats_and_counts_nothing() {
    const MINE: &str = "c8918260-665a-4aa6-814f-99bd07db9d57";
    const PAYLOAD: &str = r#"{"session_id":"s-1","cwd":"/work/boss","hook_event_name":"UserPromptSubmit","prompt":"hi"}"#;
    struct Leg {
        name: &'static str,
        /// The packet the session remembers when the first prompt lands:
        /// SESSION is ended and MINE continues it.
        from: &'static str,
        saved: &'static str,
        /// Where the first prompt stops, or nowhere.
        hold: Option<&'static str>,
    }
    let legs = [
        Leg {
            name: "in turn, an open packet (the control)",
            from: MINE,
            saved: "41",
            hold: None,
        },
        Leg {
            name: "in turn, an adoption (the control)",
            from: SESSION,
            saved: "7",
            hold: None,
        },
        Leg {
            name: "the holder in its counter save, an open packet",
            from: MINE,
            saved: "41",
            hold: Some("mv-hold"),
        },
        Leg {
            name: "the holder in its counter save, an adoption",
            from: SESSION,
            saved: "7",
            hold: Some("mv-hold"),
        },
        Leg {
            name: "the holder before its payload is read",
            from: MINE,
            saved: "41",
            hold: Some("patch-hold"),
        },
    ];
    let run_leg = |i: usize, leg: &Leg| {
        let name = leg.name;
        let f = Fixture::new(&format!("lockless-{i}"));
        f.stub_boss(false);
        stub_mv(&f);
        std::fs::write(f.root.join("mv-plan"), "holds the count").unwrap();
        let s = f.state.join("s-1");
        std::fs::create_dir_all(&s).unwrap();
        std::fs::write(s.join("packet"), format!("{}\n", leg.from)).unwrap();
        std::fs::write(s.join("prompts"), format!("{} {}\n", leg.from, leg.saved)).unwrap();
        f.answer(
            SESSION,
            &format!(
                r#"{{"id":"{SESSION}","kind":"work-session","status":"closed","metadata":{{"opened_by":"emp-david","prompt_count":7}},"steps":[{{"id":"st-active","spec_slug":"active","status":"completed"}}]}}"#
            ),
        );
        f.answer(
            MINE,
            &format!(
                r#"{{"id":"{MINE}","kind":"work-session","status":"open","metadata":{{"opened_by":"emp-david","prompt_count":41}},"steps":[{{"id":"st-active","spec_slug":"active","status":"ready"}}]}}"#
            ),
        );
        f.no_continuation(SESSION, "emp-david");
        f.answer(
            &naming("previous_session", SESSION),
            &format!(
                r#"{{"total":1,"data":[{{"id":"{MINE}","status":"open","metadata":{{"opened_by":"emp-david","previous_session":"{SESSION}","prompt_count":41}}}}]}}"#
            ),
        );
        // Every beat so far, uncounted ones first.
        let beats = || -> Vec<(Option<u64>, String)> {
            let mut all: Vec<_> = f
                .calls("boss-calls")
                .iter()
                .filter(|(a, body)| {
                    a.len() > 2 && a[..2] == ["job", "patch"] && body.contains("last_active_at")
                })
                .map(|(a, body)| {
                    let v: serde_json::Value = serde_json::from_str(body).expect("JSON");
                    (v["prompt_count"].as_u64(), a[2].clone())
                })
                .collect();
            all.sort();
            all
        };
        let saved = || std::fs::read_to_string(s.join("prompts")).unwrap();
        let prompt = || f.run("prompt-submit.sh", PAYLOAD, true);
        let mine = |n: Option<u64>| (n, MINE.to_string());

        let Some(hold) = leg.hold else {
            for n in [42, 43, 44] {
                let (code, _, err) = prompt();
                assert_eq!(code, 0, "{name}: {err}");
                assert_eq!(saved(), format!("{MINE} {n}\n"), "{name}");
            }
            assert_eq!(beats(), [42, 43, 44].map(|n| mine(Some(n))), "{name}");
            return;
        };
        let hold = f.root.join(hold);
        boss_testing::create_dir(&hold);
        let (first, second, during) = std::thread::scope(|t| {
            let holder = t.spawn(prompt);
            let mut waited = 0;
            while !hold.join("taken").is_dir() && waited < 200 {
                std::thread::sleep(std::time::Duration::from_millis(100));
                waited += 1;
            }
            let held = hold.join("taken").is_dir();
            let before = saved();
            let second = prompt();
            let after = saved();
            std::fs::write(hold.join("release"), "").unwrap();
            let first = holder.join().expect("the holder");
            (first, second, (held, before, after))
        });
        let (held, before, after) = during;
        assert!(held, "{name}: the planted hold was reached: {}", first.2);
        assert_eq!(
            (first.0, second.0),
            (0, 0),
            "{name}: {} {}",
            first.2,
            second.2
        );
        assert_eq!(
            before, after,
            "{name}: the prompt without the lock saved no count"
        );
        assert!(
            second.2.contains("past 5 s") && second.2.contains("counts nothing"),
            "{name}: the journal says the prompt is not counted: {}",
            second.2
        );
        assert_eq!(
            beats(),
            [mine(None), mine(Some(42))],
            "{name}: the instant alone beside the holder's count: {} {}",
            first.2,
            second.2
        );
        assert_eq!(saved(), format!("{MINE} 42\n"), "{name}");
        let (code, _, err) = prompt();
        assert_eq!(code, 0, "{name}: {err}");
        assert_eq!(
            beats(),
            [mine(None), mine(Some(42)), mine(Some(43))],
            "{name}: the next prompt counts on from the holder's: {err}"
        );
        let left: Vec<_> = walkdir(&s)
            .into_iter()
            .filter(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("heartbeat"))
            })
            .collect();
        assert!(left.is_empty(), "{name}: a payload was left: {left:?}");
    };
    std::thread::scope(|t| {
        for (i, leg) in legs.iter().enumerate() {
            let run_leg = &run_leg;
            t.spawn(move || run_leg(i, leg));
        }
    });
}

/// The same prompt beats what the session remembers when its wait ENDS:
/// the holder it waited for may have adopted a continuation meanwhile,
/// and a packet read before the wait is the ended one. The stub `flock`
/// is that holder — it moves the session, and never gives the lock up.
#[test]
fn a_prompt_that_lost_the_wait_beats_the_packet_remembered_then() {
    const MINE: &str = "c8918260-665a-4aa6-814f-99bd07db9d57";
    let f = Fixture::new("lockless-moved");
    f.stub_boss(false);
    let s = f.state.join("s-1");
    std::fs::create_dir_all(&s).unwrap();
    std::fs::write(s.join("packet"), format!("{SESSION}\n")).unwrap();
    std::fs::write(s.join("prompts"), format!("{SESSION} 7\n")).unwrap();
    write_exec(
        &f.bin.join("flock"),
        &format!(
            "#!/usr/bin/env bash\nprintf '%s\\n' {MINE} > '{0}/packet'\nprintf '%s\\n' '{MINE} 42' > '{0}/prompts'\nexit 1\n",
            s.display()
        ),
    );
    let payload = r#"{"session_id":"s-1","cwd":"/work/boss","hook_event_name":"UserPromptSubmit","prompt":"hi"}"#;
    let (code, _, err) = f.run("prompt-submit.sh", payload, true);
    assert_eq!(code, 0, "{err}");
    let calls = f.calls("boss-calls");
    assert_eq!(calls.len(), 2, "a beat and a window read: {calls:?}");
    assert_eq!(&calls[0].0[..3], ["job", "patch", MINE], "{err}");
    let beat: serde_json::Value = serde_json::from_str(&calls[0].1).expect("JSON");
    assert!(
        beat["last_active_at"].is_string() && beat.get("prompt_count").is_none(),
        "{beat}"
    );
    assert_eq!(calls[1].0, ["session", "window", MINE]);
    assert_eq!(
        std::fs::read_to_string(s.join("prompts")).unwrap(),
        format!("{MINE} 42\n"),
        "the holder's count stands"
    );
    assert!(f.calls("api-calls").is_empty(), "nothing is judged: {err}");
}

fn walkdir(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(walkdir(&p));
            } else {
                out.push(p);
            }
        }
    }
    out
}

fn agent_payload(event: &str, prompt: &str, extra: &str) -> String {
    format!(
        r#"{{"session_id":"s-1","cwd":"/work/boss","hook_event_name":"{event}","tool_name":"Agent","tool_use_id":"toolu_01","tool_input":{{"prompt":"{prompt}","description":"build"}}{extra}}}"#
    )
}

#[test]
fn agent_start_dispatches_through_the_door_and_hands_back_its_answer() {
    let f = Fixture::new("agent-start");
    f.stub_boss(false);
    std::fs::create_dir_all(f.state.join("s-1")).unwrap();
    std::fs::write(f.state.join("s-1").join("packet"), format!("{SESSION}\n")).unwrap();
    let (code, out, err) = f.run(
        "agent-start.sh",
        &agent_payload("PreToolUse", "Build it.\\nPacket: da925366", ""),
        true,
    );
    assert_eq!(code, 0, "{err}");
    let answer: serde_json::Value = serde_json::from_str(&out)
        .unwrap_or_else(|e| panic!("stdout is the verb's answer, only: {e}: {out:?}"));
    assert_eq!(answer["hookSpecificOutput"]["hookEventName"], "PreToolUse");
    let calls = f.calls("boss-calls");
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].0, ["dispatch", SESSION, "--from-hook"]);
    assert!(
        calls[0].1.contains("\"tool_name\":\"Agent\""),
        "the payload is piped through verbatim"
    );
    assert_eq!(
        std::fs::read_to_string(f.state.join("s-1").join("runs").join("toolu_01"))
            .expect("the run is remembered under the call")
            .trim(),
        RUN
    );
    assert!(
        !err.contains("agent_run="),
        "the run line is consumed, not echoed: {err}"
    );

    // No packet in the prompt: the door counts it, the hook prints
    // nothing, and no run is remembered.
    let (code, out, _) = f.run(
        "agent-start.sh",
        &agent_payload("PreToolUse", "Find where the yard reads gate-runs.", ""),
        true,
    );
    assert_eq!(code, 0);
    assert_eq!(out, "");
    assert!(!f.state.join("s-1").join("runs").join("toolu_02").exists());
    // No session packet at all: the door is still called, with `-`.
    let f2 = Fixture::new("agent-start-no-session");
    f2.stub_boss(false);
    let (code, _, _) = f2.run(
        "agent-start.sh",
        &agent_payload("PreToolUse", "Packet: da925366", ""),
        true,
    );
    assert_eq!(code, 0);
    assert_eq!(
        f2.calls("boss-calls")[0].0,
        ["dispatch", "-", "--from-hook"]
    );
}

/// WHAT THIS SESSION LOADED, snapshotted at the one moment Claude Code
/// reads the definitions directory (backlog e1c4dc93). A car that adds
/// `.claude/agents/effort-high.md` lands under sessions already
/// running; those sessions cannot load it, and the dispatch door would
/// name it on the Agent call. Measured live 2026-09-22: the harness
/// answers `Agent type 'effort-ultra-nonexistent' not found. Available
/// agents: …` — loud and immediate, never a silent fallback — but only
/// after the door has claimed the step and filed the run. The snapshot
/// is what lets the door refuse first instead. A RESUME loads the
/// directory again, so it is written there too.
#[test]
fn session_start_snapshots_the_definitions_this_session_loaded() {
    let f = Fixture::new("start-definitions");
    f.stub_boss(false);
    let project = f.root.join("project");
    let agents = project.join(".claude").join("agents");
    boss_testing::create_dir(&agents);
    for name in ["effort-low", "effort-medium"] {
        std::fs::write(agents.join(format!("{name}.md")), "---\n").expect("a definition");
    }
    std::fs::write(agents.join("notes.txt"), "not a definition").expect("a stray file");

    let (code, _, err) = f.run(
        "session-start.sh",
        &start_payload_in("startup", &project),
        true,
    );
    assert_eq!(code, 0, "{err}");
    let snapshot = f.state.join("s-1").join("definitions");
    let loaded = std::fs::read_to_string(&snapshot).expect("the snapshot is written");
    let mut names: Vec<&str> = loaded.split_whitespace().collect();
    names.sort_unstable();
    assert_eq!(names, ["effort-low", "effort-medium"], "{loaded:?}");

    // A resume reads the directory again — and the definition that
    // landed since is in the snapshot the resumed session gets.
    std::fs::write(agents.join("effort-high.md"), "---\n").expect("a third definition");
    let (code, _, err) = f.run(
        "session-start.sh",
        &start_payload_in("resume", &project),
        true,
    );
    assert_eq!(code, 0, "{err}");
    let loaded = std::fs::read_to_string(&snapshot).expect("the snapshot is rewritten");
    assert!(
        loaded.split_whitespace().any(|n| n == "effort-high"),
        "{loaded:?}"
    );

    // No definitions directory at all: an EMPTY snapshot, which says
    // this session loaded none — not an ABSENT one, which says nothing
    // is known and refuses nothing.
    let f2 = Fixture::new("start-definitions-absent");
    f2.stub_boss(false);
    let bare = f2.root.join("bare");
    boss_testing::create_dir(&bare);
    let (code, _, err) = f2.run(
        "session-start.sh",
        &start_payload_in("startup", &bare),
        true,
    );
    assert_eq!(code, 0, "{err}");
    let snapshot = f2.state.join("s-1").join("definitions");
    assert!(
        snapshot.is_file(),
        "the snapshot exists even when the directory does not"
    );
    assert_eq!(
        std::fs::read_to_string(&snapshot).expect("readable").trim(),
        ""
    );
}

/// The dispatch door reads the snapshot through the environment, so
/// the hook that has the session's state directory is the one that
/// names the file (backlog e1c4dc93).
#[test]
fn agent_start_hands_the_door_this_sessions_definitions() {
    let f = Fixture::new("agent-start-definitions");
    f.stub_boss(false);
    std::fs::create_dir_all(f.state.join("s-1")).unwrap();
    std::fs::write(f.state.join("s-1").join("packet"), format!("{SESSION}\n")).unwrap();
    std::fs::write(f.state.join("s-1").join("definitions"), "effort-high\n").unwrap();
    let (code, _, err) = f.run(
        "agent-start.sh",
        &agent_payload("PreToolUse", "Build it.\\nPacket: da925366", ""),
        true,
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        f.definitions_env(0),
        f.state
            .join("s-1")
            .join("definitions")
            .display()
            .to_string()
    );
}

/// THE DENY IS ON THE HOOK'S OWN STDOUT BEFORE THE VERB DOES ANYTHING
/// ELSE (design 11b9d856, review cbe998fe of car 97fac683). A dispatch
/// refused after its claim writes its deny and only then ends its run
/// and releases its step. The hook used to take the verb's stdout into
/// `answer=$(…)` and print it after the verb had exited, so the verb's
/// flush reached a shell buffer, not the harness — an interrupted hook
/// could leave the release done and no deny delivered. The verb now
/// writes onto the hook's own stdout, and the hook says so with
/// `BOSS_HOOK_ANSWER_IS_HOOK_STDOUT=1`; without that word the verb
/// releases nothing. Pinned through the real script: the stub writes a
/// deny, then reads the hook's stdout file at the moment a release
/// would follow, and the deny must already be in it.
#[test]
fn agent_start_hands_the_verb_its_own_stdout_so_a_deny_lands_before_any_release() {
    let f = Fixture::new("agent-start-deny-order");
    let seen = f.root.join("at-release");
    let env_seen = f.root.join("direct-env");
    let outer = f.root.join("hook-stdout");
    let deny = r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"refused after its claim"}}"#;
    write_exec(
        &f.bin.join("boss"),
        &format!(
            "#!/usr/bin/env bash\n\
             cat > /dev/null\n\
             printf '%s' \"${{BOSS_HOOK_ANSWER_IS_HOOK_STDOUT:-}}\" > \"{env_seen}\"\n\
             printf '%s' '{deny}'\n\
             cat \"{outer}\" > \"{seen}\"\n\
             exit 0\n",
            env_seen = env_seen.display(),
            outer = outer.display(),
            seen = seen.display(),
        ),
    );
    std::fs::create_dir_all(f.state.join("s-1")).unwrap();
    std::fs::write(f.state.join("s-1").join("packet"), format!("{SESSION}\n")).unwrap();
    let mut child = Command::new(repo_root().join(HOOKS).join("agent-start.sh"))
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", f.bin.display()))
        .env("HOME", &f.root)
        .env("BOSS_HOOK_STATE", &f.state)
        .env("BOSS_ACTOR", "emp-david")
        .stdin(Stdio::piped())
        .stdout(Stdio::from(
            std::fs::File::create(&outer).expect("the hook's stdout file"),
        ))
        .stderr(Stdio::piped())
        .spawn()
        .expect("run agent-start.sh");
    feed_stdin(
        &mut child,
        agent_payload("PreToolUse", "Build it.\\nPacket: da925366", "").as_bytes(),
    );
    let out = child.wait_with_output().expect("wait");
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(&env_seen).expect("the stub ran"),
        "1",
        "the hook declares that the verb's stdout is its own"
    );
    assert_eq!(
        std::fs::read_to_string(&seen).expect("the stub read the hook's stdout"),
        deny,
        "the deny is on the hook's stdout before the verb's next act"
    );
    assert_eq!(
        std::fs::read_to_string(&outer).expect("the hook's stdout"),
        deny,
        "the answer reaches the harness once, and nothing else does"
    );
}

#[test]
fn agent_stop_reports_the_run_it_remembered() {
    let f = Fixture::new("agent-stop");
    f.stub_boss(false);
    let runs = f.state.join("s-1").join("runs");
    std::fs::create_dir_all(&runs).unwrap();
    std::fs::write(runs.join("toolu_01"), format!("{RUN}\n")).unwrap();
    let response = r#","tool_response":{"status":"completed","agentId":"a4d2","content":[{"type":"text","text":"Packet da925366: branch feat/x, sha abc, gate 1234."},{"type":"text","text":"Nothing worth a follow-up."}],"totalTokens":12450,"totalDurationMs":48211,"usage":{"input_tokens":8320,"output_tokens":4130}}"#;
    let (code, out, err) = f.run(
        "agent-stop.sh",
        &agent_payload("PostToolUse", "Packet: da925366", response),
        true,
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "");
    let calls = f.calls("boss-calls");
    assert_eq!(calls.len(), 1, "{calls:?}");
    let argv = &calls[0].0;
    assert_eq!(&argv[..3], ["dispatch", RUN, "--report"]);
    let after = |flag: &str| {
        argv.iter()
            .position(|a| a == flag)
            .map(|i| argv[i + 1].clone())
    };
    let summary = after("--summary").expect("--summary");
    assert!(summary.contains("branch feat/x, sha abc") && summary.contains("Nothing worth"));
    assert_eq!(after("--tokens").as_deref(), Some("8320,4130"));
    assert!(!runs.join("toolu_01").exists(), "reported once");

    // A call the start hook never recorded is not reported.
    let (code, _, _) = f.run(
        "agent-stop.sh",
        &agent_payload("PostToolUse", "x", response),
        true,
    );
    assert_eq!(code, 0);
    assert_eq!(f.calls("boss-calls").len(), 1);
}

/// A BACKGROUND Agent call returns at LAUNCH: a status and an agent id,
/// no text, no usage. That is not a handback, and reporting it as one
/// put "(the Agent tool returned no text)" and a zero-token finish
/// record on every run packet a minute into the run; the run then
/// landed on that pair — `reported` completed with the placeholder as
/// its summary and an `agent_runs` row holding no count — and the
/// agent's own report, with the real usage, was refused. Measured on 21
/// of the 56 runs of 2026-10-08 (backlog b5a3a174; ec97dbeb named the
/// cause on 2026-10-01). The hook reports what the tool handed back or
/// nothing: the run it remembered stays remembered, and the agent's own
/// `boss dispatch --report` is the report.
#[test]
fn agent_stop_does_not_report_a_launch_that_handed_nothing_back() {
    let f = Fixture::new("agent-stop-launch");
    f.stub_boss(false);
    let runs = f.state.join("s-1").join("runs");
    std::fs::create_dir_all(&runs).unwrap();
    for (n, response) in [
        r#","tool_response":{"status":"async_launched","agentId":"a4d2","isAsync":true}"#,
        r#","tool_response":{"status":"completed","agentId":"a4d2","content":[]}"#,
        r#","tool_response":{"status":"completed","content":[{"type":"text","text":"  \n "}]}"#,
        r#","tool_response":"""#,
        "",
    ]
    .into_iter()
    .enumerate()
    {
        std::fs::write(runs.join("toolu_01"), format!("{RUN}\n")).unwrap();
        let (code, out, err) = f.run(
            "agent-stop.sh",
            &agent_payload("PostToolUse", "Packet: da925366", response),
            true,
        );
        assert_eq!(code, 0, "case {n}: {err}");
        assert_eq!(out, "", "case {n}");
        assert!(
            f.calls("boss-calls").is_empty(),
            "case {n}: nothing was handed back, so nothing is reported: {:?}",
            f.calls("boss-calls")
        );
        assert!(
            err.contains("handed back no text") && err.contains(RUN),
            "case {n}: the journal says why, naming the run: {err}"
        );
        assert!(
            runs.join("toolu_01").exists(),
            "case {n}: the run was not reported, so it is still remembered"
        );
    }
}

#[test]
fn session_end_completes_active_as_clean_through_boss_api() {
    let f = Fixture::new("end");
    f.stub_boss(false);
    std::fs::create_dir_all(f.state.join("s-1")).unwrap();
    std::fs::write(f.state.join("s-1").join("packet"), format!("{SESSION}\n")).unwrap();
    let payload = r#"{"session_id":"s-1","cwd":"/work/boss","hook_event_name":"SessionEnd","reason":"prompt_input_exit"}"#;
    let (code, out, err) = f.run("session-end.sh", payload, true);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "");
    let calls = f.calls("api-calls");
    assert!(calls.len() >= 2, "{calls:?}");
    assert_eq!(
        calls[0].0,
        ["GET".to_string(), format!("/api/jobs/{SESSION}")]
    );
    // Two writes, the key through the step merge door and then the
    // status alone (backlog e39a9d2a, Stage 2): the step PUT used to
    // carry the step's whole read metadata back beside `ended`.
    assert_eq!(
        calls[1].0[..2],
        [
            "PATCH".to_string(),
            format!("/api/jobs/{SESSION}/steps/st-active/metadata")
        ]
    );
    let merged: serde_json::Value = serde_json::from_str(&calls[1].1).expect("merge body is JSON");
    assert_eq!(
        merged,
        serde_json::json!({"ended": "clean"}),
        "only the hook's own key rides the merge door"
    );
    assert_eq!(
        calls[2].0[..2],
        [
            "PUT".to_string(),
            format!("/api/jobs/{SESSION}/steps/st-active")
        ]
    );
    let body: serde_json::Value = serde_json::from_str(&calls[2].1).expect("PUT body is JSON");
    assert_eq!(
        body,
        serde_json::json!({"status": "completed"}),
        "the step PUT carries the status alone, never a metadata body"
    );
    let patch = calls
        .iter()
        .find(|(a, _)| a[0] == "PATCH" && a[1] == format!("/api/jobs/{SESSION}/metadata"))
        .expect("ended_at is written");
    let md: serde_json::Value = serde_json::from_str(&patch.1).expect("PATCH body is JSON");
    assert_eq!(md["end_reason"], "prompt_input_exit");
    assert!(md["ended_at"].as_str().is_some_and(|t| t.ends_with('Z')));
    assert!(
        !f.state.join("s-1").exists(),
        "the session's state is cleared"
    );
}

/// A seat's turn is not its session's end (review ce8970ce B1): Claude
/// Code -p fires SessionEnd at the end of EVERY turn, so under
/// infra/dev/factory-loop.sh, which marks its turns BOSS_SEAT, the hook
/// writes nothing and keeps the session's state — the seat's loop owns
/// the packet and ends it itself, through this hook unmarked.
#[test]
fn session_end_leaves_a_seats_session_open_for_its_loop() {
    let f = Fixture::new("end-seat");
    f.stub_boss(false);
    std::fs::create_dir_all(f.state.join("s-1")).unwrap();
    std::fs::write(f.state.join("s-1").join("packet"), format!("{SESSION}\n")).unwrap();
    let payload = r#"{"session_id":"s-1","cwd":"/work/boss","hook_event_name":"SessionEnd","reason":"other"}"#;
    let (code, out, err) = f.run_with(
        "session-end.sh",
        payload,
        true,
        &[("BOSS_SEAT", "claude-b-factory")],
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "");
    assert!(
        f.calls("api-calls").is_empty(),
        "a seat's turn end writes nothing: {:?}",
        f.calls("api-calls")
    );
    assert!(
        f.state.join("s-1").join("packet").is_file(),
        "the seat's next turn finds its packet"
    );
    assert!(
        err.contains("seat claude-b-factory") && err.contains("stays open"),
        "{err}"
    );
}

/// A session ending while the pod's `boss-api` is a stale copy still
/// ends clean — and says it wrote past a stale door, on a line of its
/// own (backlog 584dc9da). Since 0b36dd65 a stale door REFUSES a write
/// with exit 78, and the pod's checkout was behind for most of
/// 2026-09-19, so without the override most sessions would fall to
/// the clock at the one moment nobody reads the journal. The distinct
/// line keeps the override countable: if closing a session past a
/// stale door is ever the wrong call, how often it happened is in the
/// journal rather than re-derived.
#[test]
fn session_end_writes_past_a_stale_door_and_says_so() {
    let f = Fixture::new("end-stale");
    f.stub_boss(false);
    f.make_boss_api_stale();
    std::fs::create_dir_all(f.state.join("s-1")).unwrap();
    std::fs::write(f.state.join("s-1").join("packet"), format!("{SESSION}\n")).unwrap();
    let payload = r#"{"session_id":"s-1","cwd":"/work/boss","hook_event_name":"SessionEnd","reason":"logout"}"#;
    let (code, out, err) = f.run("session-end.sh", payload, true);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "");
    let calls = f.calls("api-calls");
    assert!(
        calls.iter().any(|(a, _)| a[0] == "PUT"),
        "the step is still completed: {calls:?}"
    );
    for (n, (argv, _)) in calls.iter().enumerate() {
        assert_eq!(
            f.api_freshness(n),
            "off",
            "boss-api {argv:?} ran without the override, so a stale door refuses it"
        );
    }
    assert!(
        err.contains("past a stale door"),
        "the write past a stale door is reported on its own line: {err}"
    );
    assert!(err.contains("ended clean"), "{err}");
}

/// A fresh door ends the session without the stale-door line — the
/// line counts stale doors, not session ends.
#[test]
fn session_end_on_a_fresh_door_says_nothing_about_freshness() {
    let f = Fixture::new("end-fresh");
    f.stub_boss(false);
    std::fs::create_dir_all(f.state.join("s-1")).unwrap();
    std::fs::write(f.state.join("s-1").join("packet"), format!("{SESSION}\n")).unwrap();
    let payload = r#"{"session_id":"s-1","cwd":"/work/boss","hook_event_name":"SessionEnd","reason":"logout"}"#;
    let (code, _, err) = f.run("session-end.sh", payload, true);
    assert_eq!(code, 0, "{err}");
    assert!(!err.contains("stale door"), "{err}");
    assert!(err.contains("ended clean"), "{err}");
}

/// Every hook exits 0 with a failing `boss`, with no `boss` on PATH,
/// and with a payload that is not JSON — and prints nothing on stdout.
#[test]
fn every_hook_exits_zero_whatever_the_door_answers() {
    let payloads: Vec<(&str, String)> = vec![
        ("session-start.sh", start_payload("startup")),
        (
            "prompt-submit.sh",
            r#"{"session_id":"s-1","hook_event_name":"UserPromptSubmit","prompt":"hi"}"#.into(),
        ),
        (
            "agent-start.sh",
            agent_payload("PreToolUse", "Packet: da925366", ""),
        ),
        (
            "agent-stop.sh",
            agent_payload("PostToolUse", "Packet: da925366", ""),
        ),
        (
            "session-end.sh",
            r#"{"session_id":"s-1","hook_event_name":"SessionEnd","reason":"other"}"#.into(),
        ),
    ];
    for (hook, payload) in &payloads {
        let f = Fixture::new(&format!("fail-{hook}"));
        f.stub_boss(true);
        std::fs::create_dir_all(f.state.join("s-1").join("runs")).unwrap();
        std::fs::write(f.state.join("s-1").join("packet"), format!("{SESSION}\n")).unwrap();
        std::fs::write(
            f.state.join("s-1").join("runs").join("toolu_01"),
            format!("{RUN}\n"),
        )
        .unwrap();
        let (code, out, err) = f.run(hook, payload, true);
        assert_eq!(code, 0, "{hook} with a failing boss: {err}");
        assert_eq!(out, "", "{hook} printed on stdout with a failing boss");

        let (code, out, _) = f.run(hook, payload, false);
        assert_eq!(code, 0, "{hook} with no boss on PATH");
        assert_eq!(out, "", "{hook} printed on stdout with no boss");

        let (code, out, _) = f.run(hook, "not json at all", true);
        assert_eq!(code, 0, "{hook} with a payload that is not JSON");
        assert_eq!(out, "");
    }
}
