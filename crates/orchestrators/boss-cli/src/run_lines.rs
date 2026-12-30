//! What a run says about its work, read from its own transcript
//! (feedback a4e440f3, design 5763e2ca Q4). The jobs API holds the lines
//! and shows them; it cannot tell a description from a secret, so THIS
//! FILE DECIDES WHAT BECOMES A LINE:
//!
//! - a tool as the one-line description its caller wrote for people, and
//!   only for the tools of [`DESCRIBED`]; any other tool as its name;
//! - the first [`LINE_MAX`] characters of what the agent said.
//!
//! Never a command, an argument, a tool's output or its reasoning.
//!
//! THE SAME FILE GIVES THE SAME NUMBERS. Lines count from 1 at the run's
//! own marker, so a sender started again sends what the server lost under
//! the numbers it had. One transcript can hold several runs: a run ends
//! where the next one's marker arrives.

use std::future::Future;
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::Result;
use boss_jobs::agent_runs::progress::{BATCH_MAX, LINE_MAX, Line, LineKind};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::transcript_usage::{confined, marked_runs};

/// The tools whose input has a `description` written to be read by a
/// person. Another tool's field of that name can hold anything.
const DESCRIBED: [&str; 3] = ["Bash", "Agent", "Task"];

/// Reads one run's lines off its transcript, a record at a time.
pub(crate) struct RunLines {
    run: String,
    said: u64,
    at: Option<DateTime<Utc>>,
    /// When the run's marker arrived.
    began: Option<DateTime<Utc>>,
    state: State,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Before,
    Within,
    Over,
}

impl RunLines {
    pub(crate) fn of(run: &str) -> Self {
        RunLines {
            run: run.to_string(),
            said: 0,
            at: None,
            began: None,
            state: State::Before,
        }
    }

    /// Whether another run has begun in this transcript since.
    pub(crate) fn over(&self) -> bool {
        self.state == State::Over
    }

    /// The lines of one transcript record. One that cannot be read says
    /// nothing: a line is telemetry, and the record is elsewhere.
    pub(crate) fn read(&mut self, record: &str) -> Vec<Line> {
        // A session's file holds days of other work around a run.
        let passed = match self.state {
            State::Before => !record.contains(&self.run),
            State::Within => false,
            State::Over => true,
        };
        if passed {
            return Vec::new();
        }
        let Ok(v) = serde_json::from_str::<Value>(record) else {
            return Vec::new();
        };
        if let Some(at) = v["timestamp"].as_str().and_then(|at| at.parse().ok()) {
            self.at = Some(at);
        }
        self.cross(&v, record);
        let (State::Within, Some(at)) = (self.state, self.at) else {
            return Vec::new();
        };
        spoken(&v)
            .into_iter()
            .filter_map(|(kind, text)| Some((kind, one_line(text)?)))
            .map(|(kind, line)| {
                self.said += 1;
                Line {
                    seq: self.said,
                    at,
                    kind,
                    line,
                }
            })
            .collect()
    }

    /// A marker counts where it ARRIVED, in a prompt or a tool's result:
    /// what an agent says may quote one (`transcript_usage::markers`).
    fn cross(&mut self, v: &Value, record: &str) {
        let arrived = v["type"] == "user"
            || (v["type"] == "response_item"
                && (v["payload"]["role"] == "user"
                    || v["payload"]["type"]
                        .as_str()
                        .is_some_and(|kind| kind.ends_with("_output"))));
        if !arrived {
            return;
        }
        let marked = marked_runs(record);
        if marked.contains(&self.run) {
            if self.state == State::Before {
                self.state = State::Within;
                self.began = self.at;
            }
        } else if !marked.is_empty() && self.state == State::Within {
            self.state = State::Over;
        }
    }
}

