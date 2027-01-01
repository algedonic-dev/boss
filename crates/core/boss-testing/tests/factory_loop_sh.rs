//! `infra/dev/factory-loop.sh` — the factory's builder CLI, supervised
//! (backlog 628dc540, David's request 2026-10-28).
//!
//! On 2026-10-28 agent-codex stopped on a model-capacity limit twice
//! (about 06:42-19:20Z and 20:57-22:38Z) and nothing restarted it: the
//! interactive TUI waits at an error prompt and never exits. The loop
//! runs the CLI's non-interactive mode one turn at a time, relaunches a
//! failed or limited turn on the declared ladder (2, 5, 10, 20, then 30
//! minutes forever), resumes the session the first turn printed, and
//! writes a restart note on the factory's open work-session.
//!
//! Pinned against a fake CLI whose turns are scripted (STUB_TURNS, one
//! word per turn), a fake `sleep` that records what it was asked to wait
//! (FACTORY_SLEEP, so no case waits), and a fake `boss-api` door that
//! answers the session read and records each restart note's body. PATH
//! is the stubs, then the system's own tools.

use boss_testing::{create_dir, repo_root, scratch_dir, with_default_signals, write_exec};
use std::path::PathBuf;

const SCRIPT: &str = "infra/dev/factory-loop.sh";

const SESSION_ID: &str = "0199aaaa-bbbb-4ccc-8ddd-eeeeffff0000";

/// One turn per word of STUB_TURNS, counted in a file:
///   cap    — codex's own words for a limit, then exit 1;
///   capok  — the same words, then exit 0 (a limit a turn ended on);
///   fail   — exit 3 with nothing said;
///   ok     — a clean turn that MENTIONS builder capacity in its work;
///   relay  — a clean turn whose final message RELAYS the reason a
///            restart note gave (review 97bb7698 finding 4);
///   wsid   — a clean turn whose work prints a work-session id after
///            `session id: ` (finding 5);
///   load   — codex's own high-load error line, then exit 1;
///   noroll — what codex-cli 0.159.3 prints for a resume id it has no
///            rollout for (measured 2026-10-29, offline): one `Error:`
///            line, no header, exit 1;
///   big    — a clean turn whose work prints 60 lines (review 1c7ab966
///            N5: one long turn grew the log past its bound).
/// Every other turn prints the header codex prints, `session id: <uuid>`,
/// near its top. Two seams change the world DURING a turn (backlog
/// 774cc869): STUB_TOUCH names a file every turn appends to (a seat's
/// instructions rewritten while its conversation runs), and the turn
/// numbered STUB_ORDER_TURN replaces the work-session's `order` (or
/// STUB_ORDER_KEY) in the job body STUB_JOB, which the door answers
/// for `GET /api/jobs/sess-1`.
const CLI_STUB: &str = r#"#!/usr/bin/env bash
echo "cli $*" >> "$STUB_LOG"
cat > /dev/null
n=$(( $(cat "$STUB_COUNT" 2>/dev/null || echo 0) + 1 ))
echo "$n" > "$STUB_COUNT"
[ -n "${STUB_TOUCH:-}" ] && echo "rewritten during turn $n" >> "$STUB_TOUCH"
if [ "$n" = "${STUB_ORDER_TURN:-}" ]; then
  jq --arg key "${STUB_ORDER_KEY:-order}" '.metadata[$key].text = "replaced during turn"' "$STUB_JOB" > "$STUB_JOB.next"
  mv "$STUB_JOB.next" "$STUB_JOB"
fi
read -r -a turns <<< "$STUB_TURNS"
what=${turns[$((n - 1))]:-ok}
if [ "$what" = noroll ]; then
  echo "Error: thread/resume: thread/resume failed: no rollout found for thread id $STUB_SESSION_ID (code -32600)"
  exit 1
fi
echo "OpenAI Codex v0.159.3"
echo "--------"
echo "approval: never"
echo "session id: $STUB_SESSION_ID"
echo "--------"
case $what in
  cap) echo "ERROR: stream error: rate limit exceeded; flex capacity unavailable"; exit 1 ;;
  capok) echo "ERROR: You've hit your usage limit."; exit 0 ;;
  daily) echo "ERROR: Your daily limit was reached. Try again at 2026-11-30T08:15:00Z."; exit 1 ;;
  stale) echo 'ERROR: Session limit reached. Try again at 2026-11-30T01:00:00Z.'; exit 1 ;;
  distant) echo 'ERROR: Weekly limit reached. Try again at 2027-01-01T00:00:00Z.'; exit 1 ;;
  load) echo "ERROR: Codex is currently experiencing high load."; exit 1 ;;
  fail) exit 3 ;;
  ok) echo "factory turn done: three builder capacity slots in use"; exit 0 ;;
  relay) echo "turn done: resumed after the model rate or capacity limit in factory_restart_20261029T0100Z; car 788d2f06 parked"; exit 0 ;;
  wsid) echo "read my open work-session id: 243c9e91-4ab3-403c-a280-4dec3251096a"; exit 0 ;;
  big) for i in $(seq 1 60); do echo "work line $i: building, building, building"; done; exit 0 ;;
esac
"#;

/// The approval the loop runs every turn under (finding 8): spelled
/// here so each test can read a turn's command without it.
const POLICY: &str = r#" -c approval_policy="never""#;

const SLEEP_STUB: &str = r#"#!/usr/bin/env bash
echo "sleep $*" >> "$STUB_LOG"
"#;

const LIMIT_DATE_STUB: &str = r#"#!/usr/bin/env bash
if [ "$*" = '-u +%s' ]; then
  exec /usr/bin/date -u -d '2026-11-30T02:20:00Z' +%s
fi
exec /usr/bin/date "$@"
"#;

/// The pod's door, its streams split as the real one splits them: the
/// body on stdout, `HTTP:<code>` on stderr, exit 1 on a non-2xx.
const BOSS_API_STUB: &str = r#"#!/usr/bin/env bash
echo "boss-api $1 $2" >> "$STUB_LOG"
[ "${STUB_API_DOWN:-}" = 1 ] && { echo "curl: (7) Failed to connect" >&2; exit 7; }
case "$1 $2" in
  'GET /api/workflows/factory-seat-alarm'|'GET /api/agents'|'GET /api/jobs/assignments?for=me&held=own&limit=20'|'GET /api/jobs/sess-1'|'GET /api/jobs?kind=factory-seat-alarm&status=open&limit=10&metadata='*|'POST /api/jobs?if_no_open_subject=true'|'GET /api/jobs/alarm-'*|'PUT /api/jobs/alarm-'*'/steps/recovery-step'|'PUT /api/jobs/alarm-'*'/steps/notice-step')
    [ "${STUB_SEAT_ALARM:-}" != 1 ] || exec "${0%/*}/seat-alarm-api" "$@" ;;
esac
[ "$2" != /api/workflows/factory-seat-alarm ] || { echo "HTTP:404" >&2; exit 1; }
case "$2" in
  /api/jobs\?kind=factory-seat-alarm\&*) printf '%s\n' '{"data":[],"total":0}'; exit 0 ;;
esac
case "$1" in
  GET)
    if [ "$2" = /api/jobs/sess-1 ] && [ -n "${STUB_JOB:-}" ]; then cat "$STUB_JOB"
    else printf '{"data":[{"id":"sess-1"}],"total":1}\n'; fi
    echo "HTTP:200" >&2 ;;
  PATCH) { printf 'NOTE '; tr -d '\n' < "$3"; echo; } >> "$STUB_LOG"; echo "HTTP:200" >&2 ;;
  *) exit 9 ;;
esac
"#;

struct Fixture {
    root: PathBuf,
    stubs: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let root = scratch_dir(&format!("factory-loop-{name}"));
        let stubs = root.join("stubs");
        create_dir(&stubs);
        write_exec(&stubs.join("codex"), CLI_STUB);
        write_exec(&stubs.join("fake-sleep"), SLEEP_STUB);
        write_exec(&stubs.join("boss-api"), BOSS_API_STUB);
        write_exec(&stubs.join("seat-alarm-api"), SEAT_ALARM_API_STUB);
        std::fs::write(root.join("prompt.md"), "one factory turn\n").expect("write prompt");
        Self { root, stubs }
    }

    fn log_path(&self) -> PathBuf {
        self.root.join("stub.log")
    }

    fn loop_log(&self) -> PathBuf {
        self.root.join("home/factory-loop.log")
    }

    fn run(&self, turns: &str, max_turns: usize, env: &[(&str, &str)]) -> (i32, String) {
        self.run_seat(&[], turns, max_turns, env)
    }

    /// Run the loop with `args` (a seat, or nothing).
    fn run_seat(
        &self,
        args: &[&str],
        turns: &str,
        max_turns: usize,
        env: &[(&str, &str)],
    ) -> (i32, String) {
        // The `term` turn signals this loop, so it starts with default
        // dispositions, not whatever the runner handed the suite
        // (backlog 5f6a2cde): an ignored TERM would read as the loop's.
        let mut cmd = with_default_signals(repo_root().join(SCRIPT));
        cmd.args(args);
        cmd.env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", self.stubs.display()))
            .env("HOME", self.root.join("home"))
            .env("BOSS_DOOR_FRESHNESS", "off")
            .env("FACTORY_CLI", self.stubs.join("codex"))
            .env(
                "FACTORY_SEATS",
                repo_root().join("crates/core/boss-testing/tests/fixtures/factory-seat-table.txt"),
            )
            .env("FACTORY_SLEEP", self.stubs.join("fake-sleep"))
            .env("FACTORY_PROMPT_FILE", self.root.join("prompt.md"))
            // No case asks a CLI for its usage unless it says so.
            .env("FACTORY_USAGE", "/usr/bin/false")
            .env("FACTORY_LOG", self.loop_log())
            .env("FACTORY_MAX_TURNS", max_turns.to_string())
            .env("STUB_LOG", self.log_path())
            .env("STUB_COUNT", self.root.join("count"))
            .env("STUB_TURNS", turns)
            .env("STUB_SESSION_ID", SESSION_ID);
        for (k, v) in env {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("run factory-loop.sh");
        let merged = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.code().unwrap_or(-1), merged)
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.log_path()).unwrap_or_default()
    }

    fn lines(&self, prefix: &str) -> Vec<String> {
        self.log()
            .lines()
            .filter(|l| l.starts_with(prefix))
            .map(str::to_string)
            .collect()
    }

    fn sleeps(&self) -> Vec<String> {
        self.lines("sleep ")
    }

    /// Each turn's CLI command, with the approval override taken out
    /// (`the_loop_runs_every_turn_under_an_approval_nobody_must_give`
    /// pins that it is there).
    fn turns(&self) -> Vec<String> {
        self.lines("cli ")
            .iter()
            .map(|l| l.replace(POLICY, ""))
            .collect()
    }

    fn patches(&self) -> Vec<serde_json::Value> {
        self.lines("NOTE ")
            .iter()
            .map(|l| serde_json::from_str(&l["NOTE ".len()..]).expect("a note is JSON"))
            .collect()
    }

    /// The restart notes: every PATCH whose one key is `factory_restart_*`.
    fn notes(&self) -> Vec<serde_json::Value> {
        self.patches()
            .into_iter()
            .filter(|n| {
                n.as_object()
                    .is_some_and(|o| o.keys().any(|k| k.starts_with("factory_restart_")))
            })
            .collect()
    }

    /// The turn heartbeats: every PATCH carrying `factory_turn`.
    fn heartbeats(&self) -> Vec<serde_json::Value> {
        self.patches()
            .into_iter()
            .filter(|n| n.get("factory_turn").is_some())
            .collect()
    }
}

/// The number a body's `priority` is stored as, through the two readings
/// that decide it (backlog 9ca42fe5, design 67f17da0 D4): the wire's own
/// `Deserialize`, and the registry's setting, which refuses a word of the
/// old enum. Both must give one number.
fn stored_priority(body: &serde_json::Value) -> u16 {
    let wire: boss_core::job::Priority = serde_json::from_value(body["priority"].clone())
        .unwrap_or_else(|e| panic!("the wire refuses this priority: {e}\n{body}"));
    let named = body["priority"].as_str().expect("a priority by name");
    let set = boss_core::priority::bands()
        .expect("the tree's bands validate")
        .setting(named)
        .unwrap_or_else(|e| panic!("the door will refuse this priority: {e}\n{body}"));
    assert_eq!(wire.number(), set, "one number, read either way");
    set
}

// This fixture records the three doors and maintains the open packet
// projection, including status-only recovery. A second POST for an
// occupied subject is a failure in the fixture as well as in the API.
const SEAT_ALARM_API_STUB: &str = r#"#!/usr/bin/env bash
set -eu
alarm_dir=${STUB_LOG%/*}/alarms
mkdir -p "$alarm_dir"
case "$1 $2" in
  'GET /api/workflows/factory-seat-alarm')
    jq -n --argjson threshold "${STUB_ALARM_THRESHOLD:-3}" --argjson on_limit "${STUB_ALARM_ON_LIMIT:-true}" '
      {kind:"factory-seat-alarm",status:"active",
       metadata:{open_per_subject:"one",owner_role:"platform-admin",alarm:{consecutive_failures:$threshold,on_limit:$on_limit}}}' ;;
  'GET /api/agents')
    printf '%s\n' '{"data":[{"id":"agent-codex","aliases":[],"role":"platform-admin","stations":["engineering"]}],"total":1}' ;;
  'GET /api/jobs/assignments?for=me&held=own&limit=20')
    printf '%s\n' '{"for":{"held":"own","ids":["agent-codex"]},"data":[{"job_id":"waiting-job","step":{"spec_slug":"build","status":"ready"}}],"total":1}' ;;
  'GET /api/jobs/sess-1')
    printf '%s\n' '{"id":"sess-1","kind":"work-session","metadata":{"actor":"agent-codex","handoff":{"at":"2026-11-30T01:00:00Z"},"order":{"at":"2026-11-29T23:00:00Z","text":"old"},"david_order_20261130T020000Z":{"at":"2026-11-30T02:00:00Z","text":"check the next train"},"david_order_20261130T0230Z":{"at":{"raw":"not a timestamp"}},"david_order_unrelated":{"at":"2026-11-30T03:00:00Z"},"conductor_order_add_20261130T0215Z":{"text":"read the handoff"},"coordinator_order_add_20261130T022530Z":{"text":"read the ready steps"},"coordinator_order_add_20261130T0059Z":{"text":"an earlier order"},"coordinator_order_add_unrelated":{"text":"an unrelated key"}}}' ;;
  'GET /api/jobs?kind=factory-seat-alarm&status=open&limit=10&metadata='*)
    rows=()
    for file in "$alarm_dir"/alarm-*; do
      [ -f "$file" ] && rows+=("$file")
    done
    if [ "${#rows[@]}" -eq 0 ]; then
      printf '%s\n' '{"data":[],"total":0}'
    else
      jq -n '[inputs | select(.status=="open")] | {data:.,total:length}' "${rows[@]}"
    fi ;;
  'POST /api/jobs?if_no_open_subject=true')
    echo "ALARM $(jq -c . "$3")" >> "$STUB_LOG"
    cause=$(jq -er '.metadata.cause' "$3")
    file=$alarm_dir/alarm-$cause
    if [ -f "$file" ] && jq -e '.status=="open"' "$file" >/dev/null; then
      jq '{code:"open-subject-occupied",subject:.subject.id}' "$file"
      exit 1
    fi
    jq --arg id "alarm-$cause" '
      .id=$id | .owner_id="emp-david" | .steps=[
        {id:"notice-step",spec_slug:"notice",status:"ready",metadata:{notify_on_done:true}},
        {id:"recovery-step",spec_slug:"recover",status:"pending",assignee_id:null}]
    ' "$3" >"$file"
    jq '{id,admission:"if-no-open-subject"}' "$file" ;;
  'GET /api/jobs/alarm-'*) cat "$alarm_dir/${2##*/}" ;;
  'PUT /api/jobs/alarm-'*'/steps/notice-step')
    file=${2%/steps/notice-step}
    file=$alarm_dir/${file##*/}
    if [ "${STUB_FAIL_NOTICE_ONCE:-}" = 1 ] && [ ! -e "$file.refused" ]; then
      : >"$file.refused"
      exit 7
    fi
    echo "NOTICE $2 $(jq -cr '.owner_id' "$file")" >> "$STUB_LOG"
    jq '.steps[0].status="completed" | .steps[1].status="ready"' "$file" >"$file.next"
    mv "$file.next" "$file" ;;
  'PUT /api/jobs/alarm-'*'/steps/recovery-step')
    echo "RECOVER $2 $(jq -c . "$3")" >> "$STUB_LOG"
    file=$alarm_dir/${2%/steps/recovery-step}
    file=$alarm_dir/${file##*/}
    jq '.status="closed" | .steps[1].status="completed" | .metadata.outcome="recovered"' "$file" >"$file.next"
    mv "$file.next" "$file" ;;
  *) echo "unexpected seat-alarm call: $1 $2" >&2; exit 1 ;;
esac
"#;

#[test]
fn failed_turns_and_limits_file_once_per_cause_and_recover_on_a_clean_turn() {
    let f = Fixture::new("seat-alarm-episode");
    let (rc, out) = f.run(
        "fail fail fail fail cap cap ok ok",
        8,
        &[("STUB_SEAT_ALARM", "1")],
    );
    assert_eq!(rc, 0, "{out}");
    let alarms = f.lines("ALARM ");
    assert_eq!(alarms.len(), 2, "{out}\n{}", f.log());
    let alarm: serde_json::Value = serde_json::from_str(&alarms[0]["ALARM ".len()..]).unwrap();
    assert_eq!(
        alarm["owner_id"], "",
        "admission resolves the configured role"
    );
    assert_eq!(alarm["metadata"]["seat"], "codex-factory");
    assert_eq!(alarm["metadata"]["cause"], "turn-failure");
    assert_eq!(alarm["metadata"]["failed_turns"], 3);
    assert_eq!(
        alarm["metadata"]["unacknowledged_orders"][0]["key"],
        "david_order_20261130T0230Z"
    );
    assert_eq!(alarm["metadata"]["unacknowledged_order_count"], 4);
    assert_eq!(
        alarm["metadata"]["unacknowledged_orders"][1],
        serde_json::json!({
            "key": "coordinator_order_add_20261130T022530Z",
            "at": "2026-11-30T02:25:30Z"
        })
    );
    assert_eq!(
        alarm["metadata"]["unacknowledged_orders"][2]["key"],
        "conductor_order_add_20261130T0215Z"
    );
    assert_eq!(
        alarm["metadata"]["unacknowledged_orders"][3]["key"],
        "david_order_20261130T020000Z"
    );
    assert_eq!(
        alarm["metadata"]["unacknowledged_orders"][0]["at"],
        "2026-11-30T02:30:00Z"
    );
    assert_eq!(alarm["metadata"]["role"], "platform-admin");
    assert_eq!(
        alarm["metadata"]["waiting_work"][0]["job_id"],
        "waiting-job"
    );
    let limit: serde_json::Value = serde_json::from_str(&alarms[1]["ALARM ".len()..]).unwrap();
    assert_eq!(limit["metadata"]["cause"], "model-limit");
    for body in [&alarm, &limit] {
        assert_eq!(stored_priority(body), 800, "the number urgent became");
    }
    assert_eq!(f.lines("NOTICE ").len(), 2, "{out}\n{}", f.log());
    assert!(
        f.lines("NOTICE ")
            .iter()
            .all(|line| line.ends_with(" emp-david")),
        "{out}\n{}",
        f.log()
    );
    assert_eq!(f.lines("RECOVER ").len(), 2, "{out}\n{}", f.log());
}

#[test]
fn the_seat_alarm_reads_policy_from_the_active_workflow() {
    let f = Fixture::new("seat-alarm-policy");
    let (rc, out) = f.run(
        "cap fail ok",
        3,
        &[
            ("STUB_SEAT_ALARM", "1"),
            ("STUB_ALARM_THRESHOLD", "2"),
            ("STUB_ALARM_ON_LIMIT", "false"),
        ],
    );
    assert_eq!(rc, 0, "{out}");
    let alarms = f.lines("ALARM ");
    assert_eq!(alarms.len(), 1, "{out}\n{}", f.log());
    let alarm: serde_json::Value = serde_json::from_str(&alarms[0]["ALARM ".len()..]).unwrap();
    assert_eq!(alarm["metadata"]["cause"], "turn-failure");
    assert_eq!(alarm["metadata"]["failed_turns"], 2);
}

#[test]
fn a_clean_turn_reconciles_alarms_left_by_a_previous_supervisor() {
    let f = Fixture::new("seat-alarm-restart");
    let env = [("STUB_SEAT_ALARM", "1")];
    assert_eq!(f.run("cap", 1, &env).0, 0);
    assert_eq!(f.lines("ALARM ").len(), 1, "{}", f.log());
    assert!(f.lines("RECOVER ").is_empty(), "{}", f.log());
    assert_eq!(f.run("cap ok", 1, &env).0, 0);
    assert_eq!(f.lines("ALARM ").len(), 1, "{}", f.log());
    assert_eq!(f.lines("RECOVER ").len(), 1, "{}", f.log());
}

#[test]
fn a_filed_alarm_can_recover_its_notice_without_opening_a_twin() {
    let f = Fixture::new("seat-alarm-interrupted-notice");
    let env = [("STUB_SEAT_ALARM", "1"), ("STUB_FAIL_NOTICE_ONCE", "1")];
    let (rc, out) = f.run("cap cap ok", 3, &env);
    assert_eq!(rc, 0, "{out}");
    for prefix in ["ALARM ", "NOTICE ", "RECOVER "] {
        assert_eq!(f.lines(prefix).len(), 1, "{out}\n{}", f.log());
    }
}

#[test]
fn seat_alarm_policy_defaults_and_recovery_are_owned_by_the_authored_row() {
    let source = std::fs::read_to_string(
        repo_root().join("infra/platform/workflows/factory-seat-alarm.toml"),
    )
    .expect("read factory seat alarm workflow");
    let doc: toml::Value = toml::from_str(&source).expect("parse factory seat alarm workflow");
    let row = &doc["workflow"][0];
    let metadata = &row["metadata"];
    let steps = row["step"].as_array().expect("workflow steps");
    let step = |slug| {
        steps
            .iter()
            .find(|step| step["title"].as_str() == Some(slug))
            .expect("named workflow step")
    };
    assert_eq!(metadata["open_per_subject"].as_str(), Some("one"));
    assert_eq!(
        metadata["alarm"]["consecutive_failures"].as_integer(),
        Some(3)
    );
    assert_eq!(metadata["alarm"]["on_limit"].as_bool(), Some(true));
    assert_eq!(metadata["owner_role"].as_str(), Some("platform-admin"));
    assert_eq!(metadata["department"].as_str(), Some("it"));
    assert_eq!(
        step("notice")["metadata_defaults"]["notify_on_done"].as_bool(),
        Some(true)
    );
    assert_eq!(
        step("notice")["audience"]["role"].as_str(),
        metadata["owner_role"].as_str()
    );
    assert_eq!(
        step("recover")["ready_when"].as_str(),
        Some("steps.notice.done")
    );
    assert_eq!(
        step("recovered")["ready_when"].as_str(),
        Some("steps.recover.done")
    );
}

#[test]
fn the_script_is_in_the_tree_and_executable() {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(repo_root().join(SCRIPT))
        .expect("infra/dev/factory-loop.sh")
        .permissions()
        .mode();
    assert!(mode & 0o111 != 0, "{SCRIPT} must be executable");
}