/// What a record says, in order: Claude Code's `assistant` message, or
/// one of Codex's response items.
fn spoken(v: &Value) -> Vec<(LineKind, &str)> {
    match v["type"].as_str() {
        Some("assistant") => v["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|block| match block["type"].as_str()? {
                "text" => Some((LineKind::Text, block["text"].as_str()?)),
                "tool_use" => {
                    let name = block["name"].as_str()?;
                    let described = DESCRIBED
                        .contains(&name)
                        .then(|| block["input"]["description"].as_str())
                        .flatten();
                    Some((LineKind::Tool, described.unwrap_or(name)))
                }
                _ => None,
            })
            .collect(),
        Some("response_item") => {
            let item = &v["payload"];
            match item["type"].as_str() {
                Some("message") if item["role"] == "assistant" => item["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|block| block["type"] == "output_text")
                    .filter_map(|block| Some((LineKind::Text, block["text"].as_str()?)))
                    .collect(),
                Some("function_call" | "custom_tool_call") => item["name"]
                    .as_str()
                    .map(|name| (LineKind::Tool, name))
                    .into_iter()
                    .collect(),
                _ => Vec::new(),
            }
        }
        _ => Vec::new(),
    }
}

/// `text` as one line the server takes: breaks and controls are spaces,
/// characters that reorder or hide text are gone, at most [`LINE_MAX`]
/// characters. `None` when nothing is left to say.
fn one_line(text: &str) -> Option<String> {
    let plain: String = text
        .chars()
        .filter(|c| {
            !matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}')
        })
        .map(|c| match c {
            '\u{2028}' | '\u{2029}' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        // A long answer is cut here: nothing past this can be in the line
        // unless what stands before it is mostly blank.
        .take(LINE_MAX * 20)
        .collect();
    let words = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    let line: String = words.chars().take(LINE_MAX).collect();
    let line = line.trim_end();
    (!line.is_empty()).then(|| line.to_string())
}

/// How often the transcript is read again.
const TICK: Duration = Duration::from_secs(2);
/// A sender whose run never says it ended goes away by itself: this long
/// after the transcript last grew, or was last looked for in vain.
const SILENT_FOR: Duration = Duration::from_secs(30 * 60);
/// How often a sender with nothing to send asks whether lines are still
/// wanted. A session's transcript grows long after a run in it has ended.
const ASK: Duration = Duration::from_secs(60);
/// How often a run's own transcript is searched for: that reads every
/// recent one whole.
const LOOK: Duration = Duration::from_secs(10);
/// How much of a transcript is held in memory at a time. A sender reads
/// it from the start, or one started again could not know its run's first
/// line from a later one, and a session's is hundreds of megabytes.
const PIECE: u64 = 8 * 1024 * 1024;

/// What the server made of a post.
#[derive(Debug, PartialEq, Eq)]
enum Answer {
    /// It holds the run's lines up to this one; send the next.
    Held(u64),
    /// Nothing more is wanted, or a line was refused: stop, and say why.
    Stop(String),
    /// No answer to act on (it is away, or it lost its place): try again.
    Away,
}

/// `lines-missing` carries `held` as a taken post does, and means the same
/// to a sender: go on from there. The server lost the rest in a restart.
fn answer(status: reqwest::StatusCode, body: &[u8]) -> Answer {
    let v: Value = serde_json::from_slice(body).unwrap_or_default();
    match (v["held"].as_u64(), v["code"].as_str()) {
        (Some(held), None) if status.is_success() => Answer::Held(held),
        (Some(held), Some("lines-missing")) => Answer::Held(held),
        (_, why) if status.is_client_error() && status != reqwest::StatusCode::REQUEST_TIMEOUT => {
            Answer::Stop(format!("{status}: {}", why.unwrap_or("no reason given")))
        }
        _ => Answer::Away,
    }
}

/// Open a transcript for one read: the regular file `path` names under
/// `root`, and nothing a link leads to ([`confined`]).
async fn open(root: &Path, path: &Path) -> std::io::Result<tokio::fs::File> {
    let refused = || std::io::Error::other("not a transcript of this harness");
    let real = confined(root, path).ok_or_else(refused)?;
    let file = tokio::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(real)
        .await?;
    if !file.metadata().await?.is_file() {
        return Err(refused());
    }
    Ok(file)
}

/// The next whole records of `path` past `from`, about [`PIECE`] of them,
/// and where they end. A record still being written is left for the next
/// read.
async fn grown(root: &Path, path: &Path, from: u64) -> std::io::Result<(String, u64)> {
    let mut file = open(root, path).await?;
    file.seek(SeekFrom::Start(from)).await?;
    let mut bytes = Vec::new();
    loop {
        let got = (&mut file).take(PIECE).read_to_end(&mut bytes).await?;
        let whole = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |n| n + 1);
        // One record can be longer than a piece.
        if whole > 0 || (got as u64) < PIECE {
            bytes.truncate(whole);
            let records = String::from_utf8_lossy(&bytes).into_owned();
            return Ok((records, from + whole as u64));
        }
    }
}

/// One transcript, read for one run as it grows.
struct Reading {
    path: PathBuf,
    to: u64,
    lines: RunLines,
}

impl Reading {
    fn of(run: &str, path: &Path) -> Self {
        Reading {
            path: path.to_path_buf(),
            to: 0,
            lines: RunLines::of(run),
        }
    }

    /// The run's lines since the last read, or `None` when nothing was
    /// written or the file cannot be read.
    async fn next(&mut self, root: &Path) -> Option<Vec<Line>> {
        let mut new = None;
        while let Ok((records, to)) = grown(root, &self.path, self.to).await
            && to > self.to
        {
            self.to = to;
            let lines = records.lines().flat_map(|record| self.lines.read(record));
            new.get_or_insert_with(Vec::new).extend(lines);
        }
        new
    }
}

/// Add `new` under the numbers that follow: across two files the lines
/// are one count.
fn add(lines: &mut Vec<Line>, new: Vec<Line>) {
    for line in new {
        let seq = lines.len() as u64 + 1;
        lines.push(Line { seq, ..line });
    }
}

/// Send `run`'s lines as its transcript grows, until the server wants no
/// more, another run begins in the file, or nothing is written for
/// `silent_for`. Answers why it stopped. Only files under `root` are read.
///
/// The transcript is the one `find` names, or `session`, the file of the
/// session that started the run, while there is no such. A session that
/// hands runs to subagents reads their markers too, one after another. So
/// `find` is asked for as long as it names none, its file takes over with
/// the numbers going on, and only there does the next marker end a run.
///
/// A SENDER STARTED AGAIN GIVES EACH LINE ITS OLD NUMBER (review d1b5706e
/// F2). So the session's lines are those said before the run's own file
/// began, and one is sent only after a look that came later found no such
/// file: up to [`LOOK`] late.
async fn follow<F, P>(
    run: &str,
    root: &Path,
    find: impl Fn() -> Option<PathBuf>,
    session: Option<&Path>,
    post: P,
    tick: Duration,
    silent_for: Duration,
) -> String
where
    P: Fn(Vec<Line>) -> F,
    F: Future<Output = Answer>,
{
    let mut session = session.map(|path| Reading::of(run, path));
    let mut own: Option<Reading> = None;
    let mut lines: Vec<Line> = Vec::new();
    // How many of `lines` have their last number, and how many are held.
    let (mut settled, mut held) = (0, 0);
    let mut grew = tokio::time::Instant::now();
    let mut asked = grew;
    let mut looked: Option<tokio::time::Instant> = None;
    loop {
        if let Some(reading) = own.as_mut().or(session.as_mut())
            && let Some(new) = reading.next(root).await
        {
            grew = tokio::time::Instant::now();
            add(&mut lines, new);
        }
        if own.is_none() && looked.is_none_or(|at| at.elapsed() >= LOOK) {
            looked = Some(tokio::time::Instant::now());
            let found = find().map(|path| Reading::of(run, &path));
            if let Some(mut reading) = found
                && let Some(new) = reading.next(root).await
                && let Some(began) = reading.lines.began
            {
                grew = tokio::time::Instant::now();
                let before = lines.iter().take_while(|l| l.at < began).count();
                lines.truncate(before.max(settled));
                add(&mut lines, new);
                own = Some(reading);
            }
            settled = lines.len();
        }
        if own.is_some() {
            settled = lines.len();
        }
        while (held as usize) < settled || asked.elapsed() >= ASK {
            asked = tokio::time::Instant::now();
            let next = lines.get(held as usize..settled).unwrap_or_default();
            let batch = next[..next.len().min(BATCH_MAX)].to_vec();
            match post(batch).await {
                Answer::Held(now) if now != held => held = now,
                Answer::Stop(why) => return why,
                Answer::Held(_) | Answer::Away => break,
            }
        }
        if own.as_ref().is_some_and(|own| own.lines.over()) && held as usize >= lines.len() {
            return "another run began in this transcript".into();
        }
        if grew.elapsed() > silent_for {
            return "nothing was written for a long time".into();
        }
        tokio::time::sleep(tick).await;
    }
}