/// 628dc540's own test: a CLI that exits on a capacity limit is
/// relaunched on the declared ladder — 2, 5, 10, 20, then 30 minutes,
/// capped there, forever — and every relaunch writes a restart note
/// naming the reason and the exit code.
#[test]
fn a_capacity_exit_is_relaunched_on_the_declared_backoff_and_noted() {
    let f = Fixture::new("ladder");
    let (rc, out) = f.run("cap cap cap cap cap cap ok", 7, &[]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(
        f.sleeps(),
        ["120", "300", "600", "1200", "1800", "1800"].map(|s| format!("sleep {s}")),
        "{}",
        f.log()
    );
    let notes = f.notes();
    assert_eq!(notes.len(), 6, "{}", f.log());
    for (note, wait) in notes.iter().zip([120, 300, 600, 1200, 1800, 1800]) {
        let obj = note.as_object().expect("one key");
        assert_eq!(obj.len(), 1, "one new key per restart: {note}");
        let (key, body) = obj.iter().next().unwrap();
        assert!(
            key.starts_with("factory_restart_"),
            "the key the silent-session rule ignores: {key}"
        );
        assert_eq!(body["reason"], "model rate or capacity limit", "{note}");
        assert_eq!(body["exit_code"], 1, "{note}");
        assert_eq!(body["backoff_seconds"], wait, "{note}");
    }
    assert!(
        f.lines("boss-api PATCH ")
            .iter()
            .all(|l| l == "boss-api PATCH /api/jobs/sess-1/metadata"),
        "the note lands on the factory's open session: {}",
        f.log()
    );
    let loop_log = std::fs::read_to_string(f.loop_log()).expect("the loop's log");
    assert!(
        loop_log.contains("rate limit exceeded") && loop_log.contains("turn 7 ended cleanly"),
        "each turn's output reaches the log a pane tails: {loop_log}"
    );
}

/// After the first turn the loop RESUMES the session codex printed, so
/// a restart keeps the factory's context.
#[test]
fn a_relaunch_resumes_the_session_the_first_turn_printed() {
    let f = Fixture::new("resume");
    let (rc, out) = f.run("cap ok", 2, &[]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(
        f.turns(),
        [
            "cli exec -".to_string(),
            format!("cli exec resume {SESSION_ID} -")
        ],
        "{}",
        f.log()
    );
}

/// A limit the turn ENDED on is a failed turn even when the exit code is
/// clean; a clean turn that only mentions capacity in its work is not.
#[test]
fn a_limit_is_read_from_the_words_and_a_clean_turn_resets_the_ladder() {
    let f = Fixture::new("words");
    let (rc, out) = f.run("capok ok fail", 3, &[]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(
        f.sleeps(),
        ["sleep 120", "sleep 60"],
        "limit, then a clean turn's pause; the third turn stops the run: {}",
        f.log()
    );
    let notes = f.notes();
    assert_eq!(notes.len(), 2, "{}", f.log());
    let body = |n: &serde_json::Value| n.as_object().unwrap().values().next().unwrap().clone();
    assert_eq!(body(&notes[0])["exit_code"], 0);
    assert_eq!(body(&notes[0])["reason"], "model rate or capacity limit");
    assert_eq!(body(&notes[1])["reason"], "exit 3");
    assert_eq!(
        body(&notes[1])["backoff_seconds"],
        120,
        "the clean turn between reset the ladder"
    );
}

/// A reset the CLI reports is recorded, and it can bring the next try
/// forward but never push it past the ladder's step (backlog 2d79f0f3):
/// a limit can be reset early — David reset Claude B's weekly limit at
/// about 15:00Z on 2026-12-04, 63 h before the reset its CLI printed —
/// and a seat sleeping to the printed reset would not notice for days.
#[test]
fn a_codex_limit_records_a_future_reset_keeps_its_ladder_and_bounds_invalid_dates() {
    let f = Fixture::new("limit-reset");
    write_exec(&f.stubs.join("date"), LIMIT_DATE_STUB);
    let (rc, out) = f.run("daily stale distant ok", 4, &[]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(f.sleeps(), ["sleep 120", "sleep 300", "sleep 600"]);
    let notes = f.notes();
    assert_eq!(notes.len(), 3, "{notes:?}");
    let body = |index: usize| notes[index].as_object().unwrap().values().next().unwrap();
    assert_eq!(body(0)["reason"], "model rate or capacity limit");
    assert_eq!(body(0)["resets_at"], "2026-11-30T08:15:00Z");
    assert_eq!(body(0)["backoff_seconds"], 120);
    for index in [1, 2] {
        assert_eq!(body(index)["reason"], "model rate or capacity limit");
        assert!(body(index).get("resets_at").is_none());
    }
}

#[test]
fn the_loop_uses_the_runtime_limit_decision_and_remembers_only_a_live_row() {
    let f = Fixture::new("runtime-limit-wordings");
    write_exec(&f.stubs.join("date"), LIMIT_DATE_STUB);
    write_exec(
        &f.stubs.join("boss"),
        r#"#!/usr/bin/env bash
[ "$*" = "rule classify-seat-limit codex 3 ${FACTORY_LOG}.turn" ] ||
  [ "$*" = "rule classify-seat-limit codex 1 ${FACTORY_LOG}.turn" ] || exit 90
cached=$(cat)
case $(cat "$STUB_COUNT") in
  1)
    [ "$cached" = null ] || exit 91
    echo '{"rule":"seat-limit-wordings v2 (live)","limit":true,"reset_hints":["Try again at 2026-11-30T08:15:00Z"],"cache":{"version":2}}'
    ;;
  2)
    [ "$cached" = '{"version":2}' ] || exit 92
    echo '{"rule":"seat-limit-wordings v2 (cached, registry unavailable)","limit":false,"reset_hints":[],"cache":{"version":2}}'
    ;;
  3)
    [ "$cached" = '{"version":2}' ] || exit 93
    echo '{"rule":"seat-limit-wordings v1 (compiled default, read refused)","limit":true,"reset_hints":[],"cache":null}'
    ;;
  4)
    [ "$cached" = null ] || exit 94
    echo '{"rule":"seat-limit-wordings v1 (compiled default, registry unavailable)","limit":true,"reset_hints":[],"cache":null}'
    ;;
esac
"#,
    );
    let (rc, out) = f.run("fail cap cap cap", 4, &[]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(f.sleeps(), ["sleep 120", "sleep 300", "sleep 600"]);
    let notes = f.notes();
    let body = |index: usize| notes[index].as_object().unwrap().values().next().unwrap();
    assert_eq!(body(0)["reason"], "model rate or capacity limit");
    assert_eq!(body(0)["limit_rule"], "seat-limit-wordings v2 (live)");
    assert_eq!(body(1)["reason"], "exit 1");
    assert_eq!(
        body(1)["limit_rule"],
        "seat-limit-wordings v2 (cached, registry unavailable)"
    );
    // A refused read clears the cache, and the reader still classifies the
    // turn with its compiled default (review 250b8289 B1, 2026-12-02).
    assert_eq!(body(2)["reason"], "model rate or capacity limit");
    assert_eq!(
        body(2)["limit_rule"],
        "seat-limit-wordings v1 (compiled default, read refused)"
    );
    assert_eq!(body(3)["reason"], "model rate or capacity limit");
    assert_eq!(
        body(3)["limit_rule"],
        "seat-limit-wordings v1 (compiled default, registry unavailable)"
    );
}

/// A reader that returns no decision — it fails, or prints something that
/// is not one — is never worse than an absent reader: the turn is read
/// with the loop's own compiled words (review 250b8289 B1, 2026-12-02).
/// Before, a limit the turn ended on with exit 0 read as a clean turn,
/// the ladder reset and the seat relaunched every minute until the reset.
#[test]
fn a_reader_that_returns_no_decision_falls_back_to_the_compiled_words() {
    for (name, reader, code) in [
        (
            "reader-fails",
            "echo 'error: jobs door refused' >&2; exit 1",
            1,
        ),
        ("reader-garbles", "echo 'not a decision'", 0),
    ] {
        let f = Fixture::new(name);
        write_exec(
            &f.stubs.join("boss"),
            &format!(
                "#!/usr/bin/env bash\n[ \"$1 $2\" = 'rule classify-seat-limit' ] || exit 90\ncat >/dev/null\n{reader}\n"
            ),
        );
        let (rc, out) = f.run("capok ok", 2, &[]);
        assert_eq!(rc, 0, "{name}: {out}");
        assert_eq!(f.sleeps(), ["sleep 120"], "{name}: {}", f.log());
        let notes = f.notes();
        assert_eq!(notes.len(), 1, "{name}: {}", f.log());
        let body = notes[0].as_object().unwrap().values().next().unwrap();
        assert_eq!(body["reason"], "model rate or capacity limit", "{name}");
        assert_eq!(
            body["limit_rule"],
            format!(
                "seat-limit-wordings v1 (compiled, reader did not return a decision, exit {code})"
            ),
            "{name}"
        );
    }
}

/// The note is visibility, not a dependency: with the API dark the loop
/// says so and relaunches anyway.
#[test]
fn a_dark_api_never_stops_the_loop() {
    let f = Fixture::new("dark");
    let (rc, out) = f.run("cap ok", 2, &[("STUB_API_DOWN", "1")]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(f.sleeps(), ["sleep 120"], "{}", f.log());
    assert_eq!(f.lines("cli ").len(), 2, "{}", f.log());
    assert!(
        out.contains("restart note NOT written"),
        "a skipped note is said: {out}"
    );
}

/// No prompt, no turn: refused by name rather than driving the CLI with
/// nothing.
#[test]
fn a_missing_prompt_is_refused_by_name() {
    let f = Fixture::new("noprompt");
    let missing = f.root.join("absent.md");
    let (rc, out) = f.run(
        "ok",
        1,
        &[("FACTORY_PROMPT_FILE", missing.to_str().unwrap())],
    );
    assert_eq!(rc, 66, "{out}");
    assert!(out.contains("REFUSED"), "{out}");
    assert!(f.lines("cli ").is_empty(), "{}", f.log());
}

/// The shipped prompt exists and tells the factory the two things the
/// loop and the alarm depend on: write a handoff every turn, and read
/// the loop's restart notes. The handoff is ONE `handoff` key, replaced
/// each turn (backlog e18b0b44, design e17c81c9): a key per turn grew
/// session 2d013092 until the packet budget refused the handoff itself
/// (413 at 12:00Z and 13:41Z on 2026-11-16). The turns before are in the
/// session's `jobs.job.updated` events.
#[test]
fn the_shipped_factory_prompt_names_the_turn_note_and_the_restart_key() {
    let prompt = std::fs::read_to_string(repo_root().join("infra/dev/factory-drain.md"))
        .expect("infra/dev/factory-drain.md");
    assert!(prompt.contains("`handoff`"), "{prompt}");
    assert!(
        !prompt.contains("handoff_<YYYYMMDD>_<HHMM>Z"),
        "a new handoff key every turn is the pile e18b0b44 removed: {prompt}"
    );
    assert!(prompt.contains("factory_restart_"), "{prompt}");
    assert!(
        prompt.contains("a-silent-factory-holding-claimed-work-is-alarmed"),
        "{prompt}"
    );
}

/// The factory reads its orders and its last handoff by which keys are
/// present and newer, never by the day its session opened (review
/// 2f225d2e of car a9e8e486, finding 1). Measured 2026-11-16 ~15:25Z:
/// the factory's own session 0ae2784a, opened 13:53Z that day, held 15
/// `conductor_order_add_*` and 22 `handoff_*` keys and no `order` or
/// `handoff`, so a fallback reserved for sessions "opened before
/// 2026-11-16" had its next turn read neither. And a writer that has not
/// loaded the new text still writes `conductor_order_add_*` after an
/// `order` exists (finding 2), so those newer than the `order` are read
/// too — an order nothing made the factory read is urgent_first.rs's
/// failure. The prompt must read the new coordinator family alongside
/// the old one while open sessions still carry it (design cd705b61 D4).
#[test]
fn the_factory_reads_orders_and_handoffs_by_key_not_by_date() {
    let raw = std::fs::read_to_string(repo_root().join("infra/dev/factory-drain.md"))
        .expect("infra/dev/factory-drain.md");
    let prompt = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        !prompt.contains("opened before 2026-"),
        "the fallback is keyed on a session's opening date: {prompt}"
    );
    let order_read = prompt
        .split_once("2. Read your open work-session packet")
        .and_then(|(_, rest)| rest.split_once("3. Read MY WORK"))
        .map(|(instructions, _)| instructions)
        .expect("factory turn's order-reading instructions");
    for needle in [
        "`coordinator_order_add_*`",
        "`conductor_order_add_*`",
        "`david_order_*`",
        "newer than its `at`",
        "all of them when there is no `order`",
    ] {
        assert!(
            order_read.contains(needle),
            "factory turn's order-reading instructions omit {needle}"
        );
    }
    for needle in [
        "read HANDOFF for where the last turn stopped",
        "`boss handoff --file <file>` to replace the one `handoff` key",
        "`previous_session`",
    ] {
        assert!(
            prompt.contains(needle),
            "factory-drain.md no longer names `{needle}`: {prompt}"
        );
    }
    assert!(
        !prompt.contains("kind=work-session&limit=10"),
        "HANDOFF owns the predecessor lookup"
    );
    assert!(
        !prompt.contains("boss-api PATCH /api/jobs/<your session>/metadata"),
        "boss handoff owns the handoff write"
    );
}

// ---- review 97bb7698 (CHANGES at 3346b34d): each finding's RED leg,
// ---- now a car test (decided_2026_10_29_factory_watch_repair on 628dc540).

/// Finding 4: a clean turn (exit 0) whose final message relays the
/// reason a restart note gave was read as a limited turn — 120 s
/// instead of 60, the ladder climbing, and a note claiming a limit with
/// exit_code 0. Limit words count only on a non-zero exit or on the
/// CLI's own error line.
#[test]
fn a_clean_turn_that_relays_the_restart_reason_is_not_a_limit() {
    let f = Fixture::new("relay");
    let (rc, out) = f.run("relay ok", 2, &[]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(f.sleeps(), ["sleep 60"], "{}", f.log());
    assert!(f.notes().is_empty(), "no restart happened: {}", f.log());
}

/// The control beside finding 4: a clean turn pauses 60 s, no note.
#[test]
fn a_clean_turn_pauses_and_writes_no_note() {
    let f = Fixture::new("clean");
    let (rc, out) = f.run("ok ok", 2, &[]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(f.sleeps(), ["sleep 60"], "{}", f.log());
    assert!(f.notes().is_empty(), "{}", f.log());
}

/// Finding 4's other half: codex-cli 0.159.3 also says "Codex is
/// currently experiencing high load." (in the binary), and a note on it
/// must name the limit rather than read `exit 1`.
#[test]
fn the_clis_high_load_line_is_a_limit() {
    let f = Fixture::new("load");
    let (rc, out) = f.run("load ok", 2, &[]);
    assert_eq!(rc, 0, "{out}");
    let notes = f.notes();
    assert_eq!(notes.len(), 1, "{}", f.log());
    let body = notes[0].as_object().unwrap().values().next().unwrap();
    assert_eq!(
        body["reason"],
        "model rate or capacity limit",
        "{}",
        f.log()
    );
}

/// Finding 5: the resume id was the LAST `session id: <uuid>` anywhere
/// in the turn, so a uuid in the turn's own work (a work-session id)
/// replaced the one codex's header named. Only the header counts.
#[test]
fn a_uuid_in_the_turns_work_is_not_taken_as_the_codex_session() {
    let f = Fixture::new("wsid");
    let (rc, out) = f.run("wsid ok", 2, &[]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(
        f.turns()[1],
        format!("cli exec resume {SESSION_ID} -"),
        "{}",
        f.log()
    );
}

/// Finding 5's other half: a resume id that fails twice is dropped, so a
/// bad id never costs 30-minute waits forever. Measured offline on
/// 2026-10-29: `codex exec resume <unknown id> -` prints one `Error:`
/// line and exits 1 at once, every time.
#[test]
fn a_resume_id_that_fails_twice_is_dropped() {
    let f = Fixture::new("noroll");
    let (rc, out) = f.run("ok noroll noroll ok", 4, &[]);
    assert_eq!(rc, 0, "{out}");
    let resume = format!("cli exec resume {SESSION_ID} -");
    assert_eq!(
        f.turns(),
        [
            "cli exec -".to_string(),
            resume.clone(),
            resume,
            "cli exec -".to_string()
        ],
        "{}",
        f.log()
    );
}

/// Finding 6: the log is bounded — rotated at 10 MB, five files kept.
#[test]
fn the_log_rotates_and_keeps_five_files() {
    let f = Fixture::new("rotate");
    let (rc, out) = f.run(
        "ok ok ok ok ok ok ok ok",
        8,
        &[("FACTORY_LOG_MAX_BYTES", "1")],
    );
    assert_eq!(rc, 0, "{out}");
    let log = f.loop_log();
    let rotated = |i: usize| std::path::PathBuf::from(format!("{}.{i}", log.display()));
    assert!(log.exists(), "the live log");
    for i in 1..=4 {
        assert!(rotated(i).exists(), "{} is kept", rotated(i).display());
    }
    assert!(!rotated(5).exists(), "five files, no sixth");
    let script = std::fs::read_to_string(repo_root().join(SCRIPT)).expect(SCRIPT);
    assert!(
        script.contains("log_max=${FACTORY_LOG_MAX_BYTES:-10485760}")
            && script.contains("log_keep=${FACTORY_LOG_KEEP:-5}"),
        "the shipped bound is five files of 10 MB"
    );
}

/// Decision B1: the loop writes `last_active_at` on the factory's open
/// work-session at every turn start and at a CLEAN turn's end, so the
/// six-hour age-out (work-session-ends-when-silent) never closes a live
/// factory. The write rides with `factory_turn`, the key the
/// silent-session rule ignores, so the heartbeat never reads as the
/// factory speaking.
///
/// A FAILED turn's end beat stamps no `last_active_at` (backlog
/// 2d79f0f3): on 2026-12-04 Claude B's seat failed every turn on its
/// weekly limit from 08:35Z, each failed turn's end beat refreshed
/// `last_active_at`, and `boss orient` read "last prompt 24m ago" for a
/// seat that could not act until Dec 7. The end beat says what the turn
/// came to instead: its outcome, the restart reason, and the reset the
/// CLI reported when the loop could read one.
#[test]
fn a_turn_start_and_a_clean_end_stamp_the_heartbeat_and_a_failed_end_does_not() {
    let f = Fixture::new("heartbeat");
    let (rc, out) = f.run("ok cap", 2, &[]);
    assert_eq!(rc, 0, "{out}");
    let beats = f.heartbeats();
    let phases: Vec<&str> = beats
        .iter()
        .map(|b| b["factory_turn"]["phase"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(phases, ["start", "end", "start", "end"], "{}", f.log());
    for b in &beats[..3] {
        assert!(b["last_active_at"].as_str().is_some(), "{b}");
        assert_eq!(
            b.as_object().unwrap().len(),
            2,
            "last_active_at and factory_turn only: {b}"
        );
    }
    assert_eq!(beats[1]["factory_turn"]["outcome"], "clean", "{}", beats[1]);
    let failed = &beats[3];
    assert_eq!(
        failed.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["factory_turn"],
        "a failed turn's end beat stamps no last_active_at: {failed}"
    );
    assert_eq!(failed["factory_turn"]["outcome"], "failed", "{failed}");
    assert_eq!(
        failed["factory_turn"]["reason"], "model rate or capacity limit",
        "{failed}"
    );
    assert!(
        failed["factory_turn"].get("resets_at").is_none(),
        "codex's rate-limit line names no reset: {failed}"
    );
}

// ---------------------------------------------------------------------
// THE CONVERSATION RECORD (backlog 774cc869, car 1 of its plan). From
// 2026-11-22 to 2026-11-26 Codex's seat resumed ONE conversation for
// 1257 turns; over 2026-11-25 it stopped acting on its rewritten
// AGENTS.md and on a replaced `order` key, and a fresh conversation at
// 02:02:13Z acted on both within a minute. Nothing on the record said
// how old that conversation was or what it had loaded, so the previous
// run on this item (19b3f5a1) refused to build a renewal on a turn
// counter that restarts with the loop and counts pull-only passes. This
// car writes that record and judges it, and renews nothing: each start
// and end beat carries `factory_turn.conversation`.
// ---------------------------------------------------------------------

/// The conversation record each turn's START beat carried, in order.
fn conversations(f: &Fixture) -> Vec<serde_json::Value> {
    f.heartbeats()
        .into_iter()
        .filter(|b| b["factory_turn"]["phase"] == "start")
        .map(|b| b["factory_turn"]["conversation"].clone())
        .collect()
}

/// The sha256 of the file at `path`, by the coreutils tool the loop uses.
fn sha256_of(path: &std::path::Path) -> String {
    let out = std::process::Command::new("sha256sum")
        .arg(path)
        .output()
        .expect("run sha256sum");
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string()
}

/// The instructions file a fixture's seat loads, written once.
fn instructions(f: &Fixture) -> PathBuf {
    let path = f.root.join("AGENTS.md");
    std::fs::write(&path, "dispatch up to three parallel runs\n").expect("write instructions");
    path
}

#[test]
fn a_turn_records_its_conversation_its_age_and_what_it_loaded() {
    let f = Fixture::new("conversation");
    let agents = instructions(&f);
    let (rc, out) = f.run(
        "ok ok",
        2,
        &[("FACTORY_INSTRUCTIONS", agents.to_str().unwrap())],
    );
    assert_eq!(rc, 0, "{out}");
    let convs = conversations(&f);
    assert_eq!(convs.len(), 2, "{}", f.log());
    let first = &convs[0];
    // A fresh codex turn has no id until its header names one: null,
    // never a guess.
    assert_eq!(first["origin"], "fresh", "{first}");
    assert!(first["id"].is_null(), "{first}");
    assert_eq!(first["turns"], 1, "{first}");
    assert!(first["since"].as_str().is_some(), "{first}");
    let files = first["instructions"]["files"].as_array().expect("files");
    assert_eq!(files.len(), 1, "{first}");
    assert_eq!(files[0]["path"], agents.to_str().unwrap(), "{first}");
    assert_eq!(files[0]["sha256"], sha256_of(&agents), "{first}");
    assert_eq!(
        first["instructions"]["digest"], first["instructions"]["digest_at_since"],
        "{first}"
    );
    assert_eq!(
        first["bounds"],
        serde_json::json!({"turns": 300, "hours": 48})
    );
    assert_eq!(first["due"], serde_json::json!([]), "{first}");
    // The door's answer here names no packet: the orders are not known,
    // and say so, rather than hashing an empty answer.
    assert!(first["orders"]["digest"].is_null(), "{first}");
    // The second turn resumes the conversation the first one's header
    // named: the same conversation, one turn older.
    let second = &convs[1];
    assert_eq!(second["id"], SESSION_ID, "{second}");
    assert_eq!(second["origin"], "fresh", "{second}");
    assert_eq!(second["turns"], 2, "{second}");
    assert_eq!(second["since"], first["since"], "{second}");
    // The end beat carries the record too, so a reader of either phase
    // sees it.
    assert_eq!(
        f.heartbeats()[1]["factory_turn"]["conversation"]["turns"],
        1,
        "{}",
        f.log()
    );
}

/// Trigger (1) of the item, judged and recorded: the seat's instructions
/// changed after its conversation loaded them. Recorded only: the next
/// turn still resumes the same conversation, because renewing one is the
/// next car's, after its decision.
#[test]
fn an_instructions_change_since_the_conversation_began_is_due_and_not_acted_on() {
    let f = Fixture::new("conversation-instructions");
    let agents = instructions(&f);
    let path = agents.to_str().unwrap();
    let (rc, out) = f.run(
        "ok ok",
        2,
        &[("FACTORY_INSTRUCTIONS", path), ("STUB_TOUCH", path)],
    );
    assert_eq!(rc, 0, "{out}");
    let convs = conversations(&f);
    assert_eq!(convs[0]["due"], serde_json::json!([]), "{}", convs[0]);
    let second = &convs[1];
    assert_ne!(
        second["instructions"]["digest"], second["instructions"]["digest_at_since"],
        "{second}"
    );
    assert_eq!(
        second["instructions"]["digest_at_since"], convs[0]["instructions"]["digest"],
        "{second}"
    );
    assert_eq!(
        second["due"],
        serde_json::json!(["instructions-changed"]),
        "{second}"
    );
    assert_eq!(
        f.turns()[1],
        format!("cli exec resume {SESSION_ID} -"),
        "recorded, not acted on: {}",
        f.log()
    );
    let log = std::fs::read_to_string(f.loop_log()).expect("loop log");
    assert!(
        log.contains("is due for renewal (instructions-changed)")
            && log.contains("does not renew a conversation"),
        "{log}"
    );
}

/// Trigger (3) of the item, against its declared bounds (start 300
/// turns or 48 h): over either one is due, and the bounds ride on the
/// record. A bound that is not a whole number is the default, said.
#[test]
fn a_conversation_past_its_declared_turns_or_age_is_due() {
    let f = Fixture::new("conversation-turns");
    let (rc, out) = f.run("ok ok", 2, &[("FACTORY_RENEW_TURNS", "1")]);
    assert_eq!(rc, 0, "{out}");
    let convs = conversations(&f);
    assert_eq!(convs[0]["due"], serde_json::json!([]), "{}", convs[0]);
    assert_eq!(
        convs[1]["due"],
        serde_json::json!(["turns-over-bound"]),
        "{}",
        convs[1]
    );
    assert_eq!(convs[1]["bounds"]["turns"], 1, "{}", convs[1]);
    assert_eq!(f.turns()[1], format!("cli exec resume {SESSION_ID} -"));

    let f = Fixture::new("conversation-age");
    let (rc, out) = f.run("ok", 1, &[("FACTORY_RENEW_HOURS", "0")]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(
        conversations(&f)[0]["due"],
        serde_json::json!(["age-over-bound"]),
        "{}",
        f.log()
    );

    let f = Fixture::new("conversation-bad-bound");
    let (rc, out) = f.run("ok", 1, &[("FACTORY_RENEW_TURNS", "lots")]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(conversations(&f)[0]["bounds"]["turns"], 300, "{}", f.log());
    assert!(out.contains("FACTORY_RENEW_TURNS"), "{out}");
}

#[test]
fn oversized_conversation_bounds_keep_defaults_without_making_a_fresh_turn_due() {
    let f = Fixture::new("conversation-oversized-bounds");
    let (rc, out) = f.run(
        "ok",
        1,
        &[
            ("FACTORY_RENEW_TURNS", "18446744073709551616"),
            ("FACTORY_RENEW_HOURS", "2562047788015216"),
        ],
    );
    assert_eq!(rc, 0, "{out}");
    let convs = conversations(&f);
    let conv = &convs[0];
    assert_eq!(
        conv["bounds"],
        serde_json::json!({"turns": 300, "hours": 48})
    );
    assert_eq!(conv["due"], serde_json::json!([]), "{conv}");
    assert!(out.contains("FACTORY_RENEW_TURNS"), "{out}");
    assert!(out.contains("FACTORY_RENEW_HOURS"), "{out}");
}

#[test]
fn padded_conversation_bounds_keep_their_decimal_values() {
    let f = Fixture::new("conversation-padded-bounds");
    let (rc, out) = f.run(
        "ok ok",
        2,
        &[
            ("FACTORY_RENEW_TURNS", "00001"),
            ("FACTORY_RENEW_HOURS", "00008"),
        ],
    );
    assert_eq!(rc, 0, "{out}");
    let convs = conversations(&f);
    assert_eq!(
        convs[0]["bounds"],
        serde_json::json!({"turns": 1, "hours": 8})
    );
    assert_eq!(convs[0]["due"], serde_json::json!([]), "{}", convs[0]);
    assert_eq!(
        convs[1]["due"],
        serde_json::json!(["turns-over-bound"]),
        "{}",
        convs[1]
    );
}

/// A conversation the loop did not start (FACTORY_CODEX_SESSION pinned
/// it) is ADOPTED: its age and turns count from the adoption, which is a
/// lower bound on both, and its record says so rather than claiming a
/// start it never saw. Dropped, the next conversation starts the record
/// again.
#[test]
fn a_pinned_conversation_is_adopted_and_a_dropped_one_starts_the_record_again() {
    let f = Fixture::new("conversation-pinned");
    let (rc, out) = f.run(
        "noroll noroll ok",
        3,
        &[("FACTORY_CODEX_SESSION", SESSION_ID)],
    );
    assert_eq!(rc, 0, "{out}");
    let convs = conversations(&f);
    assert_eq!(convs.len(), 3, "{}", f.log());
    assert_eq!(convs[0]["origin"], "pinned", "{}", convs[0]);
    assert_eq!(convs[0]["id"], SESSION_ID, "{}", convs[0]);
    assert_eq!(convs[0]["turns"], 1, "{}", convs[0]);
    assert_eq!(convs[1]["origin"], "pinned", "{}", convs[1]);
    assert_eq!(convs[1]["turns"], 2, "{}", convs[1]);
    // The id was dropped after two failures on it; turn 3 is fresh.
    assert_eq!(convs[2]["origin"], "fresh", "{}", convs[2]);
    assert!(convs[2]["id"].is_null(), "{}", convs[2]);
    assert_eq!(convs[2]["turns"], 1, "{}", convs[2]);
}

/// The orders half of the record: a digest of the work-session's order
/// keys and the conversation turn it was first read on, so a later reader can tell
/// how many turns an order has stood. Other keys do not move it. It is
/// recorded and not judged: trigger (2) also needs the seat's
/// acknowledgement, which this car does not read.
#[test]
fn an_order_replaced_during_a_conversation_names_the_turn_it_was_first_read() {
    let f = Fixture::new("conversation-orders");
    let job = f.root.join("job.json");
    std::fs::write(
        &job,
        r#"{"id":"sess-1","metadata":{"order":{"text":"first"},"david_order_20261125T144000Z":{"text":"seat"},"note":"y"}}"#,
    )
    .expect("write job");
    let (rc, out) = f.run(
        "ok ok ok",
        3,
        &[
            ("STUB_JOB", job.to_str().unwrap()),
            ("STUB_ORDER_TURN", "1"),
        ],
    );
    assert_eq!(rc, 0, "{out}");
    let convs = conversations(&f);
    let digest = |i: usize| convs[i]["orders"]["digest"].as_str().map(str::to_string);
    assert!(digest(0).is_some_and(|d| d.len() == 64), "{}", convs[0]);
    assert_eq!(convs[0]["orders"]["first_seen_turn"], 1, "{}", convs[0]);
    assert_ne!(digest(1), digest(0), "{}", convs[1]);
    assert_eq!(convs[1]["orders"]["first_seen_turn"], 2, "{}", convs[1]);
    assert_eq!(digest(2), digest(1), "{}", convs[2]);
    assert_eq!(convs[2]["orders"]["first_seen_turn"], 2, "{}", convs[2]);
    assert!(
        convs.iter().all(|c| c["due"] == serde_json::json!([])),
        "an order is recorded, never judged here: {convs:?}"
    );
}

#[test]
fn an_additive_seat_order_moves_the_work_session_digest() {
    for key in [
        "conductor_order_add_20261125T144000Z",
        "coordinator_order_add_20261125T150000Z",
    ] {
        let f = Fixture::new(key);
        let job = f.root.join("job.json");
        std::fs::write(
            &job,
            r#"{"id":"sess-1","metadata":{"order":{"text":"first"}}}"#,
        )
        .expect("write job");
        let (rc, out) = f.run(
            "ok ok",
            2,
            &[
                ("STUB_JOB", job.to_str().unwrap()),
                ("STUB_ORDER_TURN", "1"),
                ("STUB_ORDER_KEY", key),
            ],
        );
        assert_eq!(rc, 0, "{out}");
        let convs = conversations(&f);
        assert_ne!(
            convs[1]["orders"]["digest"], convs[0]["orders"]["digest"],
            "{key}"
        );
        assert_eq!(convs[1]["orders"]["first_seen_turn"], 2, "{key}");
    }
}

/// Finding 8, measured 2026-10-29 offline (a dead local provider, a
/// scratch CODEX_HOME holding infra/dev/cli/codex-config.toml): under
/// the config's approval_policy = "on-request", `codex exec` 0.159.3
/// printed `approval: never` — exec answers no approval prompt. The loop
/// states that policy on every turn rather than inheriting it from an
/// exec default a later CLI may change, so no turn can wait on an
/// approval nobody is there to give.
#[test]
fn the_loop_runs_every_turn_under_an_approval_nobody_must_give() {
    let f = Fixture::new("policy");
    let (rc, out) = f.run("cap ok", 2, &[]);
    assert_eq!(rc, 0, "{out}");
    let raw = f.lines("cli ");
    assert_eq!(raw.len(), 2, "{}", f.log());
    assert_eq!(raw[0], format!("cli exec{POLICY} -"), "{}", f.log());
    assert_eq!(
        raw[1],
        format!("cli exec resume{POLICY} {SESSION_ID} -"),
        "{}",
        f.log()
    );
}

/// Finding 7 and decision B1 keep factory duties bounded. Design
/// cd705b61 D3 names the coordinating agent and the train automaton
/// separately without moving any act between them.
#[test]
fn the_factory_prompt_holds_the_coordinator_boundary_and_opens_a_missing_session() {
    let raw = std::fs::read_to_string(repo_root().join("infra/dev/factory-drain.md"))
        .expect("infra/dev/factory-drain.md");
    let prompt = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    for needle in [
        "The coordinator is the agent stationed at `algedonic`",
        "The conductor is the train automaton",
        "The coordinator handles releases, failover and orders where the protocol leaves those acts to the agent",
        "never release, hold or reassign a claim that is not your own",
        "never write an order onto any session",
    ] {
        assert!(prompt.contains(needle), "factory-drain.md omits {needle}");
    }
    assert!(
        prompt.contains("boss job file --kind work-session"),
        "{prompt}"
    );
    assert!(prompt.contains("factory_turn"), "{prompt}");
}

// ---- review 1c7ab966 (CHANGES at 66ca3e33): folds N3 and N5, and
// ---- decision B1 on the prompt (decided_2026_10_29_factory_watch_repair_2).

/// N3: a resume id was dropped after ANY two failed resumed turns, so in
/// a capacity outage (the case this loop exists for) the second limited
/// turn, about 7 minutes in, threw the session away and the factory came
/// back cold. Only a resume-specific error (an unknown or expired id)
/// counts toward the drop; a limit or a plain failure never does.
#[test]
fn a_limit_or_a_plain_failure_never_drops_the_resume_id() {
    let resume = format!("cli exec resume {SESSION_ID} -");
    for turns in ["ok cap cap cap ok", "ok fail fail fail ok"] {
        let f = Fixture::new(&format!("keep-{}", &turns[3..6]));
        let (rc, out) = f.run(turns, 5, &[]);
        assert_eq!(rc, 0, "{out}");
        let mut want = vec!["cli exec -".to_string()];
        want.extend(std::iter::repeat_n(resume.clone(), 4));
        assert_eq!(f.turns(), want, "{turns}: {}", f.log());
        assert!(
            !out.contains("dropping resume id"),
            "{turns}: nothing resume-specific failed: {out}"
        );
    }
}

/// N5: the log was rotated only at a turn's start, so one long turn grew
/// it past its bound. It rotates as it is written, mid-turn, whenever it
/// passes the bound.
#[test]
fn the_log_rotates_mid_turn_once_it_passes_its_bound() {
    let f = Fixture::new("rotate-mid");
    let (rc, out) = f.run("big", 1, &[("FACTORY_LOG_MAX_BYTES", "400")]);
    assert_eq!(rc, 0, "{out}");
    let log = f.loop_log();
    let rotated = |i: usize| std::path::PathBuf::from(format!("{}.{i}", log.display()));
    assert!(
        rotated(1).exists(),
        "one turn of 60 lines passed a 400-byte bound and was rotated mid-turn"
    );
    let kept: Vec<std::path::PathBuf> = std::iter::once(log.clone())
        .chain((1..=4).map(rotated))
        .filter(|p| p.exists())
        .collect();
    for p in &kept {
        let size = std::fs::metadata(p).expect("a kept log").len();
        assert!(
            size <= 700,
            "{} is {size} bytes: the bound plus at most a line or two",
            p.display()
        );
    }
    let newest = kept
        .iter()
        .take(2)
        .map(|p| std::fs::read_to_string(p).unwrap_or_default())
        .collect::<String>();
    assert!(
        newest.contains("work line 60: "),
        "the turn's newest output is kept: {newest}"
    );
}

/// A CAPACITY REFUSAL IS A QUEUE, NOT A STOP (backlog a3bb1743, measured
/// 2026-11-16 03:31Z). The factory ended every turn for hours with
/// "Capacity refusal remains unresolved... No retry attempted": it read
/// the claim door's 409 "resource claim refused" (pool exhausted, step
/// queued) as one of the refusals this prompt forbids retrying, while 2 of
/// 6 opus slots and 0 of 2 sol slots were held. The Never paragraph names
/// the capacity refusal apart from the policy one, and says what to do.
///
/// The TEST is the body's `queued` field, never the 409 text (backlog
/// dfc9884e, review of car b8584ecb): every reason the claim door refuses
/// other than capacity-exhausted (duration-unknown, packet-not-open,
/// capacity-unknown and more) answers the same "resource claim refused"
/// with no `queued`, and a robot matching the text would retry one every
/// turn and, under "never a backlog item", never file it. Likewise only a
/// scheduler's Insufficient cpu or memory (dev-build.py's CAPACITY_MISS)
/// is a worker queue; affinity or taints are a placement defect to file.
///
/// The needles alone are vocabulary (review b46744de, finding 2): a
/// prompt that kept the old text-keyed sentence and added them elsewhere
/// would pass. So the old sentence, and the closed count the review
/// refuted (finding 1), are refused outright.
#[test]
fn the_factory_prompt_names_a_capacity_refusal_a_queue_not_a_stop() {
    let raw = std::fs::read_to_string(repo_root().join("infra/dev/factory-drain.md"))
        .expect("infra/dev/factory-drain.md");
    let prompt = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let never = prompt
        .split_once("## Never")
        .map(|(_, rest)| rest)
        .expect("factory-drain.md has its Never section");
    for needle in [
        "resource claim refused",
        "a capacity refusal is a queue",
        "other ready work",
        "next turn",
        "a `queued` field",
        "no `queued` field",
        // Refused on a host with room, so no line holds it and the body
        // carries no `queued` (backlog e88ca65c): named, or the next
        // sentence has it filed as a defect every time.
        "`waiting_on.reason` is `slot-kept`",
        "every other reason the claim door refuses",
        "CAPACITY_MISS",
        "a refusal to file",
    ] {
        assert!(
            never.contains(needle),
            "the Never section must carry `{needle}`: a capacity refusal is a queue, not a \
             refusal to file and stop on:\n{never}"
        );
    }
    for stale in [
        "When the claim door answers 409 \"resource claim refused\" because",
        "five declaration defects",
    ] {
        assert!(
            !never.contains(stale),
            "the Never section must not carry `{stale}`: the `queued` field is the test, and \
             the refusals without it are not a closed set:\n{never}"
        );
    }
}

/// Decision B1: the prompt exempted a turn carrying a dispatched run from
/// progress notes, and a bound worker held the alarm off while it said
/// nothing — the morning stall of 2026-10-28. Every factory turn writes a
/// progress note at least every 30 minutes, whatever it carries.
#[test]
fn every_long_factory_turn_writes_progress_whatever_it_carries() {
    let raw = std::fs::read_to_string(repo_root().join("infra/dev/factory-drain.md"))
        .expect("infra/dev/factory-drain.md");
    let prompt = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        !prompt.contains("no dispatched run of yours carries"),
        "no exemption for a turn carrying a dispatched run: {prompt}"
    );
    // One `progress` key, replaced (design e17c81c9 decision 2): the
    // same per-turn growth as the handoffs, at a smaller rate.
    assert!(
        prompt.contains("`progress`") && prompt.contains("at least every 30 minutes"),
        "{prompt}"
    );
    assert!(
        !prompt.contains("progress_<YYYYMMDD>_<HHMM>Z"),
        "a new progress key every 30 minutes grows the session without bound: {prompt}"
    );
}

/// A process a turn starts dies with the turn (backlog 480894e2, triage
/// run 39a87f76). Measured 2026-11-19: three Codex review runs started a
/// worker admission or a baseline test, ended the turn as rule 6 told
/// them to, and the next turn's `write_stdin` answered `Unknown process
/// id`; the admissions' launch receipts stopped within 3 s of their
/// turn's end and never reached their own 300 s deadline. So rule 6 must
/// keep a worker-bound command inside the turn that started it, and hand
/// on only what the record holds.
///
/// The rule is true only while every turn is a NEW CLI process resuming
/// a conversation, so the same case pins that structure: a loop that
/// came to hold one process across turns would fail here, and the rule
/// would be re-read rather than outlive what it describes.
#[test]
fn a_worker_bound_command_ends_inside_the_turn_that_started_it() {
    let raw = std::fs::read_to_string(repo_root().join("infra/dev/factory-drain.md"))
        .expect("infra/dev/factory-drain.md");
    let prompt = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let rule = prompt
        .split_once(" 6. ")
        .and_then(|(_, rest)| rest.split_once("## "))
        .map(|(rule, _)| rule)
        .expect("factory-drain.md has its rule 6");
    for needle in [
        "dies when the turn ends",
        "unknown to the next turn",
        "every turn is a new CLI process",
        "`boss dispatch <run> --started --local-root`",
        "`dev-build exec`",
        "a baseline or candidate test",
        "`infra/gate.sh --lint`",
        "runs to its final answer inside the turn that started it",
        "`progress`",
        "only what the record holds carries over",
        "`worker_session`",
        "never a native process handle",
    ] {
        assert!(
            rule.contains(needle),
            "rule 6 must carry `{needle}`: a worker-bound command left running at a turn's \
             end is killed with it:\n{rule}"
        );
    }
    assert!(
        !rule.contains("Do not wait inside a turn for something that takes longer than the turn needs; the next turn will read it."),
        "the unqualified sentence ended turns over live admissions on 2026-11-19:\n{rule}"
    );

    // The structure the rule describes: each codex turn is its own
    // process, the later one resuming the session the first printed.
    let f = Fixture::new("turn-is-a-process");
    let (rc, out) = f.run("ok ok", 2, &[]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(
        f.turns(),
        [
            "cli exec -".to_string(),
            format!("cli exec resume {SESSION_ID} -")
        ],
        "{}",
        f.log()
    );
    // And each claude seat turn is its own `claude -p --resume` process.
    let c = Fixture::claude("claude-turn-is-a-process");
    let (rc, out) = c.run_claude_seat("claude-b-factory", "claude-b@algedonic.dev", "ok ok", 2);
    assert_eq!(rc, 0, "{out}");
    let turns = c.turns();
    assert_eq!(turns.len(), 2, "one CLI process per turn: {}", c.log());
    assert!(
        turns[1].starts_with("cli -p ") && turns[1].contains(" --resume "),
        "the second turn is a fresh process resuming the conversation: {turns:?}"
    );
}

/// Design 40517105 D3/D4 (backlog 8a8264f4). Rule 6 keeps a worker-bound
/// command inside its turn (480894e2), but on the claude-b-factory seat
/// it was a dispatched SUBAGENT that turn 1's end stopped mid-build (fold
/// run 570fa370, 2026-11-18), and a subagent is no command the rule
/// lists. And a turn the loop's timeout or a pod roll ends still loses
/// what it ran, which since 141be047 leaves an `interrupted` or `lost`
/// receipt that nothing in the prompt reads: the next turn reads it
/// first, and runs again what it cannot prove.
#[test]
fn a_turn_waits_for_its_subagent_and_starts_by_reading_what_the_last_one_lost() {
    let raw = std::fs::read_to_string(repo_root().join("infra/dev/factory-drain.md"))
        .expect("infra/dev/factory-drain.md");
    let prompt = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let between = |start: &str, end: &str| -> String {
        prompt
            .split_once(start)
            .and_then(|(_, rest)| rest.split_once(end))
            .map(|(rule, _)| rule.to_string())
            .unwrap_or_else(|| panic!("factory-drain.md has `{start}` before `{end}`"))
    };
    let rule6 = between(" 6. ", "## ");
    for needle in [
        "A subagent this turn dispatches",
        "waits for its report",
        "fold run 570fa370",
    ] {
        assert!(
            rule6.contains(needle),
            "rule 6 must carry `{needle}`: a turn that ends over its subagent stops it:\n{rule6}"
        );
    }
    let rule3 = between(" 3. ", " 4. ");
    for needle in [
        "`dev-build receipt --run <run>`",
        "`observed`",
        "`active`",
        "`lost` or `interrupted`",
        "outcome unknown",
        "run again",
        "never inferred from a log tail",
    ] {
        assert!(
            rule3.contains(needle),
            "rule 3 must carry `{needle}`: a receipt the next turn never reads is a loss nobody sees:\n{rule3}"
        );
    }
}

/// A seat turn never waits on a gate (backlog ba40cad5, triage run
/// f3d90af4). Measured 2026-11-22 on the claude-b-factory log: turn 111
/// spent four hours waiting on two builder subagents that were each
/// waiting on their own gate, and the loop's 14400 s timeout killed it
/// and both builders; turn 112 then re-armed waits on gate e508cb19 for
/// 1h40m, waiting for a review step that could not open until that gate
/// went green, while four green cars waited for its review and an order
/// rewritten at 01:02Z sat unread because the order was read once, at
/// the turn's start. Rule 6 already said a turn ends when its work waits
/// on a gate; its subagent sentence ("the turn waits for its report")
/// overrode it. So: a builder past its gate launch is handed off, a wait
/// is re-armed only after the order and MY WORK are read again, and a
/// turn that only waits ends — with the loop's kill bound lowered to a
/// backstop under which a turn that obeys the rule is never killed.
#[test]
fn a_seat_turn_never_waits_on_a_gate_and_rereads_its_order_before_any_wait() {
    let raw = std::fs::read_to_string(repo_root().join("infra/dev/factory-drain.md"))
        .expect("infra/dev/factory-drain.md");
    let prompt = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let rules = prompt
        .split_once(" 6. ")
        .and_then(|(_, rest)| rest.split_once("## "))
        .map(|(rule, _)| rule)
        .expect("factory-drain.md has its rule 6");
    // Review of car e63edc08 (run d6cc6e5a, F1): a builder's run lands
    // on its REPORT, not on the green (builder rule 8), and a run with no
    // report closes `unreported` two hours after it. Ending the turn at
    // the builder's gate launch killed the builder inside `--wait`
    // before it wrote one. So the turn waits for the report, records it
    // at once (a report sent before the green lands on it), and only
    // then stops waiting; it never waits on the gate itself. F2: the
    // seat cannot see a subagent's stdout, so the rule names where a
    // launch is read.
    //
    // Re-review (run 4409701b, B2): rule 7's 20-minute clock and its
    // "or end the turn" on a new order both ended a turn still holding a
    // builder that had not reported — the same kill by another route, on
    // nearly every builder, since this car's own build ran 34 minutes to
    // its launch. A subagent not yet reported is exempt from both exits:
    // the turn takes a new order in-turn and records the report before
    // it ends.
    for stale in [
        "lands on the green by itself",
        "counts as handed off",
        "leave its report to the turn that reads the verdict",
        "20 minutes of waiting with nothing else done ends the turn",
    ] {
        assert!(
            !rules.contains(stale),
            "rules 6-7 must not carry `{stale}`: ending the turn before the builder reports \
             loses its report:\n{rules}"
        );
    }
    for needle in [
        "waits for its REPORT",
        "`boss dispatch <run> --report`",
        "agent-run-lands-a-report-sent-before-green",
        "the builder's own `gate.log`",
        "the gate-run packet that names its run",
        "never waits on a gate",
        "a step that is not yet open",
        "goes in the `handoff`",
        "Before you re-arm any wait",
        "re-read your order keys (rule 2)",
        "`boss orient` MY WORK",
        "a ready review or order beats the wait",
        "20 minutes of waiting on anything else",
        "A subagent this turn dispatched that has not reported is exempt",
        "take the new order in this turn",
        "record its report first",
        "turn 112",
    ] {
        assert!(
            rules.contains(needle),
            "rules 6-7 must carry `{needle}`: a seat that waits on a gate idles the \
             factory's binding constraint, review:\n{rules}"
        );
    }

    // The backstop: the loop's own default, read from the line that sets
    // it. 14400 s killed turn 111 and the two builders it held; a turn
    // that obeys the 20-minute wait rule ends long before 7200 s, and
    // codex-factory's longest turn in five logs (2026-11-20..22) was
    // 2321 s.
    let script = std::fs::read_to_string(repo_root().join(SCRIPT)).expect(SCRIPT);
    // Re-review N1: the comment above the default carried the removed
    // claim that rules 6-7 end a turn at the gate launch.
    assert!(
        !script.contains("end a turn at its"),
        "factory-loop.sh's kill-bound comment still says the turn ends at the gate launch"
    );
    let default: u64 = script
        .lines()
        .find_map(|l| {
            l.trim()
                .strip_prefix("turn_timeout=${FACTORY_TURN_TIMEOUT:-")
        })
        .and_then(|rest| rest.strip_suffix('}'))
        .and_then(|n| n.parse().ok())
        .expect("factory-loop.sh sets turn_timeout=${FACTORY_TURN_TIMEOUT:-<seconds>}");
    assert!(
        (3600..=7200).contains(&default),
        "the turn kill bound is a backstop, {default}s: above 7200 it lets a wait-only turn \
         idle a seat for hours (turn 111, 14400 s); below 3600 it kills a turn still building"
    );
}

/// Claude Code -p, FAITHFUL to what the review of car aab5f34e measured
/// (run ce8970ce, Claude Code 2.1.326, 2026-11-17): EVERY turn fires
/// SessionStart (`source` startup, or resume for `--resume`) before its
/// work and SessionEnd (`reason` "other") after it. The stub runs the
/// commands the project's own `.claude/settings.json` wires for those
/// two events, with CLAUDE_PROJECT_DIR set as Claude Code sets it, so
/// the REAL session-start.sh and session-end.sh run under the loop.
/// The stub that stood here fired no hook at all, and so the gate was
/// green on a seat whose every turn filed and closed its own packet.
///
/// One turn per word of STUB_TURNS:
///   ok     — a clean turn;
///   cap    — an API error naming an overloaded model, then exit 1;
///   noconv — what Claude Code 2.1.326 prints for a resume id it has no
///            conversation for (measured 2026-11-17 against a scratch
///            config home), exit 1;
///   broke  — the words of 2026-12-24 for a refused credit balance, exit 1;
///   term   — a clean turn during which the seat is stopped: SIGTERM to
///            the loop (the grandparent: the loop runs `timeout`, which
///            runs this), as a pod roll or a kill-session sends it.
const CLAUDE_STUB: &str = r#"#!/usr/bin/env bash
echo "cli $*" >> "$STUB_LOG"
compgen -e | grep -E '^(ANTHROPIC_|CLAUDE_CODE_(OAUTH|USE)_)' | sed 's/^/cred-env /' >> "$STUB_LOG"
if [ -n "${ANTHROPIC_CONFIG_DIR:-}" ]; then
  (cd "$ANTHROPIC_CONFIG_DIR" && echo "cred-dir $ANTHROPIC_PROFILE $ANTHROPIC_CONFIG_DIR $(stat -c %a .) $(find . -type f | xargs)") >> "$STUB_LOG"
  mkdir "$ANTHROPIC_CONFIG_DIR/credentials"
  echo inert > "$ANTHROPIC_CONFIG_DIR/credentials/$ANTHROPIC_PROFILE.json"
fi
cat > /dev/null
id='' source=startup
while [ $# -gt 0 ]; do
  case $1 in
    --session-id) id=$2 ;;
    --resume) id=$2 source=resume ;;
  esac
  shift
done
fire() {
  local cmd
  while IFS= read -r cmd; do
    [ -n "$cmd" ] || continue
    printf '%s' "$2" | bash -c "$cmd" 2>> "$STUB_LOG.hooks"
  done < <(jq -r --arg e "$1" '.hooks[$e][]?.hooks[]?.command' "$CLAUDE_PROJECT_DIR/.claude/settings.json")
}
fire SessionStart "$(jq -nc --arg s "$id" --arg src "$source" --arg cwd "$PWD" \
  '{session_id: $s, source: $src, cwd: $cwd, hook_event_name: "SessionStart"}')"
n=$(( $(cat "$STUB_COUNT" 2>/dev/null || echo 0) + 1 ))
echo "$n" > "$STUB_COUNT"
read -r -a turns <<< "$STUB_TURNS"
code=0
case ${turns[$((n - 1))]:-ok} in
  cap) echo 'API Error: 529 {"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}'; code=1 ;;
  weekly) echo "You've hit your weekly limit · resets 6am (UTC)"; code=1 ;;
  broke) echo 'API Error: Credit balance is too low · Add funds: https://example.invalid/billing'; code=1 ;;
  noconv) echo "No conversation found with session ID: $id"; code=1 ;;
  term) kill -TERM "$(cut -d' ' -f4 "/proc/$PPID/stat")"; echo "seat turn done"; ;;
  *) echo "seat turn done" ;;
esac
fire SessionEnd "$(jq -nc --arg s "$id" --arg cwd "$PWD" \
  '{session_id: $s, reason: "other", cwd: $cwd, hook_event_name: "SessionEnd"}')"
exit "$code"
"#;

/// The system of record the hooks and the loop write to, as state: a
/// directory per work-session under STUB_WORLD holding its metadata and
/// whether it is open. `boss job file` files one (answering the real
/// verb's confirmation line, which session-start.sh copies the id
/// from); `boss-api GET /api/jobs/<id>` answers its `active` step,
/// ready while open and completed once closed; the step PUT that
/// session-end.sh sends closes it (work-session.toml: `active` is the
/// terminal step); a list read answers the OPEN sessions whose metadata
/// carries the filter the query names. Every metadata PATCH is logged
/// as `NOTE <body>` (what the codex fixture logs) and as `ON <id>
/// <open|closed> <body>`, so a test reads which packet a write landed
/// on and whether it was open when it did.
const WORLD_BOSS_STUB: &str = r#"#!/usr/bin/env bash
if [ "$1 $2" = 'rule classify-seat-limit' ]; then
  echo "error: unrecognized subcommand 'classify-seat-limit'" >&2
  exit 2
fi
echo "boss $*" >> "$STUB_LOG"
case "$1 $2" in
  'job file')
    meta=''
    while [ $# -gt 0 ]; do [ "$1" = --metadata ] && meta=$2; shift; done
    mkdir -p "$STUB_WORLD"
    n=$(( $(ls "$STUB_WORLD" | wc -l) + 1 ))
    id=$(printf '00000000-0000-4000-8000-%012d' "$n")
    mkdir -p "$STUB_WORLD/$id"
    cp "$meta" "$STUB_WORLD/$id/metadata.json"
    echo open > "$STUB_WORLD/$id/status"
    echo "FILED $id" >> "$STUB_LOG"
    echo "boss job: filed $id  \"Session\" — confirmed by reading it back"
    ;;
  'job patch') exit 0 ;;
  *) exit 1 ;;
esac
"#;

const WORLD_API_STUB: &str = r#"#!/usr/bin/env bash
echo "boss-api $1 $2" >> "$STUB_LOG"
[ "${STUB_API_DOWN:-}" = 1 ] && { echo "curl: (7) Failed to connect" >&2; exit 7; }
path=${2%%\?*}
id=${path#/api/jobs/}
id=${id%%/*}
case "$1 $path" in
  'GET /api/agents')
    echo '{"data":[{"id":"agent-claude-b","aliases":["claude-b@algedonic.dev"]},{"id":"agent-claude","aliases":["claude@algedonic.dev"]}]}'
    ;;
  'GET /api/pools')
    [ -n "${STUB_POOLS:-}" ] || exit 9
    cat "$STUB_POOLS"
    ;;
  'GET /api/jobs')
    q=${2#*metadata=}
    for d in $(ls -r "$STUB_WORLD" 2>/dev/null); do
      [ "$(cat "$STUB_WORLD/$d/status")" = open ] || continue
      m=$STUB_WORLD/$d/metadata.json
      a=$(jq -r '{actor} | tojson | @uri' "$m")
      as=$(jq -r '{actor, session_id} | tojson | @uri' "$m")
      if [ "$q" = "$a" ] || [ "$q" = "$as" ]; then
        jq -c --arg id "$d" '{id:$id, kind:"work-session", status:"open", metadata:.}' "$m"
      fi
    done | jq -sc '{data: ., total: length}'
    ;;
  'GET /api/jobs/'*)
    [ -d "$STUB_WORLD/$id" ] || { echo "HTTP:404" >&2; exit 1; }
    st=ready
    [ "$(cat "$STUB_WORLD/$id/status")" = closed ] && st=completed
    jq -nc --arg id "$id" --arg st "$st" \
      '{id: $id, kind: "work-session", steps: [{id: "st-opened", spec_slug: "opened", status: "completed"}, {id: "st-active", spec_slug: "active", status: $st}]}'
    ;;
  'PATCH /api/jobs/'*'/steps/'*'/metadata') ;;
  'PUT /api/jobs/'*'/steps/'*)
    echo closed > "$STUB_WORLD/$id/status"
    echo "CLOSED $id" >> "$STUB_LOG"
    ;;
  'PATCH /api/jobs/'*'/metadata')
    { printf 'NOTE '; tr -d '\n' < "$3"; echo; } >> "$STUB_LOG"
    { printf 'ON %s %s ' "$id" "$(cat "$STUB_WORLD/$id/status" 2>/dev/null || echo absent)"; tr -d '\n' < "$3"; echo; } >> "$STUB_LOG"
    [ -d "$STUB_WORLD/$id" ] && jq -s '.[0] + .[1]' "$STUB_WORLD/$id/metadata.json" "$3" > "$STUB_WORLD/$id/m.json" \
      && mv "$STUB_WORLD/$id/m.json" "$STUB_WORLD/$id/metadata.json"
    ;;
  *) exit 9 ;;
esac
echo "HTTP:200" >&2
"#;

impl Fixture {
    /// A fixture whose `claude` is the faithful stub above, firing the
    /// project's real hooks into a stateful system of record.
    fn claude(name: &str) -> Self {
        let f = Self::new(name);
        write_exec(&f.stubs.join("claude"), CLAUDE_STUB);
        write_exec(&f.stubs.join("boss"), WORLD_BOSS_STUB);
        write_exec(&f.stubs.join("boss-api"), WORLD_API_STUB);
        f
    }

    /// Run a claude seat as the pod runs it: the seat's actor signs the
    /// hooks, the hooks keep their state under this fixture, and the
    /// hooks are the project's, read out of `.claude/settings.json`.
    fn run_claude_seat(&self, seat: &str, actor: &str, turns: &str, max: usize) -> (i32, String) {
        self.run_claude_seat_with(seat, actor, turns, max, &[])
    }

    fn run_claude_seat_with(
        &self,
        seat: &str,
        actor: &str,
        turns: &str,
        max: usize,
        extra_env: &[(&str, &str)],
    ) -> (i32, String) {
        let state = self.root.join("hook-state");
        let world = self.root.join("world");
        let cli = self.stubs.join("claude");
        let root = repo_root();
        let mut env = vec![
            ("FACTORY_CLI", cli.to_str().unwrap()),
            ("BOSS_ACTOR", actor),
            ("FACTORY_SESSION_ACTOR", actor),
            ("BOSS_HOOK_STATE", state.to_str().unwrap()),
            ("STUB_WORLD", world.to_str().unwrap()),
            ("CLAUDE_PROJECT_DIR", root.to_str().unwrap()),
        ];
        env.extend_from_slice(extra_env);
        self.run_seat(&[seat], turns, max, &env)
    }

    /// The work-sessions filed, in filing order.
    fn filed(&self) -> Vec<String> {
        self.lines("FILED ")
            .iter()
            .map(|l| l["FILED ".len()..].to_string())
            .collect()
    }

    /// The work-sessions closed, in closing order.
    fn closed(&self) -> Vec<String> {
        self.lines("CLOSED ")
            .iter()
            .map(|l| l["CLOSED ".len()..].to_string())
            .collect()
    }

    /// Every metadata write: the packet it landed on, whether that
    /// packet was open when it did, and the body.
    fn landed(&self) -> Vec<(String, String, serde_json::Value)> {
        self.lines("ON ")
            .iter()
            .map(|l| {
                let mut it = l["ON ".len()..].splitn(3, ' ');
                let id = it.next().unwrap_or_default().to_string();
                let state = it.next().unwrap_or_default().to_string();
                let body = serde_json::from_str(it.next().unwrap_or_default())
                    .unwrap_or_else(|e| panic!("a write's body is JSON ({e}): {l}"));
                (id, state, body)
            })
            .collect()
    }

    /// The turn heartbeats as (packet, open|closed, phase, turn).
    fn beats_landed(&self) -> Vec<(String, String, String, u64)> {
        self.landed()
            .into_iter()
            .filter_map(|(id, state, b)| {
                let t = b.get("factory_turn")?;
                Some((
                    id,
                    state,
                    t["phase"].as_str().unwrap_or_default().to_string(),
                    t["turn"].as_u64().unwrap_or_default(),
                ))
            })
            .collect()
    }
}

/// B1 of review ce8970ce, on car aab5f34e: Claude Code -p fires
/// SessionStart and SessionEnd on EVERY turn, so a seat whose turns end
/// its work-session files and closes one packet per turn, and the
/// loop's heartbeats and restart notes never find one open — the proof
/// probe could never pass. The seat's loop OWNS its work-session: ONE
/// packet for the conversation, open across every turn, carrying every
/// turn's start and end heartbeat and the failed turn's restart note,
/// and ended by the loop when the loop stops.
#[test]
fn a_claude_seat_keeps_one_open_work_session_across_turns_that_fire_the_real_hooks() {
    let f = Fixture::claude("claude-seat-owns-its-session");
    let (rc, out) = f.run_claude_seat("claude-b-factory", "claude-b@algedonic.dev", "ok cap ok", 3);
    assert_eq!(rc, 0, "{out}");
    let hooks = std::fs::read_to_string(f.root.join("stub.log.hooks")).unwrap_or_default();
    assert!(
        hooks.contains("boss-hook session-end"),
        "the stub fires the project's real SessionEnd hook every turn: {hooks}"
    );
    let filed = f.filed();
    assert_eq!(
        filed.len(),
        1,
        "ONE work-session for the seat's conversation, not one per turn:\n{}\n{hooks}",
        f.log()
    );
    let ws = &filed[0];
    let beats = f.beats_landed();
    let want: Vec<(String, String, String, u64)> = (1..=3)
        .flat_map(|t| {
            ["start", "end"]
                .into_iter()
                .map(move |p| (p.to_string(), t))
        })
        .map(|(p, t)| (ws.clone(), "open".to_string(), p, t))
        .collect();
    assert_eq!(
        beats,
        want,
        "every turn's start AND end heartbeat lands on the one OPEN packet:\n{}",
        f.log()
    );
    let notes: Vec<_> = f
        .landed()
        .into_iter()
        .filter(|(_, _, b)| {
            b.as_object()
                .is_some_and(|o| o.keys().any(|k| k.starts_with("factory_restart_")))
        })
        .collect();
    assert_eq!(notes.len(), 1, "{}", f.log());
    assert_eq!(
        (&notes[0].0, notes[0].1.as_str()),
        (ws, "open"),
        "the failed turn's restart note lands on the open packet: {notes:?}"
    );
    assert_eq!(
        f.closed(),
        std::slice::from_ref(ws),
        "no turn's end closes it; the loop ends it once, when it stops:\n{}",
        f.log()
    );
    let meta: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(f.root.join("world").join(ws).join("metadata.json"))
            .expect("the packet's metadata"),
    )
    .expect("JSON");
    assert_eq!(meta["actor"], "claude-b@algedonic.dev", "{meta}");
    assert_eq!(meta["source"], "seat", "{meta}");
    let turns = f.turns();
    let id = turns[0]
        .strip_prefix("cli -p --permission-mode auto --session-id ")
        .unwrap_or_else(|| panic!("the first turn names its conversation: {}", turns[0]));
    assert_eq!(meta["session_id"], id, "{meta}");
}

/// The Claude seats (backlog b513514c): the loop
/// takes a seat, reads its row, and drives Claude Code's non-interactive
/// mode the way it drives codex — under a conversation id the loop
/// chose, resumed every later turn, with the seat's pause and the
/// backoff ladder.
#[test]
fn a_claude_seat_resumes_its_own_conversation_and_beats_on_its_own_session() {
    let f = Fixture::claude("claude-seat");
    let (rc, out) = f.run_claude_seat("claude-b-factory", "claude-b@algedonic.dev", "ok cap ok", 3);
    assert_eq!(rc, 0, "{out}");
    let turns = f.turns();
    assert_eq!(turns.len(), 3, "{}", f.log());
    let id = turns[0]
        .strip_prefix("cli -p --permission-mode auto --session-id ")
        .unwrap_or_else(|| panic!("the first turn names its conversation: {}", turns[0]))
        .to_string();
    assert_eq!(id.len(), 36, "a uuid: {id}");
    for t in &turns[1..] {
        assert_eq!(t, &format!("cli -p --permission-mode auto --resume {id}"));
    }
    // The seat's row: pause 60.
    assert_eq!(f.sleeps(), ["sleep 60", "sleep 120"], "{}", f.log());
    let beats = f.heartbeats();
    assert!(
        beats.len() == 6
            && beats
                .iter()
                .all(|b| b["factory_turn"]["seat"] == "claude-b-factory"),
        "{beats:?}"
    );
    let notes = f.notes();
    assert_eq!(notes.len(), 1, "{notes:?}");
    let note = notes[0].as_object().unwrap().values().next().unwrap();
    assert_eq!(note["reason"], "model rate or capacity limit", "{note}");
    assert_eq!(note["seat"], "claude-b-factory", "{note}");
}

const OWN_SEAT: &str =
    "claude-b-factory claude claude-b@algedonic.dev infra/dev/factory-drain.md 60 claude-b -";
const OWN_ACCOUNT: &str = "account:anthropic:claude-b";
/// The answer of the tree as it stands: the records allow credits and
/// the account has its profile, but no token is mounted.
const NOT_ACTIVATED: &str = "no credits launch is activated for this seat: \
     no token file at /var/run/secrets/anthropic.com/token";

/// The pool rows of an account whose every record allows credits at the
/// instant LIMIT_DATE_STUB answers (2026-11-30T02:20Z): the seat's agent
/// drawn by one account, 80% of its week used with 57% of it elapsed,
/// and an unexpired grant with a balance. The other account is beside it
/// with no credits row, as on 2026-12-26.
fn pools_allowing_credits() -> serde_json::Value {
    serde_json::json!([
        {"name": "account:anthropic:claude-a", "status": "active", "draws": ["agent-claude"],
         "subscription_weekly_usage": {"used_percent": 80.0,
            "resets_at": "2026-12-03T02:00:00Z", "read_at": "2026-11-30T01:00:00.25Z"}},
        {"name": OWN_ACCOUNT, "status": "active", "draws": ["agent-claude-b"],
         "subscription_weekly_usage": {"used_percent": 80.0,
            "resets_at": "2026-12-03T02:00:00Z", "read_at": "2026-11-30T01:00:00.25Z"}},
        {"name": "credits:anthropic:claude-b", "status": "active", "unit": "USD",
         "provider_grant": {"account": OWN_ACCOUNT,
            "granted_at": "2026-11-18T00:00:00Z", "expires_at": "2026-12-18T00:00:00Z"},
         "api_credit_balance": {"remaining": "199.98", "source": "provider-console",
            "read_at": "2026-11-29T17:20:00Z", "expires_at": "2026-12-18T00:00:00Z"}},
        {"name": "robots:opus", "status": "active"},
    ])
}

/// One turn of `seat` under `declared` billing and these pool rows: the
/// billing record its start and end beats both carry, and the output.
fn billed_turn(
    name: &str,
    row: &str,
    pools: &str,
    env: &[(&str, &str)],
) -> (Fixture, serde_json::Value, String) {
    let f = Fixture::claude(name);
    write_exec(&f.stubs.join("date"), LIMIT_DATE_STUB);
    let seats = f.root.join("seats.tsv");
    std::fs::write(&seats, format!("{row}\n")).unwrap();
    let rows = f.root.join("pools.json");
    std::fs::write(&rows, pools).unwrap();
    let mut all = vec![
        ("FACTORY_SEATS", seats.to_str().unwrap()),
        ("STUB_POOLS", rows.to_str().unwrap()),
    ];
    all.extend_from_slice(env);
    let mut cells = row.split_whitespace();
    let (seat, actor) = (cells.next().unwrap(), cells.nth(1).unwrap());
    let (rc, out) = f.run_claude_seat_with(seat, actor, "ok", 1, &all);
    assert_eq!(rc, 0, "{name}: {out}");
    let turns = f.turns();
    assert_eq!(turns.len(), 1, "{name}: the seat always works: {turns:?}");
    let id = turns[0]
        .strip_prefix("cli -p --permission-mode auto --session-id ")
        .unwrap_or_else(|| panic!("{name}: the ordinary login argv: {}", turns[0]));
    assert_eq!(id.len(), 36, "{name}: nothing follows the id: {id}");
    assert!(f.notes().is_empty(), "{name}: {}", f.log());
    let beats = f.heartbeats();
    assert_eq!(beats.len(), 2, "{name}: {beats:?}");
    let billing = beats[0]["factory_turn"]["billing"].clone();
    assert_eq!(beats[1]["factory_turn"]["billing"], billing, "{name}");
    (f, billing, out)
}

/// The choice is read before each turn, and no choice stops a seat: from
/// 2026-12-17 a `credits` or unreadable declaration paused it before it
/// took work, which is the lost seat of 2026-12-18 by another road.
#[test]
fn a_claude_seat_rereads_its_billing_request_and_always_runs_its_turn() {
    let f = Fixture::claude("claude-billing");
    write_exec(&f.stubs.join("date"), LIMIT_DATE_STUB);
    let seats = f.root.join("seats.tsv");
    let other = "conductor claude claude@algedonic.dev infra/dev/drain.md 600 - - credits";
    std::fs::write(&seats, format!("{other}\n{OWN_SEAT}\n")).unwrap();
    for choice in ["credits", "invalid-choice", "login"] {
        std::fs::write(
            f.root.join(format!("{choice}.tsv")),
            format!("{other}\n{OWN_SEAT} {choice}\n"),
        )
        .unwrap();
    }
    let pools = f.root.join("pools.json");
    std::fs::write(&pools, pools_allowing_credits().to_string()).unwrap();
    write_exec(
        &f.stubs.join("fake-sleep"),
        r#"#!/usr/bin/env bash
set -eu
echo "sleep $*" >> "$STUB_LOG"
case $(grep -c '^sleep ' "$STUB_LOG") in
  1) choice=credits ;;
  2) choice=invalid-choice ;;
  3) choice=login ;;
esac
cp "${STUB_LOG%/*}/$choice.tsv" "$FACTORY_SEATS"
"#,
    );
    let (rc, out) = f.run_claude_seat_with(
        "claude-b-factory",
        "claude-b@algedonic.dev",
        "ok ok ok ok",
        4,
        &[
            ("FACTORY_SEATS", seats.to_str().unwrap()),
            ("STUB_POOLS", pools.to_str().unwrap()),
        ],
    );
    assert_eq!(rc, 0, "{out}");
    assert!(!out.contains("invalid-choice"), "{out}");
    assert_eq!(f.sleeps(), ["sleep 60", "sleep 60", "sleep 60"]);
    assert!(f.notes().is_empty(), "{}", f.log());
    let turns = f.turns();
    assert_eq!(turns.len(), 4, "{turns:?}");
    let id = turns[0]
        .strip_prefix("cli -p --permission-mode auto --session-id ")
        .expect("first turn uses ordinary Claude argv");
    for turn in &turns[1..] {
        assert_eq!(
            turn,
            &format!("cli -p --permission-mode auto --resume {id}")
        );
    }
    let login = serde_json::json!({"requested": "login", "payer": "subscription-login",
        "basis": "launch", "account": OWN_ACCOUNT});
    let mut credits = login.clone();
    credits["requested"] = "credits".into();
    credits["reason"] = NOT_ACTIVATED.into();
    let mut invalid = login.clone();
    invalid["requested"] = "invalid".into();
    invalid["reason"] = "the billing declaration is invalid or unreadable".into();
    let beats = f.heartbeats();
    assert_eq!(beats.len(), 8, "{beats:?}");
    for (turn, want) in [&login, &credits, &invalid, &login].into_iter().enumerate() {
        for beat in &beats[2 * turn..2 * turn + 2] {
            assert_eq!(&beat["factory_turn"]["billing"], want, "turn {}", turn + 1);
        }
    }
}

/// Credits asked for and not proven allowed is a login turn that says
/// why, one record at a time. The last word is always that no credits
/// launch is activated: no manifest in this tree mounts a token.
#[test]
fn a_credits_request_runs_on_the_login_and_records_the_first_reason() {
    type Edit = fn(&mut serde_json::Value);
    let cases: [(&str, Edit, &str); 19] = [
        ("allowed", |_| (), NOT_ACTIVATED),
        (
            "retired-credits",
            |p| p[2]["status"] = "retired".into(),
            "no one active credits pool names account:anthropic:claude-b",
        ),
        (
            "other-accounts-credits",
            |p| p[2]["provider_grant"]["account"] = "account:anthropic:claude-a".into(),
            "no one active credits pool names account:anthropic:claude-b",
        ),
        (
            "two-credits",
            |p| {
                let twin = p[2].clone();
                p.as_array_mut().unwrap().push(twin);
            },
            "no one active credits pool names account:anthropic:claude-b",
        ),
        (
            "credits-in-another-unit",
            |p| p[2]["unit"] = "slot".into(),
            "credits:anthropic:claude-b cannot be read",
        ),
        (
            "bad-expiry",
            |p| p[2]["provider_grant"]["expires_at"] = "soon".into(),
            "credits:anthropic:claude-b cannot be read",
        ),
        (
            "expired",
            |p| {
                p[2]["provider_grant"]["expires_at"] = "2026-11-30T02:20:00Z".into();
                p[2]["api_credit_balance"]["expires_at"] = "2026-11-30T02:20:00Z".into();
            },
            "the grant of credits:anthropic:claude-b is not in its period",
        ),
        (
            "not-yet-granted",
            |p| p[2]["provider_grant"]["granted_at"] = "2026-12-01T00:00:00Z".into(),
            "the grant of credits:anthropic:claude-b is not in its period",
        ),
        (
            "no-balance",
            |p| p[2]["api_credit_balance"] = serde_json::Value::Null,
            "credits:anthropic:claude-b cannot be read",
        ),
        (
            "balance-of-the-last-period",
            |p| p[2]["api_credit_balance"]["read_at"] = "2026-11-17T00:00:00Z".into(),
            "the balance of credits:anthropic:claude-b was not read in this grant",
        ),
        (
            "balance-from-the-future",
            |p| p[2]["api_credit_balance"]["read_at"] = "2026-12-01T00:00:00Z".into(),
            "the balance of credits:anthropic:claude-b was not read in this grant",
        ),
        (
            "balance-of-another-grant",
            |p| p[2]["api_credit_balance"]["expires_at"] = "2026-12-19T00:00:00Z".into(),
            "the balance of credits:anthropic:claude-b was not read in this grant",
        ),
        (
            "spent",
            |p| p[2]["api_credit_balance"]["remaining"] = "0".into(),
            "the balance of credits:anthropic:claude-b is spent",
        ),
        (
            "no-weekly-reading",
            |p| p[1]["subscription_weekly_usage"] = serde_json::Value::Null,
            "the subscription pays first: account:anthropic:claude-b has no weekly reading from the last day",
        ),
        (
            "old-weekly-reading",
            |p| p[1]["subscription_weekly_usage"]["read_at"] = "2026-11-29T02:19:59Z".into(),
            "the subscription pays first: account:anthropic:claude-b has no weekly reading from the last day",
        ),
        (
            "week-over",
            |p| p[1]["subscription_weekly_usage"]["resets_at"] = "2026-11-30T02:00:00Z".into(),
            "the subscription pays first: account:anthropic:claude-b has no weekly reading from the last day",
        ),
        (
            "on-pace",
            |p| p[1]["subscription_weekly_usage"]["used_percent"] = 56.0.into(),
            "the subscription pays first: account:anthropic:claude-b is within its weekly pace",
        ),
        (
            "nobodys-account",
            |p| p[1]["draws"] = serde_json::json!([]),
            "no one active account pool draws agent-claude-b",
        ),
        (
            "two-accounts",
            |p| p[0]["draws"] = serde_json::json!(["agent-claude-b"]),
            "no one active account pool draws agent-claude-b",
        ),
    ];
    for (name, edit, reason) in cases {
        let mut pools = pools_allowing_credits();
        edit(&mut pools);
        let (f, billing, out) = billed_turn(
            &format!("claude-credits-{name}"),
            &format!("{OWN_SEAT} credits"),
            &pools.to_string(),
            &[],
        );
        assert_eq!(billing["requested"], "credits", "{name}: {billing}");
        assert_eq!(billing["payer"], "subscription-login", "{name}: {billing}");
        assert_eq!(billing["reason"], reason, "{name}: {billing}");
        let account = if reason.contains("account pool draws") {
            serde_json::Value::Null
        } else {
            OWN_ACCOUNT.into()
        };
        assert_eq!(billing["account"], account, "{name}: {billing}");
        assert!(out.contains(reason), "{name}: the loop log says it: {out}");
        assert!(f.lines("cred-env ").is_empty(), "{name}: {}", f.log());
    }
}

/// A read that did not answer is no fact: the login, the reason, and no
/// account named. The other account's seat finds no credits of its own,
/// whatever Claude B's row holds.
#[test]
fn an_unread_record_or_another_accounts_credits_is_a_login_turn() {
    for (name, pools) in [
        ("empty", ""),
        ("prose", "not json"),
        ("denied", r#"{"error":"denied"}"#),
        ("bad-row", "[7]"),
    ] {
        let (_, billing, _) = billed_turn(
            &format!("claude-credits-unread-{name}"),
            &format!("{OWN_SEAT} credits"),
            pools,
            &[],
        );
        assert_eq!(
            billing,
            serde_json::json!({"requested": "credits", "payer": "subscription-login",
                "basis": "launch", "account": null,
                "reason": "the account records could not be read"}),
            "{name}"
        );
    }
    let (_, billing, _) = billed_turn(
        "claude-credits-the-other-seat",
        "conductor claude claude@algedonic.dev infra/dev/drain.md 600 - - credits",
        &pools_allowing_credits().to_string(),
        &[],
    );
    assert_eq!(billing["account"], "account:anthropic:claude-a");
    assert_eq!(
        billing["reason"],
        "no one active credits pool names account:anthropic:claude-a"
    );
}

/// Claude Code puts these files ahead of the login, and one of them
/// (`apiKeyHelper` in the login home) paid for claude-b's turns from
/// 2026-12-17. No turn is launched beside one (review 67dc5cf7 F1): the
/// seat holds before it takes work, its beat names the source and never
/// its value, and the first pass that finds the source gone begins the
/// conversation the hold opened the packet for.
#[test]
fn a_file_ahead_of_the_login_holds_the_seat_until_it_is_gone() {
    let clean = r#"{"model":"opus"}"#;
    for (name, file, body, source) in [
        ("plain", "settings.json", clean, None),
        (
            "helper",
            "settings.json",
            r#"{"apiKeyHelper":"print-marker-value"}"#,
            Some("apiKeyHelper"),
        ),
        (
            "env-block",
            "settings.json",
            r#"{"env":{"ANTHROPIC_API_KEY":"print-marker-value"}}"#,
            Some("ANTHROPIC_API_KEY"),
        ),
        (
            "broken",
            "settings.json",
            "print-marker-value",
            Some("unreadable settings"),
        ),
        (
            "profile",
            "configs/default.json",
            "print-marker-value",
            Some("an active Anthropic profile"),
        ),
    ] {
        let f = Fixture::claude(&format!("claude-ahead-{name}"));
        write_exec(&f.stubs.join("date"), LIMIT_DATE_STUB);
        let seats = f.root.join("seats.tsv");
        std::fs::write(&seats, format!("{OWN_SEAT} credits\n")).unwrap();
        let pools = f.root.join("pools.json");
        std::fs::write(&pools, pools_allowing_credits().to_string()).unwrap();
        let home = f.root.join("home");
        std::fs::create_dir_all(home.join("configs")).unwrap();
        std::fs::write(home.join(file), body).unwrap();
        // The source goes away while the seat waits after its second pass.
        write_exec(
            &f.stubs.join("fake-sleep"),
            r#"#!/usr/bin/env bash
set -eu
echo "sleep $*" >> "$STUB_LOG"
if [ "$(grep -c '^sleep ' "$STUB_LOG")" = 2 ]; then
  rm -f "$CLAUDE_CONFIG_DIR/settings.json" "$CLAUDE_CONFIG_DIR/configs/default.json"
fi
"#,
        );
        let (rc, out) = f.run_claude_seat_with(
            "claude-b-factory",
            "claude-b@algedonic.dev",
            "ok ok ok ok",
            4,
            &[
                ("FACTORY_SEATS", seats.to_str().unwrap()),
                ("STUB_POOLS", pools.to_str().unwrap()),
                ("CLAUDE_CONFIG_DIR", home.to_str().unwrap()),
                ("ANTHROPIC_CONFIG_DIR", home.to_str().unwrap()),
            ],
        );
        assert_eq!(rc, 0, "{name}: {out}");
        assert_eq!(f.sleeps(), ["sleep 60"; 3], "{name}");
        assert!(!out.contains("print-marker-value"), "{name}: {out}");
        assert!(!f.log().contains("print-marker-value"), "{name}");
        assert_eq!(f.filed().len(), 1, "{name}: one packet: {}", f.log());
        let turns = f.turns();
        let beats: Vec<_> = f
            .heartbeats()
            .iter()
            .map(|b| b["factory_turn"].clone())
            .collect();
        let held = if source.is_some() { 2 } else { 0 };
        assert_eq!(turns.len(), 4 - held, "{name}: {turns:?}");
        assert_eq!(beats.len(), held + 2 * turns.len(), "{name}: {beats:?}");
        let id = turns[0]
            .strip_prefix("cli -p --permission-mode auto --session-id ")
            .unwrap_or_else(|| panic!("{name}: the first turn begins it: {turns:?}"));
        for turn in &turns[1..] {
            assert_eq!(
                turn,
                &format!("cli -p --permission-mode auto --resume {id}"),
                "{name}"
            );
        }
        for (n, beat) in beats.iter().enumerate() {
            let billing = &beat["billing"];
            assert_eq!(billing["requested"], "credits", "{name}: {beat}");
            assert_eq!(billing["account"], OWN_ACCOUNT, "{name}: {beat}");
            if n < held {
                assert_eq!(beat["phase"], "billing", "{name}: {beat}");
                assert_eq!(billing["payer"], serde_json::Value::Null, "{name}");
                assert_eq!(
                    billing["held"],
                    format!("{} would be used ahead of the login", source.unwrap()),
                    "{name}"
                );
            } else {
                assert_ne!(beat["phase"], "billing", "{name}: {beat}");
                assert_eq!(billing["payer"], "subscription-login", "{name}");
                assert!(billing.get("held").is_none(), "{name}: {beat}");
            }
        }
    }
}

/// A variable is this process's own, so the seat drops it and works: the
/// CLI inherits none of them, whatever the row asks for (F1 again).
#[test]
fn no_turn_inherits_a_variable_that_outranks_the_login() {
    let names = [
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_VERTEX",
        "CLAUDE_CODE_USE_FOUNDRY",
        "ANTHROPIC_AUTH_TOKEN",
        "ANTHROPIC_API_KEY",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "ANTHROPIC_PROFILE",
        "ANTHROPIC_FEDERATION_RULE_ID",
    ];
    let env = names.map(|n| (n, "print-marker-value"));
    let pools = pools_allowing_credits().to_string();
    for choice in ["login", "credits"] {
        let (f, billing, out) = billed_turn(
            &format!("claude-inherits-{choice}"),
            &format!("{OWN_SEAT} {choice}"),
            &pools,
            &env,
        );
        assert_eq!(billing["payer"], "subscription-login", "{billing}");
        let inherited = f.lines("cred-env ");
        assert!(inherited.is_empty(), "{choice}: {inherited:?}");
        for name in names {
            assert!(out.contains(&format!("{name} is dropped")), "{name}: {out}");
        }
        assert!(!out.contains("print-marker-value"), "{out}");
        assert!(!f.log().contains("print-marker-value"), "{choice}");
    }
}

/// A seat with everything a credits turn needs, all of it inert: records
/// that allow credits, a profile for its account and a token file. The
/// clock moves an hour at each sleep, so a record can be read again after
/// a turn, and `boss` answers as the live reader does, from its own
/// compiled words. `after_sleep` is what the world does while the seat
/// waits.
struct Armed {
    f: Fixture,
    seat: String,
    seats: PathBuf,
    pools: PathBuf,
    profiles: PathBuf,
}

impl Armed {
    /// The seat is the test's own, so that a test can tell its directories in
    /// /dev/shm from those of the others running now.
    fn new(name: &str, after_sleep: &str) -> Self {
        use boss_jobs::operating_rules::{
            compiled_seat_limit_wordings, resolve_seat_limit_wordings,
        };
        use boss_jobs::rule_lineage::RuntimeRuleReadError;
        let f = Fixture::claude(&format!("claude-armed-{name}"));
        let compiled = compiled_seat_limit_wordings();
        let rule =
            resolve_seat_limit_wordings(Err(RuntimeRuleReadError::Unavailable), None, &compiled)
                .expect("the compiled default resolves");
        let mut arms = String::new();
        for (word, said) in [
            (
                "Credit balance",
                "API Error: Credit balance is too low · Add funds: https://example.invalid/billing",
            ),
            ("overloaded_error", "API Error: 529 overloaded_error"),
        ] {
            let e = rule
                .value
                .claude
                .evidence_with_credit_balance(said.as_bytes(), true)
                .unwrap();
            let decision = serde_json::json!({"rule": "seat-limit-wordings", "limit": e.limit,
                "reset_hints": e.reset_hints, "credit_balance_exhausted": e.credit_balance_exhausted,
                "cache": null});
            arms += &format!(
                "  if [ \"$4\" != 0 ] && grep -qF '{word}' \"$5\"; then echo '{decision}'; exit 0; fi\n"
            );
        }
        let clean = serde_json::json!({"rule": "seat-limit-wordings", "limit": false,
            "reset_hints": [], "credit_balance_exhausted": false, "cache": null});
        let reader = WORLD_BOSS_STUB.replace(
            "  echo \"error: unrecognized subcommand 'classify-seat-limit'\" >&2\n  exit 2",
            &format!("  cat >/dev/null\n{arms}  echo '{clean}'\n  exit 0"),
        );
        assert_ne!(
            reader, WORLD_BOSS_STUB,
            "the stub's reader arm was replaced"
        );
        write_exec(&f.stubs.join("boss"), &reader);
        write_exec(
            &f.stubs.join("date"),
            r#"#!/usr/bin/env bash
if [ "$*" = '-u +%s' ]; then
  start=$(/usr/bin/date -u -d '2026-11-30T02:20:00Z' +%s)
  echo $((start + 3600 * $(grep -c '^sleep ' "$STUB_LOG")))
  exit 0
fi
exec /usr/bin/date "$@"
"#,
        );
        write_exec(
            &f.stubs.join("fake-sleep"),
            &format!(
                "#!/usr/bin/env bash\nset -eu\necho \"sleep $*\" >> \"$STUB_LOG\"\n\
                 n=$(grep -c '^sleep ' \"$STUB_LOG\")\n{after_sleep}\n"
            ),
        );
        let (seats, pools) = (f.root.join("seats.tsv"), f.root.join("pools.json"));
        let seat = format!("claude-b-{name}");
        let row = OWN_SEAT.replacen("claude-b-factory", &seat, 1);
        std::fs::write(&seats, format!("{row} credits\n")).unwrap();
        std::fs::write(&pools, pools_allowing_credits().to_string()).unwrap();
        let profiles = f.root.join("profiles");
        create_dir(&profiles);
        let armed = Self {
            f,
            seat,
            seats,
            pools,
            profiles,
        };
        std::fs::write(armed.token(), "inert").unwrap();
        for account in ["claude-a", "claude-b", "default"] {
            armed.write_profile(account, &armed.profile());
        }
        armed
    }

    fn token(&self) -> PathBuf {
        self.f.root.join("token")
    }

    /// The shipped profile's shape, with ids that name nobody.
    fn profile(&self) -> serde_json::Value {
        serde_json::json!({"version": "1.0",
            "authentication": {"type": "oidc_federation", "federation_rule_id": "fdrl_0inert",
                "service_account_id": "svac_0inert",
                "identity_token": {"source": "file", "path": self.token()}},
            "organization_id": "00000000-0000-0000-0000-000000000000",
            "workspace_id": "wrkspc_0inert", "base_url": "https://api.anthropic.com"})
    }

    fn write_profile(&self, account: &str, body: &serde_json::Value) {
        std::fs::write(
            self.profiles.join(format!("{account}.json")),
            body.to_string(),
        )
        .unwrap();
    }

    fn launch(&self, turns: &str, max: usize) -> (i32, String) {
        self.f.run_claude_seat_with(
            &self.seat,
            "claude-b@algedonic.dev",
            turns,
            max,
            &[
                ("FACTORY_SEATS", self.seats.to_str().unwrap()),
                ("STUB_POOLS", self.pools.to_str().unwrap()),
                ("FACTORY_PROFILES", self.profiles.to_str().unwrap()),
            ],
        )
    }

    fn run(&self, turns: &str, max: usize) -> String {
        let (rc, out) = self.launch(turns, max);
        assert_eq!(rc, 0, "{out}");
        out
    }

    /// Per CLI turn, whether it was launched on a profile. Every one that
    /// was named its own account's, held nothing else, was private and in
    /// memory, and left nothing behind.
    fn on_credits(&self) -> Vec<bool> {
        let mut turns = Vec::new();
        for line in self.f.log().lines() {
            if let Some(argv) = line.strip_prefix("cli ") {
                assert!(argv.starts_with("-p --permission-mode auto --"), "{argv}");
                turns.push(false);
            } else if let Some(name) = line.strip_prefix("cred-env ") {
                assert!(
                    ["ANTHROPIC_PROFILE", "ANTHROPIC_CONFIG_DIR"].contains(&name),
                    "{name} reaches a turn"
                );
                *turns.last_mut().unwrap() = true;
            } else if let Some(seen) = line.strip_prefix("cred-dir ") {
                let (name, rest) = seen.split_once(' ').unwrap();
                let (dir, held) = rest.split_once(' ').unwrap();
                assert_eq!(name, "claude-b");
                assert!(
                    dir.starts_with(&format!("/dev/shm/boss-credits.{}.", self.seat)),
                    "{dir}"
                );
                assert!(
                    dir.split('.')
                        .nth(2)
                        .is_some_and(|p| p.parse::<u32>().is_ok()),
                    "{dir} does not say whose loop made it"
                );
                assert!(!std::path::Path::new(dir).exists(), "{dir} is left behind");
                assert_eq!(held, "700 ./configs/claude-b.json");
            }
        }
        turns
    }

    /// The billing record and outcome of each turn's end beat, its start
    /// beat held to the same billing.
    fn ends(&self) -> Vec<(serde_json::Value, String)> {
        let beats = self.f.heartbeats();
        beats
            .chunks(2)
            .map(|b| {
                let (start, end) = (&b[0]["factory_turn"], &b[1]["factory_turn"]);
                assert_eq!(
                    (&start["phase"], &end["phase"]),
                    (&"start".into(), &"end".into())
                );
                assert_eq!(start["billing"], end["billing"]);
                let outcome = end["outcome"].as_str().unwrap().to_string();
                (end["billing"].clone(), outcome)
            })
            .collect()
    }
}

/// The launch itself, which no seat reaches today: with every record, the
/// profile and a token in place, ONE command is given the account's own
/// profile. The turn after a changed declaration is the login's again,
/// under the same conversation, and nothing of the profile is left.
#[test]
fn a_credits_turn_names_its_own_profile_for_that_command_alone() {
    let a = Armed::new("launch", r#"sed -i 's/credits$/login/' "$FACTORY_SEATS""#);
    let out = a.run("ok ok", 2);
    assert_eq!(a.on_credits(), [true, false], "{}", a.f.log());
    let ends = a.ends();
    assert_eq!(
        ends[0],
        (
            serde_json::json!({"requested": "credits", "payer": "api-credits",
                "basis": "launch", "account": OWN_ACCOUNT}),
            "clean".to_string()
        ),
        "{out}"
    );
    assert_eq!(ends[1].0["payer"], "subscription-login");
    assert!(!a.f.root.join("home/.config/anthropic").exists());
}

/// A seat stopped during a credits turn leaves no directory either.
#[test]
fn a_seat_stopped_during_a_credits_turn_leaves_no_profile_behind() {
    let a = Armed::new("stopped", "");
    let (rc, out) = a.launch("term", 1);
    assert_eq!(rc, 143, "{out}");
    assert_eq!(a.on_credits(), [true]);
}

/// kill -9 runs no trap. The next loop to start removes what a dead one
/// left, before its first turn, under whatever name its seat had, and
/// nothing else: not the directory of a loop still running, not a name that
/// says no loop, and not a link. Other tests' loops clear /dev/shm too, so
/// which loop removed them is not asked.
#[test]
fn a_killed_loops_profile_is_removed_when_any_seat_starts() {
    use std::process::{Command, Stdio};
    let dead = {
        let mut gone = Command::new("true").spawn().unwrap();
        gone.wait().unwrap();
        gone.id()
    };
    // Named as the loop is, and alive until its input closes.
    let mut living = Command::new("bash")
        .args(["-c", "read -r _; :", "factory-loop.sh"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let gone = [
        format!("/dev/shm/boss-credits.claude-b-leftover.{dead}.left{dead}"),
        format!("/dev/shm/boss-credits.conductor.{dead}.left{dead}"),
    ];
    let kept = [
        format!(
            "/dev/shm/boss-credits.claude-b-leftover.{}.left{dead}",
            living.id()
        ),
        format!("/dev/shm/boss-credits.claude-b-leftover.x{dead}"),
    ];
    for dir in kept.iter().chain(&gone) {
        // Whole before it has its name: another loop may remove it at once.
        let made = dir.replacen("boss-credits", "boss-made", 1);
        create_dir(std::path::Path::new(&made));
        std::fs::write(format!("{made}/credentials"), "inert").unwrap();
        std::fs::rename(&made, dir).unwrap();
    }
    let link = format!("/dev/shm/boss-credits.claude-b-leftover.{dead}.link{dead}");
    std::os::unix::fs::symlink(&kept[0], &link).unwrap();

    let a = Armed::new("leftover", "");
    let out = a.run("ok", 1);

    let left = |dir: &str| std::path::Path::new(dir).join("credentials").exists();
    let gone_left: Vec<bool> = gone.iter().map(|d| left(d)).collect();
    let link_left = left(&link);
    let kept_left: Vec<bool> = kept.iter().map(|d| left(d)).collect();
    std::fs::remove_file(&link).ok();
    for dir in kept.iter().chain(&gone) {
        std::fs::remove_dir_all(dir).ok();
    }
    drop(living.stdin.take());
    living.wait().unwrap();

    assert_eq!(gone_left, [false, false], "{gone:?}: {out}");
    assert_eq!(kept_left, [true, true], "{kept:?}: {out}");
    assert!(link_left, "a link is not a loop's directory: {out}");
    // A loop that is gone is no error to report.
    assert!(!out.contains("/cmdline"), "{out}");
    assert_eq!(a.on_credits(), [true]);
}

/// Each thing the launch cannot be sure of is a turn on the login that
/// names it, with nothing about a profile in the turn's environment.
#[test]
fn every_doubt_about_the_credits_launch_is_a_login_turn() {
    type Edit = fn(&Armed);
    fn with(a: &Armed, at: &str, value: &str) {
        let mut p = a.profile();
        *p.pointer_mut(at).unwrap() = value.into();
        a.write_profile("claude-b", &p);
    }
    const PARTIAL: &str =
        "the profile of account:anthropic:claude-b is not a whole federation profile";
    let cases: [(&str, Edit, &str); 14] = [
        (
            "no-profile",
            |a| std::fs::remove_file(a.profiles.join("claude-b.json")).unwrap(),
            "account:anthropic:claude-b has no profile",
        ),
        (
            "unreadable-profile",
            |a| std::fs::write(a.profiles.join("claude-b.json"), "not json").unwrap(),
            PARTIAL,
        ),
        (
            "empty-profile",
            |a| std::fs::write(a.profiles.join("claude-b.json"), "").unwrap(),
            PARTIAL,
        ),
        (
            "no-workspace",
            |a| {
                let mut p = a.profile();
                p.as_object_mut().unwrap().remove("workspace_id");
                a.write_profile("claude-b", &p);
            },
            PARTIAL,
        ),
        (
            "stored-login",
            |a| with(a, "/authentication/type", "user_oauth"),
            PARTIAL,
        ),
        (
            "other-host",
            |a| with(a, "/base_url", "https://example.invalid"),
            PARTIAL,
        ),
        (
            "bad-organization",
            |a| with(a, "/organization_id", ""),
            PARTIAL,
        ),
        (
            "bad-rule",
            |a| with(a, "/authentication/federation_rule_id", ""),
            PARTIAL,
        ),
        (
            "bad-account",
            |a| with(a, "/authentication/service_account_id", ""),
            PARTIAL,
        ),
        (
            "relative-token",
            |a| with(a, "/authentication/identity_token/path", "token"),
            PARTIAL,
        ),
        (
            "no-token",
            |a| std::fs::remove_file(a.token()).unwrap(),
            "no token file at ",
        ),
        (
            "empty-token",
            |a| std::fs::write(a.token(), "").unwrap(),
            "no token file at ",
        ),
        (
            "not-in-memory",
            |a| {
                write_exec(
                    &a.f.stubs.join("stat"),
                    "#!/usr/bin/env bash\n[ \"$1\" != -f ] || { echo ext2/ext3; exit 0; }\nexec /usr/bin/stat \"$@\"\n",
                );
            },
            "no directory in memory can be made for the turn",
        ),
        (
            "the-default-profile",
            |a| {
                let rows = std::fs::read_to_string(&a.pools).unwrap();
                std::fs::write(
                    &a.pools,
                    rows.replace(OWN_ACCOUNT, "account:anthropic:default"),
                )
                .unwrap();
            },
            "account:anthropic:default has no profile",
        ),
    ];
    for (name, edit, why) in cases {
        let a = Armed::new(name, "");
        edit(&a);
        a.run("ok", 1);
        assert_eq!(a.on_credits(), [false], "{name}: {}", a.f.log());
        let billing = &a.ends()[0].0;
        assert_eq!(billing["payer"], "subscription-login", "{name}: {billing}");
        let reason = billing["reason"].as_str().unwrap_or_default();
        assert!(
            reason.starts_with(&format!(
                "no credits launch is activated for this seat: {why}"
            )),
            "{name}: {billing}"
        );
        assert!(a.f.notes().is_empty(), "{name}");
    }
}

/// A turn whose payer the record does not show is not launched on
/// credits: the start beat is refused, so the login takes the turn.
#[test]
fn a_credits_turn_whose_start_beat_is_refused_is_a_login_turn() {
    let a = Armed::new("unrecorded", "");
    let refusing = WORLD_API_STUB.replace(
        "  'PATCH /api/jobs/'*'/metadata')\n",
        "  'PATCH /api/jobs/'*'/metadata')\n    grep -q '\"phase\": \"start\"' \"$3\" && exit 1\n",
    );
    assert_ne!(refusing, WORLD_API_STUB);
    write_exec(&a.f.stubs.join("boss-api"), &refusing);
    a.run("ok", 1);
    assert_eq!(a.on_credits(), [false], "{}", a.f.log());
    let beats = a.f.heartbeats();
    assert_eq!(beats.len(), 1, "{beats:?}");
    let billing = &beats[0]["factory_turn"]["billing"];
    assert_eq!(billing["payer"], "subscription-login", "{billing}");
    assert_eq!(
        billing["reason"], "the start beat that names the payer was not written",
        "{billing}"
    );
}

/// A source ahead of the login is ahead of a profile too, so an armed
/// seat still holds, and makes no profile while it does.
#[test]
fn an_armed_seat_beside_another_sign_in_launches_nothing() {
    let a = Armed::new("ahead", "");
    let home = a.f.root.join("home/.claude");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("settings.json"), r#"{"apiKeyHelper":"x"}"#).unwrap();
    a.run("ok", 1);
    assert!(a.f.turns().is_empty(), "{:?}", a.f.turns());
    let billing = a.f.heartbeats()[0]["factory_turn"]["billing"].clone();
    assert_eq!(billing["payer"], serde_json::Value::Null, "{billing}");
    assert!(
        !billing["reason"].as_str().unwrap().contains(": "),
        "the launch is not tried at all: {billing}"
    );
}

/// The seat lost on 2026-12-18 and again on 2026-12-24: a refused credit
/// balance sends the next turn to the login after the ordinary pause,
/// with no note, no alarm and no rung, and the record says so on every
/// turn until the balance has been read again.
#[test]
fn a_low_credit_balance_returns_the_seat_to_its_login_and_is_no_failed_turn() {
    let a = Armed::new(
        "broke",
        r#"if [ "$n" = 2 ]; then
  sed -i 's/2026-11-29T17:20:00Z/2026-11-30T03:00:00Z/' "$STUB_POOLS"
fi"#,
    );
    let out = a.run("broke cap ok", 3);
    // The cap that follows is the FIRST failure of the ladder.
    assert_eq!(a.f.sleeps(), ["sleep 60", "sleep 120"], "{out}");
    assert_eq!(a.on_credits(), [true, false, true], "{}", a.f.log());
    let ends = a.ends();
    assert_eq!(ends[0].0["payer"], "api-credits");
    assert_eq!(ends[0].1, "credits-exhausted");
    assert_eq!(ends[1].0["payer"], "subscription-login");
    assert_eq!(
        ends[1].0["reason"],
        "a credits turn ended (credit balance too low) and the balance of \
         credits:anthropic:claude-b has not been read since"
    );
    assert_eq!(ends[2].0["payer"], "api-credits");
    let end = &a.f.heartbeats()[1];
    assert_eq!(end["factory_turn"]["reason"], "credit balance too low");
    assert!(end.get("last_active_at").is_none(), "{end}");
    let notes = a.f.notes();
    assert_eq!(notes.len(), 1, "only the cap is noted: {notes:?}");
    let alarms = a.f.lines("boss-api GET /api/workflows/factory-seat-alarm");
    assert_eq!(alarms.len(), 1, "only the cap is judged: {}", a.f.log());
}

/// Any other failure of a credits turn is a failed turn as before, and
/// the next one is still the login's.
#[test]
fn any_failed_credits_turn_is_followed_by_one_on_the_login() {
    let a = Armed::new("failed", "");
    let out = a.run("cap ok ok", 3);
    assert_eq!(a.f.sleeps(), ["sleep 120", "sleep 60"], "{out}");
    assert_eq!(a.on_credits(), [true, false, false], "{}", a.f.log());
    let ends = a.ends();
    assert_eq!(ends[0].1, "failed");
    for (billing, outcome) in &ends[1..] {
        assert_eq!(outcome, "clean");
        assert_eq!(
            billing["reason"],
            "a credits turn ended (model rate or capacity limit) and the balance of \
             credits:anthropic:claude-b has not been read since"
        );
    }
    assert_eq!(a.f.notes().len(), 1);
}

/// The same words from a turn on the login came from a sign-in this loop
/// did not see. That is trouble, and it takes the ladder.
#[test]
fn a_low_credit_balance_on_a_login_turn_is_still_a_failed_turn() {
    let a = Armed::new("broke-login", "");
    let on_login = std::fs::read_to_string(&a.seats)
        .unwrap()
        .replace(" credits\n", " login\n");
    std::fs::write(&a.seats, on_login).unwrap();
    a.run("broke ok", 2);
    assert_eq!(a.f.sleeps(), ["sleep 120"]);
    assert_eq!(a.on_credits(), [false, false]);
    assert_eq!(a.ends()[0].1, "failed");
    assert_eq!(a.f.notes().len(), 1);
}

/// NOT REACHABLE TODAY, by two locks that each hold alone. (1) Published
/// rows omit billing and the loop defaults to `login`. (2) No manifest gives a pod a token for the provider,
/// at the shipped profile's path or anywhere, so a seat that asks for
/// credits is still the login's (NOT_ACTIVATED, above). The car that
/// activates credits changes this test, and that is its review.
#[test]
fn a_published_seat_defaults_to_login() {
    let fixture = include_str!("fixtures/factory-seat-table.txt");
    let published = fixture.replace(" - login\n", " -\n");
    let rows: Vec<&str> = published
        .lines()
        .filter(|l| !l.starts_with('#') && l.split_whitespace().nth(1) == Some("claude"))
        .collect();
    assert_eq!(rows.len(), 2, "{rows:?}");
    for row in rows {
        assert_eq!(row.split_whitespace().nth(7), None, "{row}");
    }
    let mut a = Armed::new("default-login-seat", "");
    a.seat = "claude-b-factory".into();
    std::fs::write(&a.seats, published).unwrap();
    a.run("ok", 1);
    assert_eq!(a.on_credits(), [false], "{}", a.f.log());

    let dir = repo_root().join("infra/dev/anthropic-profiles");
    let names: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    // agent-claude's credits stay paused until they are read after
    // 2027-01-18, so its account has no profile to launch with.
    assert_eq!(names, ["claude-b.json"]);
    let profile: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join(&names[0])).unwrap()).unwrap();
    let path = profile["authentication"]["identity_token"]["path"].as_str();
    assert_eq!(path, Some("/var/run/secrets/anthropic.com/token"));
    let manifests = repo_root().join("infra/cluster/manifests");
    let mut read = 0;
    for entry in std::fs::read_dir(manifests).unwrap() {
        let file = entry.unwrap().path();
        if file.extension().is_none_or(|e| e != "yaml") {
            continue;
        }
        read += 1;
        let text = std::fs::read_to_string(&file).unwrap();
        for grant in [
            "secrets/anthropic.com",
            "audience: https://api.anthropic.com",
        ] {
            assert!(!text.contains(grant), "{} holds {grant}", file.display());
        }
    }
    assert!(read > 10, "the manifests were read: {read}");
}

#[test]
fn claudes_weekly_limit_records_its_reset_and_keeps_trying_on_the_ladder() {
    let f = Fixture::claude("claude-weekly-reset");
    write_exec(&f.stubs.join("date"), LIMIT_DATE_STUB);
    let (rc, out) = f.run_claude_seat("claude-b-factory", "claude-b@algedonic.dev", "weekly ok", 2);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(f.sleeps(), ["sleep 120"], "{}", f.log());
    let notes = f.notes();
    assert_eq!(notes.len(), 1, "{notes:?}");
    let note = notes[0].as_object().unwrap().values().next().unwrap();
    assert_eq!(note["reason"], "model rate or capacity limit", "{note}");
    assert_eq!(note["resets_at"], "2026-11-30T06:00:00Z", "{note}");
    assert_eq!(note["backoff_seconds"], 120, "{note}");
}

/// The line Claude B's CLI printed on every turn from 2026-12-04T08:35Z,
/// verbatim (backlog 2d79f0f3). It names a DATE, and the loop read only
/// the dateless "resets 6am (UTC)", so the restart notes carried no
/// reset at all. Read, it is recorded on the note and on the failed
/// turn's end beat, and the seat keeps trying on the ladder: David reset
/// that limit at about 15:00Z, 63 h before Dec 7 06:00Z.
#[test]
fn claudes_dated_weekly_limit_line_is_read_and_the_seat_keeps_trying() {
    const TODAY: &str = "You've hit your weekly limit · resets Dec 7, 6am (UTC)";
    let f = Fixture::claude("claude-dated-weekly-reset");
    write_exec(
        &f.stubs.join("date"),
        &LIMIT_DATE_STUB.replace("2026-11-30T02:20:00Z", "2026-12-04T08:35:05Z"),
    );
    write_exec(
        &f.stubs.join("claude"),
        &CLAUDE_STUB.replace("You've hit your weekly limit · resets 6am (UTC)", TODAY),
    );
    let (rc, out) = f.run_claude_seat(
        "claude-b-factory",
        "claude-b@algedonic.dev",
        "weekly weekly ok",
        3,
    );
    assert_eq!(rc, 0, "{out}");
    let loop_log = std::fs::read_to_string(f.loop_log()).expect("the loop's log");
    assert!(
        loop_log.contains(TODAY),
        "the stub printed today's line: {loop_log}"
    );
    assert_eq!(f.sleeps(), ["sleep 120", "sleep 300"], "{}", f.log());
    let notes = f.notes();
    assert_eq!(notes.len(), 2, "{notes:?}");
    for (note, wait) in notes.iter().zip([120, 300]) {
        let note = note.as_object().unwrap().values().next().unwrap();
        assert_eq!(note["reason"], "model rate or capacity limit", "{note}");
        assert_eq!(note["resets_at"], "2026-12-07T06:00:00Z", "{note}");
        assert_eq!(note["backoff_seconds"], wait, "{note}");
    }
    let ends: Vec<_> = f
        .heartbeats()
        .into_iter()
        .filter(|b| b["factory_turn"]["phase"] == "end")
        .collect();
    assert_eq!(ends.len(), 3, "{ends:?}");
    for failed in &ends[..2] {
        assert!(failed.get("last_active_at").is_none(), "{failed}");
        assert_eq!(failed["factory_turn"]["outcome"], "failed", "{failed}");
        assert_eq!(
            failed["factory_turn"]["resets_at"], "2026-12-07T06:00:00Z",
            "{failed}"
        );
    }
    assert!(ends[2]["last_active_at"].as_str().is_some(), "{}", ends[2]);
    assert_eq!(ends[2]["factory_turn"]["outcome"], "clean", "{}", ends[2]);
}

/// Review 869da83a B1 on car 3c1420ad (2026-12-04): the test above reads
/// the dated line through the loop's compiled grep fallback, because its
/// `boss` stub has no `rule classify-seat-limit`. On claude-b-factory
/// `boss` answers, and the loop then reads a reset ONLY out of the
/// reader's `reset_hints`; seat-limit-wordings v1 handed it none for
/// this line, so nothing carried the reset. Here the reader stub answers
/// what the reader answers, its hint computed by the reader's own
/// compiled rule (the authored baseline the registry seeds live).
#[test]
fn the_readers_dated_reset_reaches_the_note_and_the_failed_end_beat() {
    use boss_jobs::operating_rules::{compiled_seat_limit_wordings, resolve_seat_limit_wordings};
    use boss_jobs::rule_lineage::RuntimeRuleReadError;
    const TODAY: &str = "You've hit your weekly limit · resets Dec 7, 6am (UTC)";
    let compiled = compiled_seat_limit_wordings();
    let rule = resolve_seat_limit_wordings(Err(RuntimeRuleReadError::Unavailable), None, &compiled)
        .expect("the compiled default resolves");
    let hints: Vec<&str> = rule.value.claude.reset_hint(TODAY).into_iter().collect();
    let live = format!("{} v{} (live)", compiled.name, compiled.version);
    let decision = serde_json::json!({
        "rule": live, "limit": true, "reset_hints": hints, "cache": null,
    });
    // A clean turn (exit 0, no limit line) is no limit to the reader.
    let clean = serde_json::json!({
        "rule": live, "limit": false, "reset_hints": [], "cache": null,
    });
    let f = Fixture::claude("claude-dated-reset-through-the-reader");
    write_exec(
        &f.stubs.join("date"),
        &LIMIT_DATE_STUB.replace("2026-11-30T02:20:00Z", "2026-12-04T08:35:05Z"),
    );
    write_exec(
        &f.stubs.join("claude"),
        &CLAUDE_STUB.replace("You've hit your weekly limit · resets 6am (UTC)", TODAY),
    );
    let reader = WORLD_BOSS_STUB.replace(
        "  echo \"error: unrecognized subcommand 'classify-seat-limit'\" >&2\n  exit 2",
        &format!(
            "  cat >/dev/null\n  if [ \"$4\" != 0 ] && grep -qF 'resets Dec 7' \"$5\"; then\n    echo '{decision}'\n  else\n    echo '{clean}'\n  fi\n  exit 0"
        ),
    );
    assert_ne!(
        reader, WORLD_BOSS_STUB,
        "the stub's reader arm was replaced"
    );
    write_exec(&f.stubs.join("boss"), &reader);
    let (rc, out) = f.run_claude_seat("claude-b-factory", "claude-b@algedonic.dev", "weekly ok", 2);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(f.sleeps(), ["sleep 120"], "{}", f.log());
    let notes = f.notes();
    assert_eq!(notes.len(), 1, "{notes:?}");
    let note = notes[0].as_object().unwrap().values().next().unwrap();
    assert_eq!(note["limit_rule"], live, "the reader decided: {note}");
    assert_eq!(note["reason"], "model rate or capacity limit", "{note}");
    assert_eq!(note["resets_at"], "2026-12-07T06:00:00Z", "{note}");
    let failed = f
        .heartbeats()
        .into_iter()
        .find(|b| b["factory_turn"]["phase"] == "end")
        .expect("the failed turn's end beat");
    assert!(failed.get("last_active_at").is_none(), "{failed}");
    assert_eq!(
        failed["factory_turn"]["resets_at"], "2026-12-07T06:00:00Z",
        "{failed}"
    );
    let loop_log = std::fs::read_to_string(f.loop_log()).expect("the loop's log");
    assert!(
        loop_log.contains("limit resets at 2026-12-07T06:00:00Z"),
        "the relaunch line names the reset: {loop_log}"
    );
}

/// The dated reset form's edges: the year is the next such date at or
/// after now, a date just passed or not on the calendar reads no reset
/// (the ladder decides), and the seven-day bound still holds.
#[test]
fn a_dated_reset_infers_its_year_and_refuses_a_passed_or_impossible_date() {
    for (now, reset_words, wait, reset) in [
        (
            "2026-12-07T05:59:59Z",
            "Dec 7, 6am",
            1,
            Some("2026-12-07T06:00:00Z"),
        ),
        (
            "2026-12-31T10:00:00Z",
            "Jan 2, 6am",
            120,
            Some("2027-01-02T06:00:00Z"),
        ),
        (
            "2026-12-04T08:35:05Z",
            "December 7, 6:30pm",
            120,
            Some("2026-12-07T18:30:00Z"),
        ),
        ("2026-12-07T06:00:05Z", "Dec 7, 6am", 120, None),
        ("2026-02-27T10:00:00Z", "Feb 30, 6am", 120, None),
        ("2026-12-04T08:35:05Z", "Dex 7, 6am", 120, None),
        ("2026-11-20T08:00:00Z", "Dec 7, 6am", 120, None),
    ] {
        let f = Fixture::claude("claude-dated-reset-edges");
        write_exec(
            &f.stubs.join("date"),
            &LIMIT_DATE_STUB.replace("2026-11-30T02:20:00Z", now),
        );
        write_exec(
            &f.stubs.join("claude"),
            &CLAUDE_STUB.replace("resets 6am", &format!("resets {reset_words}")),
        );
        let (rc, out) =
            f.run_claude_seat("claude-b-factory", "claude-b@algedonic.dev", "weekly ok", 2);
        assert_eq!(rc, 0, "{now} {reset_words}: {out}");
        assert_eq!(
            f.sleeps(),
            [format!("sleep {wait}")],
            "{now} {reset_words}: {}",
            f.log()
        );
        let notes = f.notes();
        assert_eq!(notes.len(), 1, "{notes:?}");
        let note = notes[0].as_object().unwrap().values().next().unwrap();
        assert_eq!(note["reason"], "model rate or capacity limit", "{note}");
        assert_eq!(
            note.get("resets_at").and_then(|value| value.as_str()),
            reset,
            "{now} {reset_words}: {note}"
        );
    }
}

#[test]
fn claudes_just_passed_clock_reset_uses_the_retry_ladder() {
    for (now, clock, wait, reset) in [
        ("06:00:05", "6am", 120, None),
        ("06:00:00", "6am", 120, None),
        ("06:30:00", "6am", 120, None),
        ("00:00:05", "11:59pm", 120, None),
        ("05:59:59", "6am", 1, Some("2026-11-30T06:00:00Z")),
        ("06:30:01", "6am", 120, Some("2026-12-01T06:00:00Z")),
    ] {
        let f = Fixture::claude("claude-clock-reset-boundary");
        write_exec(
            &f.stubs.join("date"),
            &LIMIT_DATE_STUB.replace("02:20:00", now),
        );
        if clock != "6am" {
            write_exec(
                &f.stubs.join("claude"),
                &CLAUDE_STUB.replace("resets 6am", &format!("resets {clock}")),
            );
        }
        let (rc, out) =
            f.run_claude_seat("claude-b-factory", "claude-b@algedonic.dev", "weekly ok", 2);
        assert_eq!(rc, 0, "{now} {clock}: {out}");
        assert_eq!(
            f.sleeps(),
            [format!("sleep {wait}")],
            "{now} {clock}: {}",
            f.log()
        );
        let notes = f.notes();
        assert_eq!(notes.len(), 1, "{notes:?}");
        let note = notes[0].as_object().unwrap().values().next().unwrap();
        assert_eq!(note["reason"], "model rate or capacity limit", "{note}");
        assert_eq!(note["backoff_seconds"], wait, "{note}");
        assert_eq!(
            note.get("resets_at").and_then(|value| value.as_str()),
            reset,
            "{note}"
        );
    }
}

/// A claude seat's id that the CLI says it has no conversation for is
/// dropped after two such turns, and the next turn names a new one. The
/// dropped conversation's work-session is ENDED by the loop as it drops
/// the id, and the new conversation gets its own.
#[test]
fn a_claude_seat_drops_an_id_its_cli_has_no_conversation_for() {
    let f = Fixture::claude("claude-seat-noconv");
    let (rc, out) = f.run_claude_seat(
        "conductor",
        "claude@algedonic.dev",
        "cap noconv noconv ok",
        4,
    );
    assert_eq!(rc, 0, "{out}");
    let turns = f.turns();
    assert_eq!(turns.len(), 4, "{}", f.log());
    let fresh = "cli -p --permission-mode auto --session-id ";
    assert!(turns[0].starts_with(fresh), "{turns:?}");
    let first = &turns[0][fresh.len()..];
    assert!(
        turns[1].ends_with(&format!("--resume {first}")),
        "{turns:?}"
    );
    assert!(
        turns[2].ends_with(&format!("--resume {first}")),
        "{turns:?}"
    );
    assert!(
        turns[3].starts_with(fresh) && !turns[3].ends_with(first),
        "after two turns failed on the id, a new conversation: {turns:?}"
    );
    let filed = f.filed();
    assert_eq!(
        filed.len(),
        2,
        "one work-session per conversation:\n{}",
        f.log()
    );
    assert_eq!(
        f.closed(),
        [filed[0].clone(), filed[1].clone()],
        "the dropped conversation's packet ends at the drop, the new one when the loop stops:\n{}",
        f.log()
    );
    let beats = f.beats_landed();
    assert!(
        beats
            .iter()
            .all(|(id, st, _, t)| st == "open" && *id == filed[usize::from(*t == 4)]),
        "turns 1-3 beat on the first conversation's packet and turn 4 on the second's, each open:\n{beats:?}"
    );
}

/// A seat stopped by a signal — a pod roll's SIGTERM, a kill-session —
/// ends its work-session on the way out, so the record never shows a
/// stopped seat as an open session for the six hours the silent-session
/// clock would take.
#[test]
fn a_stopped_claude_seat_ends_its_work_session() {
    let f = Fixture::claude("claude-seat-term");
    let (rc, out) = f.run_claude_seat(
        "claude-b-factory",
        "claude-b@algedonic.dev",
        "ok term ok",
        3,
    );
    assert_eq!(rc, 143, "a TERM ends the loop as TERM would: {out}");
    assert_eq!(f.turns().len(), 2, "no turn after the signal: {}", f.log());
    let filed = f.filed();
    assert_eq!(filed.len(), 1, "{}", f.log());
    assert_eq!(f.closed(), filed, "{}", f.log());
    assert!(
        std::fs::read_to_string(f.loop_log())
            .unwrap_or_default()
            .contains("stopped by SIGTERM"),
        "{}",
        f.log()
    );
}

impl Fixture {
    /// Throw `seat`'s off switch, holding `body`, from inside the `nth`
    /// call of the stub `name`; the stub then does its own work.
    fn switch_off_during(&self, name: &str, nth: usize, seat: &str, body: &str) {
        let real = self.stubs.join(format!("{name}-real"));
        std::fs::rename(self.stubs.join(name), &real).expect("move the stub");
        let off = self.root.join("home/.config/boss/seat-off");
        create_dir(&off);
        write_exec(
            &self.stubs.join(name),
            &format!(
                "#!/usr/bin/env bash\necho x >> {calls}\n\
                 [ \"$(wc -l < {calls})\" -ne {nth} ] || printf '%s' '{body}' > {off}/{seat}\n\
                 . {real}\n",
                calls = self.root.join(format!("{name}-calls")).display(),
                off = off.display(),
                real = real.display(),
            ),
        );
    }

    /// The last beat's phase and turn.
    fn last_beat(&self) -> (String, u64) {
        let beat = self.heartbeats().pop().expect("a beat");
        let turn = &beat["factory_turn"];
        assert_eq!(turn["reads_switch"], true, "{beat}");
        (
            turn["phase"].as_str().unwrap_or_default().to_string(),
            turn["turn"].as_u64().unwrap_or_default(),
        )
    }
}

/// A SEAT STOPS AT A TURN BOUNDARY, ON A SWITCH ITS LOOP READS (design
/// d7d6420a D2, backlog 318bd6d1). Thrown in the middle of turn 2, the
/// switch lets turn 2 end and its wait run, and no third turn starts. A
/// switch with no author in it, as one made by hand, stops a seat too.
#[test]
fn a_seat_switched_off_during_a_turn_ends_after_that_turn() {
    for (body, said) in [
        (
            r#"{"by":"agent-claude-b","why":"David asked: login work"}"#,
            "switched off by agent-claude-b: David asked: login work;",
        ),
        ("", "switched off by an unnamed hand;"),
    ] {
        let f = Fixture::new("switch-in-a-turn");
        f.switch_off_during("codex", 2, "codex-factory", body);
        let (rc, out) = f.run("ok ok ok ok", 4, &[]);
        assert_eq!(rc, 0, "a stop asked for is no failure: {out}");
        assert_eq!(f.turns().len(), 2, "{}", f.log());
        assert_eq!(f.sleeps().len(), 2, "the wait stays whole: {}", f.log());
        assert_eq!(f.last_beat(), ("stopped".to_string(), 2), "{}", f.log());
        assert!(out.contains(said), "{out}");
    }
}

/// The same for a claude seat, whose work-session is the loop's to end;
/// here the switch is thrown while the seat waits between two turns.
/// Another seat's switch is not this seat's.
#[test]
fn a_claude_seat_switched_off_during_a_wait_ends_its_work_session() {
    for (seat, turns) in [("claude-b-factory", 1), ("codex-factory", 3)] {
        let f = Fixture::claude("switch-in-a-wait");
        f.switch_off_during("fake-sleep", 1, seat, "{}");
        let (rc, out) =
            f.run_claude_seat("claude-b-factory", "claude-b@algedonic.dev", "ok ok ok", 3);
        assert_eq!(rc, 0, "{out}");
        assert_eq!(f.turns().len(), turns, "{seat}: {}", f.log());
        let filed = f.filed();
        assert_eq!(filed.len(), 1, "{}", f.log());
        assert_eq!(f.closed(), filed, "{}", f.log());
        let stopped = f.last_beat().0 == "stopped";
        assert_eq!(stopped, seat == "claude-b-factory", "{}", f.log());
    }
}

/// A pull seat that is off takes no work on its way out: the switch is
/// read before the station is asked.
#[test]
fn a_seat_that_is_off_pulls_nothing() {
    let f = Fixture::puller("switch-before-a-pull", "next");
    let off = f.root.join("home/.config/boss/seat-off");
    create_dir(&off);
    std::fs::write(off.join("puller"), "").expect("throw the switch");
    let (rc, out) = f.pull("empty", 1, &[]);
    assert_eq!(rc, 0, "{out}");
    assert!(f.pulls().is_empty(), "{}", f.log());
    assert_eq!(f.last_beat(), ("stopped".to_string(), 0), "{}", f.log());
}

/// A seat the list does not hold is refused before anything runs.
#[test]
fn an_unknown_seat_is_refused() {
    let f = Fixture::new("no-seat");
    let (rc, out) = f.run_seat(&["nobody"], "ok", 1, &[]);
    assert_eq!(rc, 64, "{out}");
    assert!(out.contains("no seat 'nobody'"), "{out}");
    assert!(f.turns().is_empty(), "{}", f.log());
}

#[test]
fn an_unbound_pod_template_refuses_before_reading_the_publication() {
    let f = Fixture::new("unbound-published-template");
    write_exec(
        &f.stubs.join("boss"),
        r#"#!/usr/bin/env bash
echo "unexpected seat read" >> "$STUB_LOG"
echo 'no-seat-chosen codex sample-agent infra/dev/factory-drain.md 60 - -'
"#,
    );
    let (rc, out) = f.run_seat(&["no-seat-chosen"], "ok", 1, &[("FACTORY_SEATS", "")]);
    assert_eq!(rc, 64, "{out}");
    assert!(
        out.contains("no seat was bound to the pod template"),
        "{out}"
    );
    assert!(!f.log().contains("unexpected seat read"), "{}", f.log());
    assert!(f.turns().is_empty(), "{}", f.log());
}

#[test]
fn the_loop_waits_for_the_published_rev_and_checks_its_launch_revision() {
    let f = Fixture::new("published-revision");
    write_exec(
        &f.stubs.join("boss"),
        r#"#!/usr/bin/env bash
if [ "$*" != "factory seats" ]; then exit 1; fi
echo "read factory seats" >> "$STUB_LOG"
if [ ! -e "$STUB_LOG.unread" ]; then
  echo unread > "$STUB_LOG.unread"
  echo 'sample codex other-agent infra/dev/factory-drain.md 60 - -'
  exit 1
fi
echo '# Factory seat revision 2'
echo 'sample codex sample-agent infra/dev/factory-drain.md 60 - -'
"#,
    );
    let (rc, out) = f.run(
        "ok",
        1,
        &[
            ("FACTORY_SEATS", ""),
            ("BOSS_ACTOR", "sample-agent"),
            ("BOSS_FACTORY_LAUNCH", "sample|# Factory seat revision 1"),
        ],
    );
    assert_eq!(rc, 64, "{out}");
    assert!(out.contains("factory seats: read failed"), "{out}");
    assert!(out.contains("changed after the launch check"), "{out}");
    assert_eq!(f.lines("read factory seats").len(), 2);
    assert!(f.turns().is_empty(), "{}", f.log());
    let log = std::fs::read_to_string(f.loop_log()).unwrap_or_default();
    assert!(log.contains("changed after the launch check"), "{log}");

    let (rc, out) = f.run(
        "ok",
        1,
        &[("FACTORY_SEATS", ""), ("BOSS_ACTOR", "other-agent")],
    );
    assert_eq!(rc, 64, "{out}");
    let log = std::fs::read_to_string(f.loop_log()).unwrap_or_default();
    assert!(log.contains("differs from the launching session"), "{log}");
    assert!(f.turns().is_empty(), "{}", f.log());
}

// ---------------------------------------------------------------------
// A PULL SEAT (backlog 35f828cf, David's morning plan item 2,
// 2026-11-17): a seat whose row says `next` in its `pull` column takes
// its work through `boss dispatch --next` when its one slot is free,
// instead of waiting for a nomination or a pane nudge.
//
// THE SLOT IS READ OFF THE RECORD (review 0d65ef4c B1, 2026-11-20). The
// first build kept the slot as a run id in a file beside the log, and
// every way of losing that file — a failed write (C), a brief whose run
// line was worded otherwise (B), a restart under another log or after a
// kill (F) — pulled a second step while the first run's building was
// still open. These fakes keep the record the way the jobs API does: the
// station pull opens a run, the agent-run listing shows it until its
// building step ends, and the loop is judged on what it pulls.
// ---------------------------------------------------------------------

/// The run the fake station pull hands out, and lists as open.
const PULLED_RUN: &str = "0199bbbb-cccc-4ddd-8eee-ffff00001111";

/// One open agent-run as `GET /api/jobs?kind=agent-run&status=open`
/// lists it (slim steps): the login it signs as in `metadata.agent`, and
/// its `building` step's status and holder. The real verb places
/// `building` on the REGISTERED id (dispatch.rs nominate_building) while
/// the run's `agent` is the login, so the two differ, as they do here.
fn run_row(id: &str, building: &str, agent: &str, holder: Option<&str>) -> String {
    serde_json::json!({
        "id": id, "kind": "agent-run", "status": "open",
        "metadata": {"agent": agent},
        "steps": [
            {"spec_slug": "claimed", "status": "completed", "assignee_id": null},
            {"spec_slug": "building", "status": building, "assignee_id": holder},
        ],
    })
    .to_string()
}

fn gate_owned_run_row(id: &str) -> String {
    let mut gate: serde_json::Value = serde_json::from_str(&run_row(
        id,
        "completed",
        "codex@algedonic.dev",
        Some("agent-codex"),
    ))
    .expect("a run row is JSON");
    gate["metadata"]["report"] = "worker retired and handed to gate".into();
    gate["steps"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({"spec_slug": "verdict", "status": "ready"}));
    gate.to_string()
}

/// A codex CLI that keeps each turn's stdin, so a test can read which
/// prompt the turn was handed: `$STUB_STDIN.<turn>`. The turn numbered
/// STUB_END_ON_TURN ends the pulled run's building step, as an executor
/// handing its step to the gate does.
const PULL_CLI_STUB: &str = r#"#!/usr/bin/env bash
n=$(( $(cat "$STUB_COUNT" 2>/dev/null || echo 0) + 1 ))
echo "$n" > "$STUB_COUNT"
echo "cli $*" >> "$STUB_LOG"
cat > "$STUB_STDIN.$n"
if [ "$n" = "${STUB_END_ON_TURN:-}" ]; then
  sed -i 's/"building","status":"active"/"building","status":"completed"/' "$STUB_RUNS"
fi
echo "session id: $STUB_SESSION_ID"
echo "turn done"
"#;

#[test]
fn coordinator_codex_adapter_keeps_prompt_bytes_and_native_resume_identity() {
    let f = Fixture::new("coordinator-codex-adapter");
    write_exec(&f.stubs.join("codex"), PULL_CLI_STUB);
    let prompt = std::fs::read_to_string(repo_root().join("infra/dev/drain.md")).unwrap();
    std::fs::write(f.root.join("prompt.md"), &prompt).unwrap();
    let rows = f.root.join("seats.tsv");
    std::fs::write(
        &rows,
        "conductor codex agent-codex infra/dev/drain.md 600 codex -\n",
    )
    .unwrap();
    let stdin = f.root.join("stdin");
    let (rc, out) = f.run_seat(
        &["conductor"],
        "ok ok",
        2,
        &[
            ("FACTORY_SEATS", rows.to_str().unwrap()),
            ("STUB_STDIN", stdin.to_str().unwrap()),
        ],
    );
    assert_eq!(rc, 0, "{out}");
    assert_eq!(
        f.turns(),
        [
            "cli exec -".to_string(),
            format!("cli exec resume {SESSION_ID} -")
        ]
    );
    for n in 1..=2 {
        assert_eq!(
            std::fs::read_to_string(f.root.join(format!("stdin.{n}"))).unwrap(),
            prompt
        );
    }
    assert_eq!(f.sleeps(), ["sleep 600"]);
    assert_eq!(f.heartbeats().len(), 4);
    assert!(
        f.heartbeats()
            .iter()
            .all(|b| b["factory_turn"]["by"] == "agent-codex factory-loop")
    );
}

#[test]
fn coordinator_prompt_uses_registered_execution_and_measured_wake_capability() {
    let raw = std::fs::read_to_string(repo_root().join("infra/dev/drain.md")).unwrap();
    let p = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    for needle in [
        "infra/platform/documents/coordinator-rules.md",
        "registered run",
        "supported native adapter",
        "all resource constraints",
        "next release event",
        "active-turn polling",
        "no unattended wake",
        "source preparation",
    ] {
        assert!(
            p.contains(needle),
            "coordinator instruction missing {needle}"
        );
    }
    assert!(!p.contains("launch the builder with the Agent tool"));
    assert!(!p.contains("Run this drain under `/loop`"));
}

#[test]
fn coordinator_capacity_retry_waits_for_a_changed_constraint() {
    let raw = std::fs::read_to_string(repo_root().join("infra/dev/drain.md")).unwrap();
    let capacity = raw
        .split_once("A full pool is not that kind of refusal.")
        .unwrap()
        .1
        .split("## 8.")
        .next()
        .unwrap();
    let p = capacity.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        !p.contains("dispatch the queued step again on the next wake"),
        "{p}"
    );
    assert!(p.contains("retry only after the record shows"), "{p}");
    assert!(p.contains("next release event"), "{p}");
}

/// A REFUSED DISPATCH STANDS IN NO LINE, AND `--wait` IS HOW TO WAIT
/// (design 3425caf6, item d5df7700). Until this car the three documents a
/// seat reads told it to dispatch "the queued step" again, or that a
/// capacity refusal keeps its owner: true of a claim made directly, false
/// of a dispatch, whose run is ended. 518 of 518 refusals measured
/// 2026-11-30 named a place nobody held, and 483 of them came from one
/// actor re-dispatching about once a minute, which is the shell loop
/// `--wait` replaces.
#[test]
fn a_refused_dispatch_stands_in_no_line_and_every_seat_document_names_the_wait() {
    for (doc, stale) in [
        (
            "infra/dev/factory-drain.md",
            "claim or dispatch the queued step again",
        ),
        (
            "infra/dev/drain.md",
            "Keep the full bounded refusal and its queued owner on the packet",
        ),
        (
            "infra/platform/documents/coordinator-rules.md",
            "A queued capacity refusal retains its owner",
        ),
    ] {
        let raw = std::fs::read_to_string(repo_root().join(doc)).expect(doc);
        let p = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        for needle in [
            "holds no claim, no run and no place",
            "`boss dispatch --wait`",
            "at most 20 minutes",
            "Never loop a dispatch in a shell",
        ] {
            assert!(p.contains(needle), "{doc} must say `{needle}`");
        }
        assert!(!p.contains(stale), "{doc} still says `{stale}`");
    }
}

/// `boss dispatch --next`, one answer per word of STUB_PULLS, counted
/// across processes in a file, its streams split as the real verb's
/// are — the brief alone on stdout, every status line on stderr:
///   brief    — a claimed step: its run opened on the record, and the
///              brief, naming it in THE RUN's own sentence;
///   reworded — the same, but the brief words its run line otherwise
///              (review 0d65ef4c scenario B);
///   empty    — no admissible work: exit 0, nothing on stdout;
///   full     — the pulled run's pool was full, its run ended and its
///              step handed back: one line on stderr, exit 75 (design
///              3425caf6 D4);
///   kept     — the same for the slot its host keeps for another
///              profile (backlog e88ca65c): exit 75 too;
///   refused  — the door's refusal: one line on stderr, exit 1.
/// It signs as the real verb does (identity.rs): `BOSS_ACTOR`, else the
/// actor file, each trimmed and blank meaning nothing — and with neither
/// it refuses the write. The run it opens is signed by that login and its
/// building placed on the registered id the login belongs to (review
/// f8cbaa0e scenario M: a loop started by hand signs as the actor file).
const BOSS_STUB: &str = r#"#!/usr/bin/env bash
if [ "$1 $2" = 'rule classify-seat-limit' ]; then
  echo "error: unrecognized subcommand 'classify-seat-limit'" >&2
  exit 2
fi
echo "boss $*" >> "$STUB_LOG"
who=$(printf '%s' "${BOSS_ACTOR:-}" | tr -d '[:space:]')
[ -n "$who" ] || who=$(tr -d '[:space:]' < "$HOME/.config/boss/actor" 2>/dev/null)
if [ -z "$who" ]; then
  echo "Error: refusing to sign POST /api/stations/pull: nothing names the actor running this command" >&2
  exit 1
fi
echo "signed $who" >> "$STUB_LOG"
n=$(( $(cat "$STUB_PULL_COUNT" 2>/dev/null || echo 0) + 1 ))
echo "$n" > "$STUB_PULL_COUNT"
read -r -a pulls <<< "$STUB_PULLS"
what=${pulls[$((n - 1))]:-empty}
echo "boss station pull: $who at engineering, request r-$n" >&2
# STUB_BREAK_PROMPT=1: the turn prompt's place stops being writable
# after the loop checked it and before it writes the brief there.
if [ "${STUB_BREAK_PROMPT:-}" = 1 ]; then
  rm -f "$HOME/factory-loop.log.prompt"
  mkdir -p "$HOME/factory-loop.log.prompt"
fi
case $what in
  brief | reworded)
    jq -nc --arg id "$STUB_RUN" --arg who "$who" --arg holder "agent-${who%%@*}" \
      '{id: $id, kind: "agent-run", status: "open", metadata: {agent: $who},
        steps: [{spec_slug: "claimed", status: "completed", assignee_id: null},
                {spec_slug: "building", status: "active", assignee_id: $holder}]}' >> "$STUB_RUNS" ;;
esac
case $what in
  brief) printf '== THE PACKET ==\nbuild the pulled thing\n\n== THE RUN ==\n\nYour run is agent-run %s (profile `builder`, requested model opus-5-5).\n' "$STUB_RUN" ;;
  reworded) printf '== THE PACKET ==\nbuild the pulled thing\n\n== THE RUN ==\n\nThis brief opened agent-run %s for you.\n' "$STUB_RUN" ;;
  empty) ;;
  full) echo "boss dispatch --next: pool host:w-1 is exhausted at engineering; its run was ended and its step handed back, so nothing is held" >&2; exit 75 ;;
  kept) echo "boss dispatch --next: pool host:w-1 has room but keeps it for another profile at engineering; its run was ended and its step handed back, so nothing is held" >&2; exit 75 ;;
  refused) echo "Error: boss dispatch --next: station selection refused: the native owner is unavailable" >&2; exit 1 ;;
esac
"#;

/// The door: the agents registry, the agent-runs, the work-session read
/// and the PATCHes. A listing with `status=open` is every line of
/// STUB_RUNS (one open run each); one with a `metadata=` filter and no
/// status is the control (review f8cbaa0e B3), every run of any status
/// — STUB_HISTORY's closed ones, then STUB_RUNS — signed by that
/// metadata's `agent`, newest first, cut to its `limit`.
///   STUB_AGENTS_DOWN=1 — the registry read fails;
///   STUB_RUNS_DOWN=1   — the run listing is refused (a 403);
///   STUB_RUNS_CUT=1    — the listing says one more run than it holds;
///   STUB_RUNS_BLANK=1  — the open listing answers with no JSON body;
///   STUB_BLIND=1       — every agent-run read answers 200 with nothing
///                        in it, as a denied read scope or a wrong or
///                        dark instance answers (jobs.rs list_jobs);
///   STUB_HIDE_NEW=1    — every read leaves out the run the pull opens.
const PULL_API_STUB: &str = r#"#!/usr/bin/env bash
echo "boss-api $1 $2" >> "$STUB_LOG"
case "$1 $2" in
  "GET /api/agents")
    [ "${STUB_AGENTS_DOWN:-}" = 1 ] && { echo "curl: (7) Failed to connect" >&2; exit 7; }
    printf '{"data":[{"id":"agent-codex","aliases":["codex@algedonic.dev"]},{"id":"agent-claude","aliases":["claude@algedonic.dev"]}]}\n'
    echo "HTTP:200" >&2 ;;
  "GET /api/jobs?kind=agent-run"*)
    [ "${STUB_RUNS_DOWN:-}" = 1 ] && { echo "HTTP:403" >&2; exit 1; }
    if [ "${STUB_BLIND:-}" = 1 ]; then
      printf '{"data":[],"total":0}\n'
      echo "HTTP:200" >&2
      exit 0
    fi
    hide=''
    [ "${STUB_HIDE_NEW:-}" = 1 ] && hide=$STUB_RUN
    case $2 in
      *status=open*)
        if [ "${STUB_RUNS_BLANK:-}" = 1 ]; then
          printf ' \n'
          echo "HTTP:200" >&2
          exit 0
        fi
        cat "$STUB_RUNS" 2>/dev/null |
          jq -s --arg hide "$hide" --argjson more "${STUB_RUNS_CUT:-0}" \
            '[.[] | select(.id != $hide)] | {data: ., total: (length + $more)}' ;;
      *metadata=*)
        enc=${2#*metadata=}
        enc=${enc%%&*}
        doc=$(printf '%b' "${enc//%/\\x}")
        limit=${2#*limit=}
        limit=${limit%%&*}
        cat "$STUB_HISTORY" "$STUB_RUNS" 2>/dev/null |
          jq -s --arg hide "$hide" --argjson doc "$doc" --argjson limit "$limit" \
            '[.[] | select(.id != $hide and .metadata.agent == $doc.agent)] | reverse
              | {data: .[:$limit], total: length}' ;;
      *) echo "HTTP:400" >&2; exit 1 ;;
    esac
    echo "HTTP:200" >&2 ;;
  GET*) printf '{"data":[{"id":"sess-1"}],"total":1}\n'; echo "HTTP:200" >&2 ;;
  PATCH*) { printf 'NOTE '; tr -d '\n' < "$3"; echo; } >> "$STUB_LOG"; echo "HTTP:200" >&2 ;;
  *) exit 9 ;;
esac
"#;

impl Fixture {
    /// A fixture whose seat list holds one codex seat, `puller`, with
    /// `pull` in its pull column and a 45 s pause.
    fn puller(name: &str, pull: &str) -> Self {
        Self::with_pull_prompt(name, pull, "unused")
    }

    fn with_pull_prompt(name: &str, pull: &str, prompt: &str) -> Self {
        let f = Self::new(name);
        write_exec(&f.stubs.join("codex"), PULL_CLI_STUB);
        write_exec(&f.stubs.join("boss"), BOSS_STUB);
        write_exec(&f.stubs.join("boss-api"), PULL_API_STUB);
        std::fs::write(
            f.root.join("seats.tsv"),
            format!("# seat cli actor prompt pause twin pull\npuller codex agent-codex {prompt} 45 - {pull}\n"),
        )
        .expect("write seats");
        // The agent's past on the record: one closed run its login
        // signed, which the control read must see before a pull (review
        // f8cbaa0e B3). `fresh_agent` takes it away. Its id is a run id
        // as the record spells one, because the loop keeps it beside the
        // log and reads anything else there as '?' (review 2d18db68 N11).
        let mut past: serde_json::Value = serde_json::from_str(&run_row(
            "0199aaaa-0000-4000-8000-00000000a11d",
            "completed",
            "codex@algedonic.dev",
            Some("agent-codex"),
        ))
        .expect("a run row is JSON");
        past["status"] = "closed".into();
        std::fs::write(f.history(), format!("{past}\n")).expect("write history");
        f
    }

    fn runs(&self) -> PathBuf {
        self.root.join("runs.jsonl")
    }

    fn history(&self) -> PathBuf {
        self.root.join("history.jsonl")
    }

    /// An agent with no run of any status on the record.
    fn fresh_agent(&self) {
        std::fs::write(self.history(), "").expect("clear history");
    }

    /// The actor file `boss` reads when BOSS_ACTOR names nobody.
    fn actor_file(&self, id: &str) {
        let dir = self.root.join("home/.config/boss");
        create_dir(&dir);
        std::fs::write(dir.join("actor"), format!("{id}\n")).expect("write actor file");
    }

    /// Put one open agent-run on the fake record.
    fn seed_run(&self, row: &str) {
        let mut all = std::fs::read_to_string(self.runs()).unwrap_or_default();
        all.push_str(row);
        all.push('\n');
        std::fs::write(self.runs(), all).expect("seed run");
    }

    /// Run the `puller` seat for `passes` passes of the loop.
    fn pull(&self, pulls: &str, passes: usize, env: &[(&str, &str)]) -> (i32, String) {
        self.pull_as(&["puller"], pulls, passes, env)
    }

    /// Run the loop with `args` (the seat, or none) for `passes` passes.
    fn pull_as(
        &self,
        args: &[&str],
        pulls: &str,
        passes: usize,
        env: &[(&str, &str)],
    ) -> (i32, String) {
        let seats = self.root.join("seats.tsv");
        let stdin = self.root.join("stdin");
        let pull_count = self.root.join("pull-count");
        let runs = self.runs();
        let history = self.history();
        // The seat signs as its own login unless a case says otherwise
        // (a later entry of the same name wins; blank names nobody).
        let mut all: Vec<(&str, &str)> = vec![
            ("FACTORY_SEATS", seats.to_str().unwrap()),
            ("BOSS_ACTOR", "codex@algedonic.dev"),
            ("STUB_STDIN", stdin.to_str().unwrap()),
            ("STUB_PULL_COUNT", pull_count.to_str().unwrap()),
            ("STUB_PULLS", pulls),
            ("STUB_RUN", PULLED_RUN),
            ("STUB_RUNS", runs.to_str().unwrap()),
            ("STUB_HISTORY", history.to_str().unwrap()),
        ];
        all.extend_from_slice(env);
        self.run_seat(args, "ok", passes, &all)
    }

    /// The prompt turn `n` (from 1) was handed.
    fn stdin(&self, n: usize) -> String {
        std::fs::read_to_string(self.root.join(format!("stdin.{n}")))
            .unwrap_or_else(|_| panic!("turn {n} ran: {}", self.log()))
    }

    fn pulls(&self) -> Vec<String> {
        self.lines("boss ")
    }

    /// Each heartbeat's `factory_turn.pull.outcome`, in order.
    fn pull_outcomes(&self) -> Vec<String> {
        self.heartbeats()
            .iter()
            .filter_map(|b| {
                b["factory_turn"]["pull"]["outcome"]
                    .as_str()
                    .map(str::to_string)
            })
            .collect()
    }
}

/// The item's own case: a free slot pulls through the station door, the
/// turn is handed the seat's prompt with the pulled brief after it, and
/// while the record shows the pulled run's building open the next pass
/// finishes it through the seat's own prompt and pulls NOTHING more.
#[test]
fn a_pull_seat_hands_its_executor_the_step_its_station_pull_took() {
    let f = Fixture::puller("pull-hands", "next");
    let (rc, out) = f.pull("brief brief", 2, &[]);
    assert_eq!(rc, 0, "{out}");
    let pulls = f.pulls();
    assert_eq!(
        pulls,
        ["boss dispatch --next --wait"],
        "one pull, then a held slot: {}",
        f.log()
    );
    assert_eq!(f.turns().len(), 2, "{}", f.log());
    let first = f.stdin(1);
    assert!(
        first.starts_with("one factory turn\n"),
        "the seat's prompt first: {first}"
    );
    assert!(
        first.contains("build the pulled thing"),
        "then the pulled brief: {first}"
    );
    assert!(
        first.contains(&format!("Your run is agent-run {PULLED_RUN}")),
        "{first}"
    );
    assert_eq!(
        f.stdin(2),
        format!(
            "one factory turn\n\n## Held work at turn start\n\nHeld runs to finish: {PULLED_RUN}\n"
        ),
        "a held slot runs the seat's own prompt with the recorded run"
    );
    assert_eq!(f.sleeps(), ["sleep 45"], "{}", f.log());
    assert_eq!(
        f.pull_outcomes(),
        ["pulled", "pulled", "held", "held"],
        "each turn's two beats name the pass's pull outcome: {}",
        f.log()
    );
    for beat in [0, 2] {
        let pull = &f.heartbeats()[beat]["factory_turn"]["pull"];
        assert_eq!(pull["run"], PULLED_RUN, "the record names the run: {pull}");
    }
}

/// Restart recovery is the record's: a loop started again reads the run
/// its seat holds, finishes it, and pulls again only once its building
/// step has ended.
#[test]
fn a_restarted_pull_seat_reads_the_run_it_holds_off_the_record() {
    let f = Fixture::puller("pull-restart", "next");
    for _ in 0..3 {
        let (rc, out) = f.pull("brief empty", 1, &[("STUB_END_ON_TURN", "2")]);
        assert_eq!(rc, 0, "{out}");
    }
    assert_eq!(
        f.pulls(),
        ["boss dispatch --next --wait", "boss dispatch --next --wait"],
        "pulled, held across the restart, ended by its second turn, pulled: {}",
        f.log()
    );
    assert_eq!(
        f.turns().len(),
        2,
        "the second pull found nothing to run: {}",
        f.log()
    );
}

/// Review 0d65ef4c scenario C: the loop cannot write beside its log (a
/// full or read-only volume; a directory stands where the old slot file
/// was). Nothing the loop writes is the guard, so the run the record
/// shows open still holds the slot: one pull in three passes.
#[test]
fn a_seat_that_cannot_write_beside_its_log_still_pulls_once() {
    let f = Fixture::puller("pull-c", "next");
    create_dir(&f.root.join("home/factory-loop.log.slot"));
    let (rc, out) = f.pull("brief brief brief", 3, &[]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(f.pulls().len(), 1, "{}", f.log());
    assert_eq!(f.turns().len(), 3, "{}", f.log());
    assert_eq!(
        f.pull_outcomes(),
        ["pulled", "pulled", "held", "held", "held", "held"]
    );
}

/// Review 0d65ef4c scenario B: a brief that words its run line otherwise
/// than the loop expects. The run is read off the record, not the prose,
/// so the slot still holds it and the beat still names it.
#[test]
fn a_brief_that_words_its_run_otherwise_still_holds_the_slot() {
    let f = Fixture::puller("pull-b", "next");
    let (rc, out) = f.pull("reworded reworded reworded", 3, &[]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(f.pulls().len(), 1, "{}", f.log());
    assert_eq!(f.turns().len(), 3, "{}", f.log());
    let pull = &f.heartbeats()[0]["factory_turn"]["pull"];
    assert_eq!(pull["run"], PULLED_RUN, "{pull}");
}

/// Review 0d65ef4c scenario F: the loop is started again with nothing it
/// kept — another log, as after a kill -9 between the pull and any
/// write, or a restart under another FACTORY_LOG or HOME. The record
/// still shows the first run's building open, so nothing more is pulled.
#[test]
fn a_seat_started_again_with_nothing_kept_pulls_nothing_while_its_run_builds() {
    let f = Fixture::puller("pull-f", "next");
    let first = f.root.join("home/first.log");
    let second = f.root.join("home/second.log");
    let (rc, out) = f.pull(
        "brief brief",
        1,
        &[("FACTORY_LOG", first.to_str().unwrap())],
    );
    assert_eq!(rc, 0, "{out}");
    f.seed_run(&gate_owned_run_row("0199aaaa-bbbb-4ccc-8ddd-eeeeffff0123"));
    let (rc, out) = f.pull(
        "brief brief",
        1,
        &[("FACTORY_LOG", second.to_str().unwrap())],
    );
    assert_eq!(rc, 0, "{out}");
    assert_eq!(f.pulls().len(), 1, "{}", f.log());
    assert_eq!(f.turns().len(), 2, "{}", f.log());
    assert_eq!(
        f.stdin(2),
        format!(
            "one factory turn\n\n## Held work at turn start\n\nHeld runs to finish: {PULLED_RUN}\n"
        ),
        "the restarted seat only names the run still building: {}",
        f.log()
    );
}

/// Whose run holds the slot: any open run of the seat's own AGENT — its
/// building placed on the registered id, or signed by its login while
/// its building is still pending and placed on nobody — including one it
/// never pulled (its executor's own claim, N1). Another agent's open run
/// does not, nor does the agent's own run once its building has ended.
#[test]
fn the_slot_is_held_by_the_seats_own_agent_and_no_other() {
    let cases: [(&str, String, usize); 4] = [
        (
            "another agent's open building",
            run_row(
                "r-other",
                "active",
                "claude@algedonic.dev",
                Some("agent-claude"),
            ),
            1,
        ),
        (
            "the agent's registered id holds a building a coordinator opened",
            run_row(
                "r-held",
                "active",
                "claude@algedonic.dev",
                Some("agent-codex"),
            ),
            0,
        ),
        (
            "the agent's login opened a run whose building is pending, unplaced",
            run_row("r-pending", "pending", "codex@algedonic.dev", None),
            0,
        ),
        (
            "the agent's own run whose building has ended",
            run_row(
                "r-done",
                "completed",
                "codex@algedonic.dev",
                Some("agent-codex"),
            ),
            1,
        ),
    ];
    for (i, (case, row, want)) in cases.iter().enumerate() {
        let f = Fixture::puller(&format!("pull-whose-{i}"), "next");
        f.seed_run(row);
        let (rc, out) = f.pull("empty", 1, &[]);
        assert_eq!(rc, 0, "{case}: {out}");
        assert_eq!(f.pulls().len(), *want, "{case}: {}", f.log());
    }
}

/// No admissible work is not a turn: no model call, the seat's pause,
/// then the next pull — and nothing is noted, because nothing failed.
#[test]
fn a_pull_seat_with_no_admissible_work_runs_no_turn() {
    let f = Fixture::puller("pull-empty", "next");
    let (rc, out) = f.pull("empty empty", 2, &[]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(f.pulls().len(), 2, "{}", f.log());
    assert!(f.turns().is_empty(), "{}", f.log());
    assert_eq!(f.sleeps(), ["sleep 45"], "{}", f.log());
    assert!(f.notes().is_empty(), "{}", f.log());
    assert_eq!(f.pull_outcomes(), ["empty", "empty"], "{}", f.log());
}

/// A FULL POOL IS NO ADMISSIBLE WORK, NOT A FAILED TURN (design 3425caf6
/// D4, item d5df7700). The pull's distinct code (75) says the run it
/// opened was ended for want of room and its step handed back, so the
/// seat holds nothing: no turn, no restart note, the seat's pause — and
/// the failure ladder is left at its foot, so a refusal after it climbs
/// from the first rung. The door's words stay in the log.
#[test]
fn a_full_pool_at_the_pull_is_no_admissible_work_and_climbs_no_ladder() {
    let f = Fixture::puller("pull-full", "next");
    let (rc, out) = f.pull("refused full refused empty", 4, &[]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(f.pulls().len(), 4, "{}", f.log());
    assert!(f.turns().is_empty(), "{}", f.log());
    assert_eq!(
        f.sleeps(),
        ["sleep 120", "sleep 45", "sleep 120"],
        "a full pool waits the seat's pause, and the refusal after it starts the ladder again: {}",
        f.log()
    );
    let notes = f.notes();
    assert_eq!(
        notes.len(),
        2,
        "only the two refusals are noted: {}",
        f.log()
    );
    assert_eq!(
        f.pull_outcomes(),
        ["refused", "full", "refused", "empty"],
        "{}",
        f.log()
    );
    let log = std::fs::read_to_string(f.loop_log()).unwrap_or_default();
    assert!(
        log.contains("pool host:w-1 is exhausted at engineering"),
        "the door's words are kept: {log}"
    );
}

/// THE KEPT SLOT IS A QUEUE TO THE SEAT (backlog e88ca65c, review 9e5b4462
/// F1). The slot is always kept, so on a filling host this is a builder
/// seat's ordinary answer: no turn, no restart note, the seat's pause and
/// the ladder at its foot. The loop's own line says there was no room,
/// never that the pool was full: the door's words beside it say which.
#[test]
fn a_kept_slot_at_the_pull_is_no_admissible_work_and_is_never_called_a_full_pool() {
    let f = Fixture::puller("pull-kept", "next");
    let (rc, out) = f.pull("refused kept kept refused empty", 5, &[]);
    assert_eq!(rc, 0, "{out}");
    assert!(f.turns().is_empty(), "{}", f.log());
    assert_eq!(
        f.sleeps(),
        ["sleep 120", "sleep 45", "sleep 45", "sleep 120"],
        "{}",
        f.log()
    );
    assert_eq!(
        f.notes().len(),
        2,
        "only the two refusals are noted: {}",
        f.log()
    );
    let log = std::fs::read_to_string(f.loop_log()).unwrap_or_default();
    assert!(
        log.contains("pool host:w-1 has room but keeps it for another profile"),
        "the door's words are kept: {log}"
    );
    assert!(
        log.contains("the pull found no room") && !log.contains("full pool"),
        "{log}"
    );
}

/// A refused pull is the door's answer, kept whole and noted, on the
/// ladder a failed turn climbs — never a turn of the standing prompt
/// sent to find work some other way. The next pull is the same door.
#[test]
fn a_refused_station_pull_is_noted_backed_off_and_never_worked_around() {
    let f = Fixture::puller("pull-refused", "next");
    let (rc, out) = f.pull("refused refused brief", 3, &[]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(f.pulls().len(), 3, "{}", f.log());
    assert_eq!(
        f.turns().len(),
        1,
        "only the pull that answered ran a turn: {}",
        f.log()
    );
    assert_eq!(f.sleeps(), ["sleep 120", "sleep 300"], "{}", f.log());
    let notes = f.notes();
    assert_eq!(notes.len(), 2, "{}", f.log());
    for n in &notes {
        let (_, note) = n.as_object().unwrap().iter().next().unwrap();
        let reason = note["reason"].as_str().unwrap_or_default();
        assert!(reason.starts_with("station pull refused"), "{note}");
        assert!(
            reason.contains("the native owner is unavailable"),
            "the door's own words: {note}"
        );
    }
    let log = std::fs::read_to_string(f.loop_log()).unwrap_or_default();
    assert!(
        log.contains("Error: boss dispatch --next: station selection refused"),
        "the refusal is kept whole in the log: {log}"
    );
    assert_eq!(
        f.pull_outcomes()[..2],
        ["refused", "refused"],
        "{}",
        f.log()
    );
}

/// A slot the record cannot judge is not judged free: a registry or run
/// listing that cannot be read, a denied listing, a listing cut short of
/// its total, or an actor no agent row names. Nothing is pulled and
/// nothing is run, because a second claim on a guess is the double claim
/// the slot exists to stop — and the seat says so on its work-session,
/// on the failure ladder, so a seat that cannot judge looks troubled
/// rather than idle (review 0d65ef4c N2).
#[test]
fn a_slot_the_record_cannot_judge_pulls_nothing_and_says_so() {
    let cases: [(&str, (&str, &str)); 4] = [
        ("the registry is dark", ("STUB_AGENTS_DOWN", "1")),
        ("the run listing is refused", ("STUB_RUNS_DOWN", "1")),
        ("the run listing is cut short", ("STUB_RUNS_CUT", "1")),
        (
            "no agent row names the actor",
            ("FACTORY_SESSION_ACTOR", "agent-nobody"),
        ),
    ];
    for (i, (case, env)) in cases.iter().enumerate() {
        let f = Fixture::puller(&format!("pull-unknown-{i}"), "next");
        let (rc, out) = f.pull("brief", 2, &[*env]);
        assert_eq!(rc, 0, "{case}: {out}");
        assert!(f.pulls().is_empty(), "{case}: {}", f.log());
        assert!(f.turns().is_empty(), "{case}: {}", f.log());
        assert_eq!(f.sleeps(), ["sleep 120"], "{case}: {}", f.log());
        assert_eq!(
            f.pull_outcomes(),
            ["unknown", "unknown"],
            "{case}: {}",
            f.log()
        );
        let notes = f.notes();
        assert_eq!(notes.len(), 2, "{case}: {}", f.log());
        let (_, note) = notes[0].as_object().unwrap().iter().next().unwrap();
        assert!(
            note["reason"]
                .as_str()
                .unwrap_or_default()
                .starts_with("seat slot not judged"),
            "{case}: {note}"
        );
    }
}

/// Each restart note's `reason`, in order.
fn note_reasons(f: &Fixture) -> Vec<String> {
    f.notes()
        .iter()
        .map(|n| {
            let (_, note) = n.as_object().unwrap().iter().next().unwrap();
            note["reason"].as_str().unwrap_or_default().to_string()
        })
        .collect()
}

/// Review f8cbaa0e B3, scenario L: the run listing answers 200 with
/// nothing in it — what a denied read scope answers (jobs.rs list_jobs:
/// "Denied -> return an empty collection") and what a wrong or dark
/// instance answers. An empty listing is not a free slot until a control
/// on the same door shows it can see the runs this seat signs; this one
/// cannot, so nothing is pulled, ever, and each pass says why.
#[test]
fn a_listing_that_cannot_see_the_seats_runs_pulls_nothing() {
    let f = Fixture::puller("pull-l", "next");
    let (rc, out) = f.pull("brief brief brief", 3, &[("STUB_BLIND", "1")]);
    assert_eq!(rc, 0, "{out}");
    assert!(
        f.pulls().is_empty(),
        "a blind read is no free slot: {}",
        f.log()
    );
    assert!(f.turns().is_empty(), "{}", f.log());
    assert_eq!(
        f.pull_outcomes(),
        ["unknown", "unknown", "unknown"],
        "{}",
        f.log()
    );
    assert_eq!(f.sleeps(), ["sleep 120", "sleep 300"], "{}", f.log());
    for reason in note_reasons(&f) {
        assert!(reason.starts_with("seat slot not judged"), "{reason}");
        assert!(
            reason.contains("codex@algedonic.dev"),
            "names the identity it could not see: {reason}"
        );
    }
}

/// The control's other face: an agent with no run of any status on the
/// record cannot show its read sees its runs, so it pulls nothing — its
/// first run is a hand's `boss dispatch`, never the loop's guess.
#[test]
fn an_agent_with_no_run_on_the_record_cannot_prove_its_read_and_pulls_nothing() {
    let f = Fixture::puller("pull-fresh", "next");
    f.fresh_agent();
    let (rc, out) = f.pull("brief", 2, &[]);
    assert_eq!(rc, 0, "{out}");
    assert!(f.pulls().is_empty(), "{}", f.log());
    assert_eq!(f.pull_outcomes(), ["unknown", "unknown"], "{}", f.log());
}

/// Review f8cbaa0e B3's repair: a pull whose run the record does not
/// read back HOLDS the seat — no further pull, on the failure ladder —
/// until the record shows it, and that belief outlives a restart beside
/// the log, where it can only refuse a pull. The run read back while it
/// builds holds the slot as any run does; once it has ended, the record
/// shows a newer run than the one the pull was judged against, and the
/// seat pulls again.
#[test]
fn a_pull_whose_run_is_not_read_back_holds_the_seat_until_the_record_shows_it() {
    let f = Fixture::puller("pull-latch", "next");
    let hidden = [("STUB_HIDE_NEW", "1")];
    let (rc, out) = f.pull("brief brief brief brief brief", 3, &hidden);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(
        f.pulls().len(),
        1,
        "one pull, then the seat holds: {}",
        f.log()
    );
    assert_eq!(f.turns().len(), 1, "only the pulled step ran: {}", f.log());
    assert_eq!(
        f.pull_outcomes(),
        ["pulled", "pulled", "unknown", "unknown"],
        "{}",
        f.log()
    );
    for reason in note_reasons(&f) {
        assert!(
            reason.contains("not read back"),
            "the note names the unseen pull: {reason}"
        );
    }

    // A restart under the same log keeps the belief: still one pull.
    let (rc, out) = f.pull("brief brief", 1, &hidden);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(f.pulls().len(), 1, "a restart does not forget: {}", f.log());

    // The record shows the run building: held, and the belief clears.
    let (rc, out) = f.pull("brief brief", 1, &[]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(f.pulls().len(), 1, "{}", f.log());
    assert_eq!(
        f.stdin(2),
        format!(
            "one factory turn\n\n## Held work at turn start\n\nHeld runs to finish: {PULLED_RUN}\n"
        ),
        "{}",
        f.log()
    );

    // Its building ended: the record shows a newer run, so the seat pulls.
    let runs = std::fs::read_to_string(f.runs()).unwrap();
    std::fs::write(
        f.runs(),
        runs.replace(
            r#""building","status":"active""#,
            r#""building","status":"completed""#,
        ),
    )
    .unwrap();
    let (rc, out) = f.pull("empty", 1, &[]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(f.pulls().len(), 2, "{}", f.log());
}

/// Review f8cbaa0e B3, scenario M: the loop is started by hand with
/// BOSS_ACTOR blank, so `boss` signs as the actor file. The loop names the
/// identity exactly as `boss` resolves it and hands it to the pull; an
/// identity that is not a name of the seat's own agent pulls nothing,
/// because the run it opened would be another agent's; and with nothing
/// naming one the door is never called.
#[test]
fn a_seat_pulls_only_as_the_identity_boss_signs_and_only_its_own_agent() {
    // The actor file names another agent: nothing is pulled.
    let other = Fixture::puller("pull-m-other", "next");
    other.actor_file("claude@algedonic.dev");
    let (rc, out) = other.pull("brief brief brief", 3, &[("BOSS_ACTOR", "")]);
    assert_eq!(rc, 0, "{out}");
    assert!(other.pulls().is_empty(), "{}", other.log());
    assert_eq!(
        other.pull_outcomes(),
        ["unknown", "unknown", "unknown"],
        "{}",
        other.log()
    );
    let reasons = note_reasons(&other);
    assert!(
        reasons[0].contains("claude@algedonic.dev") && reasons[0].contains("agent-codex"),
        "names the identity and the seat's agent: {reasons:?}"
    );

    // The actor file names the seat's own login: one pull, then held.
    let own = Fixture::puller("pull-m-own", "next");
    own.actor_file("codex@algedonic.dev");
    let (rc, out) = own.pull("brief brief brief", 3, &[("BOSS_ACTOR", "")]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(own.pulls().len(), 1, "{}", own.log());
    assert_eq!(own.lines("signed "), ["signed codex@algedonic.dev"]);

    // Nothing names an identity: the door is never called.
    let nobody = Fixture::puller("pull-m-nobody", "next");
    let (rc, out) = nobody.pull("brief", 2, &[("BOSS_ACTOR", " ")]);
    assert_eq!(rc, 0, "{out}");
    assert!(nobody.pulls().is_empty(), "{}", nobody.log());
    assert_eq!(
        nobody.pull_outcomes(),
        ["unknown", "unknown"],
        "{}",
        nobody.log()
    );
}

/// Review f8cbaa0e N7: a brief the loop cannot keep beside its log is the
/// loop's own trouble, not the station door's refusal. Nothing is
/// pulled (the door is never called) and the log does not blame it.
#[test]
fn a_brief_that_cannot_be_kept_is_not_called_the_doors_refusal() {
    let f = Fixture::puller("pull-n7", "next");
    create_dir(&f.root.join("home/factory-loop.log.pulled"));
    let (rc, out) = f.pull("brief", 1, &[]);
    assert_eq!(rc, 0, "{out}");
    assert!(f.pulls().is_empty(), "{}", f.log());
    assert_eq!(f.pull_outcomes(), ["unknown"], "{}", f.log());
    let log = std::fs::read_to_string(f.loop_log()).unwrap_or_default();
    assert!(!log.contains("REFUSED"), "{log}");
    assert!(!log.contains("No such file"), "{log}");
}

/// Review 2d18db68 N10 (backlog a569e6b2): the turn prompt is the third
/// place a pull writes beside its log, and the only one the pre-check
/// did not cover, so with it unwritable the pull claimed a step and its
/// turn was handed nothing — the claimed brief never reached an
/// executor. Unwritable before the pull, the door is never called.
#[test]
fn a_turn_prompt_that_cannot_be_written_pulls_nothing() {
    let f = Fixture::puller("pull-n10", "next");
    create_dir(&f.root.join("home/factory-loop.log.prompt"));
    let (rc, out) = f.pull("brief", 1, &[]);
    assert_eq!(rc, 0, "{out}");
    assert!(f.pulls().is_empty(), "{}", f.log());
    assert!(f.turns().is_empty(), "{}", f.log());
    assert_eq!(f.pull_outcomes(), ["unknown"], "{}", f.log());
}

/// Review 2d18db68 N10, the write itself: the turn prompt stops being
/// writable between the check and the write, after the station door
/// has claimed the step. The pass runs no turn on an empty prompt; it
/// says the step is claimed and where its brief is kept, and the run
/// holds the slot, so the next pass is that run's turn under the seat's
/// prompt and nothing more is pulled.
#[test]
fn a_claimed_brief_the_loop_cannot_write_is_named_and_never_run_empty() {
    let f = Fixture::puller("pull-n10-write", "next");
    let (rc, out) = f.pull("brief brief", 2, &[("STUB_BREAK_PROMPT", "1")]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(f.pulls().len(), 1, "{}", f.log());
    let loop_log = std::fs::read_to_string(f.loop_log()).unwrap_or_default();
    assert_eq!(f.turns().len(), 1, "only the held pass ran: {loop_log}");
    assert_eq!(f.stdin(1), "one factory turn\n", "{}", f.log());
    let reasons = note_reasons(&f);
    assert!(
        reasons
            .iter()
            .any(|r| r.contains(PULLED_RUN) && r.contains("factory-loop.log.pulled")),
        "the note names the claimed run and the kept brief: {reasons:?}"
    );
}

/// Review 2d18db68 N11 (backlog a569e6b2, scenario U2): the kept belief
/// that a pull was not read back is a file beside the log, and one whose
/// contents are not a run id was compared as if it were one: it never
/// matched the control, so the hold dropped and the seat pulled again.
/// Anything there but a run id is '?', which only a run of the seat's
/// agent seen building clears.
#[test]
fn a_corrupt_unseen_file_keeps_the_seat_holding() {
    let f = Fixture::puller("pull-n11", "next");
    create_dir(&f.root.join("home"));
    std::fs::write(
        f.root.join("home/factory-loop.log.unseen"),
        "\u{1}garbled\n",
    )
    .expect("write unseen");
    let (rc, out) = f.pull("brief brief", 2, &[]);
    assert_eq!(rc, 0, "{out}");
    assert!(f.pulls().is_empty(), "{}", f.log());
    assert_eq!(f.pull_outcomes(), ["unknown", "unknown"], "{}", f.log());
}

/// Review 0d65ef4c B2: a loop started with no seat IS the list's first
/// row — every column of it, the pull included — so a first row that
/// says `next` pulls, rather than the loop answering from defaults of
/// its own that the row could drift from. Its log keeps the bare name
/// option 6 has always written.
#[test]
fn a_loop_started_without_a_seat_is_the_first_row_of_its_list() {
    let f = Fixture::puller("pull-first-row", "next");
    let (rc, out) = f.pull_as(&[], "brief", 1, &[]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(f.pulls(), ["boss dispatch --next --wait"], "{}", f.log());
    assert!(f.stdin(1).contains("build the pulled thing"), "{}", f.log());
    assert!(f.loop_log().exists(), "the bare log name: {}", f.log());
    let beat = &f.heartbeats()[0]["factory_turn"];
    assert_eq!(beat["seat"], "puller", "{beat}");

    let empty = Fixture::puller("pull-no-list", "next");
    std::fs::write(empty.root.join("seats.tsv"), "# no seats\n").unwrap();
    let (rc, out) = empty.pull_as(&[], "brief", 1, &[]);
    assert_eq!(rc, 64, "a list with no row is refused: {out}");
    assert!(empty.turns().is_empty(), "{}", empty.log());
}

/// A seat without `next` never pulls: today's standing-prompt turns,
/// exactly — the column's `-`.
#[test]
fn a_seat_that_does_not_pull_never_calls_the_station_door() {
    let f = Fixture::puller("pull-off", "-");
    let (rc, out) = f.pull("brief", 2, &[]);
    assert_eq!(rc, 0, "{out}");
    assert!(f.pulls().is_empty(), "{}", f.log());
    assert_eq!(f.turns().len(), 2, "{}", f.log());
    assert_eq!(f.stdin(1), "one factory turn\n");
    assert!(f.pull_outcomes().is_empty(), "{}", f.log());
}

#[test]
fn the_standing_prompt_lists_held_builds_and_excludes_the_reported_gate() {
    let held = "0199aaaa-bbbb-4ccc-8ddd-eeeeffff0123";
    for building in [None, Some(held)] {
        let name = if building.is_some() {
            "standing-held"
        } else {
            "standing-gate"
        };
        let f = Fixture::with_pull_prompt(name, "-", "infra/dev/factory-drain.md");
        f.seed_run(&gate_owned_run_row(PULLED_RUN));
        if let Some(id) = building {
            f.seed_run(&run_row(
                id,
                "active",
                "codex@algedonic.dev",
                Some("agent-codex"),
            ));
        }
        let (rc, out) = f.pull("brief", 1, &[]);
        assert_eq!(rc, 0, "{out}");
        let stdin = f.stdin(1);
        assert!(stdin.starts_with("one factory turn\n"), "{stdin}");
        assert!(
            stdin.contains(&format!(
                "Held runs to finish: {}",
                building.unwrap_or("none.")
            )),
            "{stdin}"
        );
        assert!(!stdin.contains(PULLED_RUN), "{stdin}");
        assert!(f.pulls().is_empty(), "{}", f.log());
    }
}

#[test]
fn the_standing_prompt_reports_an_unreadable_or_uncontrolled_run_listing_as_unknown() {
    for (name, env) in [
        ("cut", ("STUB_RUNS_CUT", "1")),
        ("blind", ("STUB_BLIND", "1")),
        ("blank", ("STUB_RUNS_BLANK", "1")),
    ] {
        let f = Fixture::with_pull_prompt(name, "-", "infra/dev/factory-drain.md");
        let (rc, out) = f.pull("brief", 1, &[env]);
        assert_eq!(rc, 0, "{out}");
        let stdin = f.stdin(1);
        assert!(stdin.contains("Held runs to finish: unknown."), "{stdin}");
        assert!(f.pulls().is_empty(), "{}", f.log());
    }
}

/// A pull value the loop does not define is refused before anything
/// runs, rather than read as on or off.
#[test]
fn a_pull_the_loop_does_not_define_is_refused() {
    let f = Fixture::puller("pull-bad", "maybe");
    let (rc, out) = f.pull("brief", 1, &[]);
    assert_eq!(rc, 64, "{out}");
    assert!(out.contains("pull 'maybe'"), "{out}");
    assert!(f.pulls().is_empty() && f.turns().is_empty(), "{}", f.log());
}

/// The manual-mode fixture declares its pull for each seat. Turning one on
/// changes who claims work unattended (trust boundary, mutating-verb),
/// so it is a reviewed car that edits the row AND this test. The message
/// names what that car accepts with it (review 2d18db68, backlog
/// a569e6b2): N1 and N6 below, and N12, the visibility assumption the
/// loop's header states.
#[test]
fn the_manual_seat_fixture_declares_its_pull() {
    let seats = include_str!("fixtures/factory-seat-table.txt");
    let rows: Vec<Vec<&str>> = seats
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| l.split_whitespace().collect())
        .collect();
    assert!(!rows.is_empty());
    for r in rows {
        let claude = r[1] == "claude";
        assert_eq!(
            r.len(),
            if claude { 8 } else { 7 },
            "each seat has seven columns and Claude seats declare billing in the eighth: {r:?}"
        );
        if claude {
            assert_eq!(
                r[7], "login",
                "{} ships with the existing login request",
                r[0]
            );
        }
        assert_eq!(
            r[6], "-",
            "seat {} pulls before its activation was reviewed; the car that turns it on accepts, \
             by name: a held seat's turn runs the seat's standing prompt, not the held run's \
             brief (N1); a run of the same agent opened by any other process holds the slot \
             (N6); and the unseen hold assumes every agent-run is equally visible to the \
             seat's reads (N12, factory-loop.sh's header)",
            r[0]
        );
    }
}

/// The account's week rides both beats of a turn, read once before it
/// (backlog fb2592ae): by the claude CLI's own report, and for codex from
/// the conversation it is about to resume, which a first turn has not got.
#[test]
fn a_turns_beats_say_how_much_of_the_accounts_week_is_used() {
    let f = Fixture::new("weekly-usage");
    let reader = f.stubs.join("weekly-usage");
    write_exec(
        &reader,
        "#!/usr/bin/env bash\necho \"usage $*\" >> \"$STUB_LOG\"\n\
         echo '{\"used_percent\":7,\"resets_at\":\"2027-01-04T00:06:01Z\",\"read_at\":\"2026-12-28T16:00:39Z\",\"source\":\"stub\"}'\n",
    );
    let (rc, out) = f.run("ok ok", 2, &[("FACTORY_USAGE", reader.to_str().unwrap())]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(f.lines("usage "), vec![format!("usage codex {SESSION_ID}")]);
    let week: Vec<_> = f
        .heartbeats()
        .iter()
        .map(|b| b["factory_turn"]["weekly_usage"]["used_percent"].as_f64())
        .collect();
    assert_eq!(
        week,
        [None, None, Some(7.0), Some(7.0)],
        "start and end of two turns"
    );
}

/// A reader whose copy is behind origin/main warns on stderr and still
/// answers (backlog 0b36dd65). The warning reaches the log, not the reading.
#[test]
fn a_readers_warning_costs_no_reading() {
    let f = Fixture::new("weekly-usage-warns");
    let reader = f.stubs.join("weekly-usage");
    write_exec(
        &reader,
        "#!/usr/bin/env bash\necho 'weekly-usage: WARNING - two commits behind' >&2\n\
         echo '{\"used_percent\":7,\"resets_at\":\"2027-01-04T00:06:01Z\",\"read_at\":\"2026-12-28T16:00:39Z\",\"source\":\"stub\"}'\n",
    );
    let (rc, out) = f.run("ok ok", 2, &[("FACTORY_USAGE", reader.to_str().unwrap())]);
    assert_eq!(rc, 0, "{out}");
    let beats = f.heartbeats();
    let last = &beats.last().unwrap()["factory_turn"];
    assert_eq!(last["weekly_usage"]["used_percent"], 7, "{last}");
    assert!(out.contains("WARNING - two commits behind"), "{out}");
    assert!(!out.contains("weekly usage NOT read"), "{out}");
}

/// A reader that fails, or prints anything but one object, costs the turn
/// nothing and is no reading: the beat leaves the key out, the log says why.
#[test]
fn an_unread_week_never_stops_a_turn_and_is_never_a_number() {
    for (name, body) in [
        (
            "refuses",
            "echo 'weekly-usage: the CLI gave no usage report' >&2; exit 1",
        ),
        ("prose", "echo 'seven percent'"),
        ("a-number", "echo 7"),
    ] {
        let f = Fixture::new(&format!("weekly-usage-{name}"));
        let reader = f.stubs.join("weekly-usage");
        write_exec(&reader, &format!("#!/usr/bin/env bash\n{body}\n"));
        let (rc, out) = f.run("ok ok", 2, &[("FACTORY_USAGE", reader.to_str().unwrap())]);
        assert_eq!(rc, 0, "{name}: {out}");
        assert_eq!(f.turns().len(), 2, "{name}");
        assert!(out.contains("weekly usage NOT read"), "{name}: {out}");
        if name == "refuses" {
            assert!(out.contains("the CLI gave no usage report"), "{out}");
        }
        for beat in f.heartbeats() {
            assert!(
                beat["factory_turn"].get("weekly_usage").is_none(),
                "{name}: {beat}"
            );
        }
    }
}

/// A pull seat that then has nothing to do still beats, and a beat replaces
/// the record of the turn whole: the last reading stays on it, with the time
/// it was read. The reader ends the run the seat holds, so pass 3 is idle.
#[test]
fn an_idle_pass_keeps_the_last_reading_of_the_week() {
    let f = Fixture::puller("weekly-usage-idle", "next");
    let reader = f.stubs.join("weekly-usage");
    write_exec(
        &reader,
        "#!/usr/bin/env bash\n: >\"$STUB_RUNS\"\n\
         echo '{\"used_percent\":7,\"resets_at\":\"2027-01-04T00:06:01Z\",\"read_at\":\"2026-12-28T16:00:39Z\",\"source\":\"stub\"}'\n",
    );
    let (rc, out) = f.pull(
        "brief empty",
        3,
        &[("FACTORY_USAGE", reader.to_str().unwrap())],
    );
    assert_eq!(rc, 0, "{out}");
    let beats = f.heartbeats();
    let last = &beats.last().unwrap()["factory_turn"];
    assert_eq!(
        (f.turns().len(), &last["phase"]),
        (2, &"pull".into()),
        "{out}"
    );
    assert_eq!(
        last["weekly_usage"]["read_at"], "2026-12-28T16:00:39Z",
        "{last}"
    );
}