/// `boss run-lines <run>`: what [`start`] runs beside a run.
pub(crate) async fn run(run: String) -> Result<()> {
    let http = crate::sor_client::machine_client()?;
    let base = crate::sor_client::resolve_jobs_base(None)?;
    let path = format!("/api/agent-runs/{run}/progress");
    let actor = crate::identity::sign(&reqwest::Method::POST, &path)?;
    let (recorded, layout) =
        crate::dispatch::transcript_source_at(&http, &base, &actor, &run, &|name| {
            std::env::var_os(name)
        })
        .await;
    let since = SystemTime::now() - Duration::from_secs(24 * 60 * 60);
    let find = || {
        let layout = layout.as_ref().map_err(String::as_str);
        crate::transcript_usage::locate(None, recorded.as_deref(), layout, &run, since).ok()
    };
    // No harness, no directory to read under: then nothing is read.
    let root = layout.as_ref().map(|l| l.root()).unwrap_or_default();
    let session = layout.as_ref().ok().and_then(|l| l.session.as_deref());
    let (http, base, path, actor) = (&http, &base, &path, &actor);
    let post = |lines: Vec<Line>| async move {
        let sent = crate::sor_client::api_response_at_signed_with(
            http,
            base,
            reqwest::Method::POST,
            path,
            Some(json!({ "lines": lines })),
            crate::identity::Signature::As(actor.clone()),
            &[],
        )
        .await;
        sent.map_or(Answer::Away, |(status, body)| answer(status, &body))
    };
    let why = follow(&run, &root, find, session, post, TICK, SILENT_FOR).await;
    println!("boss run-lines: {run}: stopped, {why}");
    Ok(())
}

/// Start the sender beside `run`, in a process group of its own, and leave
/// it. It ends by itself: a report ends the run's build, and the server
/// then takes no more lines. Watching is telemetry, so a sender that does
/// not start is said and stops nothing.
pub(crate) fn start(run: &str) {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let started = std::env::current_exe().and_then(|boss| {
        Command::new(boss)
            .args(["run-lines", run])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
    });
    if let Err(why) = started {
        eprintln!(
            "boss dispatch --started: nobody can watch this run, its sender did not start: {why}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript_usage::marker;

    const RUN: &str = "6c6cba9a-e49e-4789-a4b4-6c4099f5ed75";
    const NEXT: &str = "a8057322-4841-41e6-995c-cb01ef0712b8";

    fn prompt(run: &str) -> String {
        json!({"type": "user", "timestamp": "2026-12-29T01:00:00Z",
               "message": {"content": marker(run)}})
        .to_string()
    }

    fn said(blocks: Value) -> String {
        json!({"type": "assistant", "timestamp": "2026-12-29T01:00:01Z",
               "message": {"content": blocks}})
        .to_string()
    }

    fn all(records: &[String]) -> Vec<Line> {
        let mut lines = RunLines::of(RUN);
        records.iter().flat_map(|r| lines.read(r)).collect()
    }

    fn shown(records: &[String]) -> Vec<(u64, LineKind, String)> {
        all(records)
            .into_iter()
            .map(|l| (l.seq, l.kind, l.line))
            .collect()
    }

    /// THE RULE THE SERVER CANNOT HOLD (review 0faf5c06 A3).
    #[test]
    fn no_command_argument_result_or_thought_becomes_a_line() {
        let secret = "SECRET-VALUE";
        let records = [
            prompt(RUN),
            said(json!([
                {"type": "thinking", "thinking": secret},
                {"type": "text", "text": "Reading the gate's log."},
                {"type": "tool_use", "name": "Bash",
                 "input": {"command": secret, "description": "Show the last lines"}},
                {"type": "tool_use", "name": "Bash", "input": {"command": secret}},
                {"type": "tool_use", "name": "mcp__x__create",
                 "input": {"description": secret}},
                {"type": "tool_use", "name": "Read", "input": {"file_path": secret}},
            ])),
            json!({"type": "user", "timestamp": "2026-12-29T01:00:02Z",
                   "message": {"content": [{"type": "tool_result", "content": secret}]}})
            .to_string(),
        ];
        let tool = LineKind::Tool;
        assert_eq!(
            shown(&records),
            [
                (1, LineKind::Text, "Reading the gate's log.".into()),
                (2, tool, "Show the last lines".into()),
                (3, tool, "Bash".into()),
                (4, tool, "mcp__x__create".into()),
                (5, tool, "Read".into()),
            ]
        );
    }

    #[test]
    fn a_codex_call_is_its_tools_name() {
        let item = |payload: Value| {
            json!({"type": "response_item", "timestamp": "2026-12-29T01:00:01Z",
                   "payload": payload})
            .to_string()
        };
        let records = [
            item(json!({"type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": marker(RUN)}]})),
            item(json!({"type": "message", "role": "assistant",
                        "content": [{"type": "output_text", "text": "Reading."}]})),
            item(json!({"type": "function_call", "name": "shell", "arguments": "SECRET"})),
            item(json!({"type": "reasoning", "summary": [{"text": "SECRET"}]})),
            item(json!({"type": "function_call_output", "output": "SECRET"})),
        ];
        assert_eq!(
            shown(&records),
            [
                (1, LineKind::Text, "Reading.".into()),
                (2, LineKind::Tool, "shell".into())
            ]
        );
    }

    /// One transcript, two runs, and an agent that quotes a marker.
    #[test]
    fn a_run_speaks_from_its_own_marker_to_the_next_ones() {
        let text = |t: &str| said(json!([{"type": "text", "text": t}]));
        let records = [
            text("before"),
            prompt(RUN),
            text("mine"),
            text(&marker(NEXT)),
            text("still mine"),
            prompt(RUN),
            prompt(NEXT),
            text("the next one's"),
        ];
        let lines: Vec<String> = all(&records).into_iter().map(|l| l.line).collect();
        assert_eq!(lines, ["mine", &marker(NEXT), "still mine"]);
        let mut reader = RunLines::of(RUN);
        for record in &records[..6] {
            reader.read(record);
        }
        assert!(!reader.over());
        reader.read(&records[6]);
        assert!(reader.over());
    }

    /// The server refuses a line over its limit, one that spans lines and
    /// one that reorders a page, and a refused line stops all after it.
    #[test]
    fn every_line_is_one_the_server_takes() {
        assert_eq!(one_line("a\n\tb\u{1b}[31m  c\r"), Some("a b [31m c".into()));
        assert_eq!(one_line("a\u{202E}b\u{200E}\u{2028}c"), Some("ab c".into()));
        assert_eq!(one_line(" \n\u{200F} "), None);
        let cut = one_line(&"é".repeat(LINE_MAX + 1)).unwrap();
        assert_eq!(cut.chars().count(), LINE_MAX);
    }

    #[test]
    fn an_answer_says_go_on_stop_or_try_again() {
        let of = |status: u16, body: Value| {
            let status = reqwest::StatusCode::from_u16(status).unwrap();
            answer(status, body.to_string().as_bytes())
        };
        assert_eq!(of(200, json!({"held": 4})), Answer::Held(4));
        let missing = json!({"code": "lines-missing", "held": 0});
        assert_eq!(of(409, missing), Answer::Held(0));
        for (status, code) in [(409, "run-not-building"), (422, "line-refused"), (403, "x")] {
            let said = of(status, json!({"code": code, "seq": 3}));
            assert!(matches!(said, Answer::Stop(why) if why.contains(code)));
        }
        assert_eq!(of(502, json!("away")), Answer::Away);
    }

    /// The transcript grows, a record is half written, the server is away
    /// once and is then a new one that holds nothing: every line arrives in
    /// order, and the sender stops when the run no longer builds.
    #[tokio::test(start_paused = true)]
    async fn a_run_is_followed_through_a_lost_server_to_its_end() {
        use std::io::Write;
        use std::sync::Mutex;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("t.jsonl");
        let write = |text: &str| {
            let mut to = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&file)
                .unwrap();
            to.write_all(text.as_bytes()).unwrap();
        };
        let text = |t: &str| said(json!([{"type": "text", "text": t}]));
        write(&format!("{}\n{}\n", prompt(RUN), text("one")));
        let posts = Mutex::new(0);
        let board: Mutex<Vec<String>> = Mutex::default();
        let post = |lines: Vec<Line>| {
            let mut n = posts.lock().unwrap();
            *n += 1;
            let mut board = board.lock().unwrap();
            let said = match *n {
                1 => {
                    let half = text("two");
                    write(&half[..20]);
                    Answer::Away
                }
                3 => {
                    board.clear();
                    Answer::Held(0)
                }
                5 => Answer::Stop("run-not-building".into()),
                n => {
                    assert_eq!(lines[0].seq, board.len() as u64 + 1);
                    board.extend(lines.into_iter().map(|l| l.line));
                    let rest = match n {
                        2 => format!("{}\n", &text("two")[20..]),
                        _ => format!("{}\n", text("three")),
                    };
                    write(&rest);
                    Answer::Held(board.len() as u64)
                }
            };
            std::future::ready(said)
        };
        let why = follow(
            RUN,
            dir.path(),
            || Some(file.clone()),
            None,
            post,
            TICK,
            SILENT_FOR,
        )
        .await;
        assert_eq!(why, "run-not-building");
        assert_eq!(*board.lock().unwrap(), ["one", "two"]);
    }

    /// What the server holds once a sender has stopped, beside why it did.
    /// It held `already` before, and ends the run at the first empty post.
    /// `find` names the run's own file after `vain` looks.
    async fn sent(
        root: &Path,
        already: &[&str],
        (vain, find): (usize, Option<PathBuf>),
        session: Option<&Path>,
    ) -> (Vec<String>, String) {
        let already = already.iter().map(|l| l.to_string()).collect();
        let got: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(already);
        let post = |lines: Vec<Line>| {
            let mut got = got.lock().unwrap();
            let end = lines.is_empty();
            for line in lines {
                // A number the server holds is dropped there without a
                // word, so it must be the same line.
                match got.get(line.seq as usize - 1) {
                    Some(held) => assert_eq!(*held, line.line, "{}", line.seq),
                    None => {
                        assert_eq!(line.seq, got.len() as u64 + 1, "{}", line.line);
                        got.push(line.line);
                    }
                }
            }
            std::future::ready(if end {
                Answer::Stop("run-not-building".into())
            } else {
                Answer::Held(got.len() as u64)
            })
        };
        let looks = std::cell::Cell::new(0);
        let find = || {
            looks.set(looks.get() + 1);
            find.clone().filter(|_| looks.get() > vain)
        };
        let why = follow(RUN, root, find, session, post, TICK, SILENT_FOR).await;
        (got.into_inner().unwrap(), why)
    }

    fn text(t: &str) -> String {
        said(json!([{"type": "text", "text": t}]))
    }

    fn file(at: &Path, records: &[String]) {
        std::fs::write(at, records.join("\n") + "\n").unwrap();
    }

    fn ended(lines: &[&str]) -> (Vec<String>, String) {
        let lines = lines.iter().map(|l| l.to_string()).collect();
        (lines, "run-not-building".to_string())
    }

    /// THE EMPTY STRIP (feedback a4e440f3): a run worked in the main
    /// session has no subagent file, so its session's is read. A run's own
    /// file takes over when it appears, also where the session has gone on
    /// to the next run. A sender started again, by then, gives every line
    /// the number it had.
    #[tokio::test(start_paused = true)]
    async fn a_run_worked_in_the_session_is_read_off_the_sessions_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (session, own) = (root.join("s.jsonl"), root.join("a.jsonl"));
        let mut records = vec![
            text("before the run"),
            prompt(RUN),
            text("in the session"),
            prompt(NEXT),
            text("not its"),
        ];
        file(&session, &records);
        let later = |r: String| r.replace("T01:", "T02:");
        file(&own, &[later(prompt(RUN)), later(text("its own"))]);

        let alone = sent(root, &[], (0, None), Some(&session)).await;
        assert_eq!(alone, ended(&["in the session"]));
        let both = sent(root, &[], (1, Some(own.clone())), Some(&session)).await;
        assert_eq!(both, ended(&["in the session", "its own"]));

        // The session speaks on after the run's own file began, and before
        // the look that finds it.
        records.insert(3, text("a subagent has it").replace("T01:", "T03:"));
        std::fs::remove_file(&session).unwrap();
        file(&session, &records[..3]);
        let speaks = async {
            tokio::time::sleep(TICK + TICK / 2).await;
            file(&session, &records);
        };
        let found = (1, Some(own.clone()));
        let (both, ()) = tokio::join!(sent(root, &[], found, Some(&session)), speaks);
        assert_eq!(both, ended(&["in the session", "its own"]));
        let held = ["in the session"];
        let again = sent(root, &held, (0, Some(own)), Some(&session)).await;
        assert_eq!(again, ended(&["in the session", "its own"]));
        // Nothing to say, and still told that its run has ended.
        assert_eq!(sent(root, &[], (0, None), None).await, ended(&[]));
    }

    /// A SENDER STARTED AGAIN LATE (review d1b5706e F2): the marker and the
    /// first lines are further back than one piece, behind a record longer
    /// than one.
    #[tokio::test(start_paused = true)]
    async fn a_marker_far_back_is_still_the_runs_beginning() {
        let dir = tempfile::tempdir().unwrap();
        let session = dir.path().join("s.jsonl");
        let long = "x".repeat(PIECE as usize + 1);
        let result = json!({"type": "user", "message": {"content": long}}).to_string();
        let records = [
            result.clone(),
            prompt(RUN),
            text("one"),
            result.clone(),
            result,
            text("two"),
        ];
        file(&session, &records);
        for held in [&[][..], &["one"], &["one", "two"]] {
            let all = sent(dir.path(), held, (0, None), Some(&session)).await;
            assert_eq!(all, ended(&["one", "two"]), "{held:?}");
        }
    }

    /// Neither file is read through a link (review d1b5706e F1).
    #[tokio::test(start_paused = true)]
    async fn a_link_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("projects");
        std::fs::create_dir(&root).unwrap();
        let outside = dir.path().join("x");
        std::fs::create_dir(&outside).unwrap();
        file(
            &outside.join("s.jsonl"),
            &[prompt(RUN), text("not to be read")],
        );
        let link = |to: &Path, name: &str| {
            std::os::unix::fs::symlink(to, root.join(name)).unwrap();
        };
        link(&outside.join("s.jsonl"), "s.jsonl");
        link(&outside, "p");
        for path in ["s.jsonl", "p/s.jsonl"].map(|p| root.join(p)) {
            let none = sent(&root, &[], (0, Some(path.clone())), Some(&path)).await;
            assert_eq!(none, ended(&[]), "{}", path.display());
        }
    }

    /// A run nobody ends, and one whose transcript is never found.
    #[tokio::test(start_paused = true)]
    async fn a_silent_run_loses_its_sender() {
        let post = |_: Vec<Line>| std::future::ready(Answer::Away);
        let began = tokio::time::Instant::now();
        let why = follow(RUN, Path::new("/"), || None, None, post, TICK, SILENT_FOR).await;
        assert!(why.contains("nothing was written"), "{why}");
        assert!(began.elapsed() < SILENT_FOR + TICK * 2);
    }
}
