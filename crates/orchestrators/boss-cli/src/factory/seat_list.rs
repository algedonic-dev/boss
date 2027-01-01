//! Pod-local observation of published factory seats (design d7d6420a, D1).

use std::collections::BTreeSet;
use std::io::{ErrorKind, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use boss_jobs::factory_seats::FactorySeat;
use serde::Serialize;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::process::Command;

use super::{main_checkout, published_seats};
use crate::{session_window, sor_client};

const INTERACTIVE: &[&str] = &[
    "codex",
    "claude-b",
    "dev",
    "gemini",
    "shell",
    "cockpit-agent",
];
const LOCAL_READ_LIMIT: u64 = 16 * 1024;

#[derive(clap::Subcommand)]
pub enum Action {
    /// Read factory seats and interactive sessions from this dev pod.
    List {
        /// Emit the seat rows as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Switch a seat off, so its own loop ends it before its next turn. Needs
    /// David's order for that seat. No turn is cut and no signal is sent.
    Stop(super::seat_stop::Args),
    /// Start one seat that is down, through the boot's own checks. Needs David's
    /// order when the seat is switched off, when it carries the drain, or when
    /// you are not the agent seated at `algedonic`.
    Start(super::seat_start::Args),
}

pub(crate) async fn dispatch(action: Action) -> Result<()> {
    let json = match action {
        Action::List { json } => json,
        Action::Stop(args) => return super::seat_stop::run(args).await,
        Action::Start(args) => return super::seat_start::run(args).await,
    };
    let http = sor_client::machine_client()?;
    let base = sor_client::jobs_base()?;
    let (revision, sessions, tmux) = tokio::join!(
        published_seats::read_revision(&http, &base),
        session_window::open_sessions(&http),
        tmux_sessions("tmux"),
    );
    let (revision, _) = revision
        .context("published factory seats unread")?
        .context("no factory seat revision is published")?;
    let root = main_checkout(std::env::var_os("BOSS_DEV_ROOT"));
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let default = revision.default_seat();
    let mut interactive = INTERACTIVE.iter().copied().collect::<BTreeSet<_>>();
    let mut rows = Vec::new();
    let seats = std::iter::once(default)
        .chain(revision.seats().iter().filter(|seat| seat.id != default.id));
    for seat in seats {
        interactive.extend(seat.interactive_twin.as_deref());
        rows.push(
            SeatRow::read(
                seat,
                seat.id == default.id,
                &root,
                home.as_deref(),
                &tmux,
                &sessions,
            )
            .await,
        );
    }
    let interactive = interactive
        .into_iter()
        .filter(|name| !rows.iter().any(|row| row.name == *name))
        .map(|name| InteractiveRow {
            name,
            presence: match &tmux {
                Ok(sessions) if sessions.contains(name) => "present",
                Ok(_) => "absent",
                Err(_) => "unread",
            },
        })
        .collect();
    let listing = Listing {
        seats: rows,
        interactive,
        tmux_error: tmux.err().map(|e| e.to_string()),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&listing)?);
    } else {
        for row in &listing.seats {
            print!("{}  ", row.name);
            match &row.switch {
                Switch::Wanted => print!("wanted"),
                Switch::Off { by, why } => {
                    print!("off (by {by:?}");
                    if let Some(why) = why {
                        print!(", {why:?}");
                    }
                    print!(")");
                    if matches!(row.process, Process::Running { .. }) {
                        print!("  stopping");
                    }
                }
                Switch::Unread { why } => print!("switch unread ({why})"),
            }
            match &row.process {
                Process::Running { phase, .. } => {
                    println!("  running, {}", phase.text(|phase| (*phase).to_owned()))
                }
                Process::Down => println!("  down"),
                Process::HeldByTwin { twin } => println!("  held by {twin}"),
                Process::NameTaken => println!("  name taken by something else"),
                Process::DeadPane => println!("  dead pane"),
                Process::Unread { why } => println!("  pane unread ({why})"),
            }
            println!("  local beat  {}", row.local_beat.text(Beat::text));
            println!(
                "  work-session  {}",
                row.work_session
                    .text(|session| format!("{}  {}", session.id, session.beat.text()))
            );
            println!(
                "  last loop line  {}",
                row.last_loop_line.text(|line| format!("{line:?}"))
            );
        }
        for row in &listing.interactive {
            println!("{}  interactive  {}", row.name, row.presence);
        }
    }
    Ok(())
}

#[derive(Serialize)]
struct Listing<'a> {
    seats: Vec<SeatRow>,
    interactive: Vec<InteractiveRow<'a>>,
    tmux_error: Option<String>,
}

#[derive(Serialize)]
struct InteractiveRow<'a> {
    name: &'a str,
    presence: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub(super) enum Switch {
    Wanted,
    Off { by: String, why: Option<String> },
    Unread { why: String },
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub(super) enum Process {
    Running {
        pid: u32,
        phase: Observed<&'static str>,
    },
    Down,
    HeldByTwin {
        twin: String,
    },
    NameTaken,
    DeadPane,
    Unread {
        why: String,
    },
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", content = "value", rename_all = "kebab-case")]
pub(super) enum Observed<T> {
    Read(T),
    Missing,
    Unread(String),
}

impl<T> Observed<T> {
    pub(super) fn text(&self, show: impl FnOnce(&T) -> String) -> String {
        match self {
            Self::Read(value) => show(value),
            Self::Missing => "none".into(),
            Self::Unread(why) => format!("unread ({why})"),
        }
    }
}

#[derive(Debug, Serialize)]
pub(super) struct Beat {
    turn: u64,
    phase: String,
    pub(super) at: Option<chrono::DateTime<chrono::Utc>>,
    /// The running loop reads its off switch. One older than that says nothing.
    pub(super) reads_switch: bool,
}

impl Beat {
    fn text(&self) -> String {
        match self.at {
            Some(at) => format!("turn {} {:?} at {at}", self.turn, self.phase),
            None => format!("turn {} {:?}", self.turn, self.phase),
        }
    }

    pub(super) fn read(turn: &Value, name: &str) -> Result<Self> {
        ensure!(
            turn["seat"].as_str() == Some(name),
            "beat names another seat"
        );
        Ok(Self {
            turn: turn["turn"].as_u64().context("beat has no turn number")?,
            phase: turn["phase"]
                .as_str()
                .context("beat has no phase")?
                .to_owned(),
            at: serde_json::from_value(turn["at"].clone()).context("invalid beat time")?,
            reads_switch: turn["reads_switch"].as_bool().unwrap_or(false),
        })
    }
}

#[derive(Debug, Serialize)]
pub(super) struct WorkSession {
    pub(super) id: uuid::Uuid,
    beat: Beat,
}

#[derive(Serialize)]
pub(super) struct SeatRow {
    name: String,
    pub(super) switch: Switch,
    pub(super) process: Process,
    pub(super) local_beat: Observed<Beat>,
    last_loop_line: Observed<String>,
    pub(super) work_session: Observed<WorkSession>,
}

impl SeatRow {
    async fn read(
        seat: &FactorySeat,
        default: bool,
        root: &Path,
        home: Option<&Path>,
        tmux: &Result<BTreeSet<String>>,
        sessions: &Result<Vec<Value>>,
    ) -> Self {
        let name = &seat.name;
        let switch = match home {
            Some(home) => read_switch(&switch_path(home, name)).await,
            None => Switch::Unread {
                why: "HOME is unset".into(),
            },
        };
        let process = match tmux {
            Ok(sessions) if sessions.contains(name) => {
                let command = loop_command(root, name, default);
                observe_pane("tmux", name, &command)
                    .await
                    .unwrap_or_else(|e| Process::Unread { why: e.to_string() })
            }
            Ok(sessions) => absent_seat(seat.interactive_twin.as_deref(), sessions),
            Err(e) => Process::Unread { why: e.to_string() },
        };
        let local = local_records(home, name, default).await;
        Self {
            name: name.clone(),
            switch,
            process,
            local_beat: local.0,
            last_loop_line: local.1,
            work_session: work_session(sessions, name),
        }
    }
}

/// The file whose presence switches `name` off. Its loop and the boot read it.
pub(super) fn switch_path(home: &Path, name: &str) -> PathBuf {
    home.join(".config/boss/seat-off").join(name)
}

/// One published seat and what this pod shows of it.
pub(super) async fn one(
    http: &crate::machine_http::MachineClient,
    name: &str,
) -> Result<(FactorySeat, SeatRow)> {
    let base = sor_client::jobs_base()?;
    let (revision, sessions, tmux) = tokio::join!(
        published_seats::read_revision(http, &base),
        session_window::open_sessions(http),
        tmux_sessions("tmux"),
    );
    let (revision, _) = revision
        .context("published factory seats unread")?
        .context("no factory seat revision is published")?;
    let default = revision.default_seat().id;
    let seat = revision
        .seats()
        .iter()
        .find(|seat| seat.name == name)
        .with_context(|| {
            let names: Vec<_> = revision.seats().iter().map(|s| s.name.as_str()).collect();
            format!(
                "REFUSED: no published seat is named {name:?}; they are {}",
                names.join(", ")
            )
        })?;
    let root = main_checkout(std::env::var_os("BOSS_DEV_ROOT"));
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let row = SeatRow::read(
        seat,
        seat.id == default,
        &root,
        home.as_deref(),
        &tmux,
        &sessions,
    )
    .await;
    Ok((seat.clone(), row))
}

fn loop_command(root: &Path, name: &str, default: bool) -> String {
    let command = root.join("infra/dev/factory-loop.sh").display().to_string();
    if default {
        command
    } else {
        format!("{command} {name}")
    }
}

fn absent_seat(twin: Option<&str>, sessions: &BTreeSet<String>) -> Process {
    match twin.filter(|twin| sessions.contains(*twin)) {
        Some(twin) => Process::HeldByTwin {
            twin: twin.to_owned(),
        },
        None => Process::Down,
    }
}

async fn output(bin: &str, args: &[&str]) -> Result<std::process::Output> {
    let mut command = Command::new(bin);
    command.args(args).kill_on_drop(true);
    tokio::time::timeout(Duration::from_secs(5), command.output())
        .await
        .with_context(|| format!("{bin} read timed out"))?
        .with_context(|| format!("could not run {bin}"))
}

async fn tmux_sessions(tmux: &str) -> Result<BTreeSet<String>> {
    let result = output(tmux, &["list-sessions", "-F", "#{session_name}"]).await?;
    ensure!(
        result.status.success(),
        "tmux list-sessions failed ({})",
        result.status
    );
    Ok(String::from_utf8(result.stdout)?
        .lines()
        .map(str::to_owned)
        .collect())
}

async fn observe_pane(tmux: &str, name: &str, expected: &str) -> Result<Process> {
    let target = format!("={name}:");
    // tmux writes a control character as `_` to a client it does not take for
    // UTF-8, which is any client outside tmux: a tab here read every pane as
    // unread on the live pod (2026-12-31).
    let format = "#{pane_dead} #{pane_pid} #{pane_start_command}";
    let result = output(tmux, &["list-panes", "-t", &target, "-F", format]).await?;
    ensure!(
        result.status.success(),
        "tmux list-panes failed ({})",
        result.status
    );
    let stdout = std::str::from_utf8(&result.stdout)?;
    let first = stdout.lines().next().context("tmux returned no pane")?;
    match pane(first, expected)? {
        Pane::Dead => Ok(Process::DeadPane),
        Pane::Other => Ok(Process::NameTaken),
        Pane::Loop(pid) => Ok(Process::Running {
            pid,
            phase: turn_phase(pid)
                .await
                .map_or_else(|e| Observed::Unread(e.to_string()), Observed::Read),
        }),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Pane {
    Dead,
    Other,
    Loop(u32),
}

fn pane(line: &str, expected: &str) -> Result<Pane> {
    let mut fields = line.splitn(3, ' ');
    let dead = fields.next();
    let pid = fields.next().and_then(|value| value.parse::<u32>().ok());
    let command = fields
        .next()
        .context("tmux returned no start command field")?;
    let command = command
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(command);
    match dead {
        Some("1") => Ok(Pane::Dead),
        Some("0") if command == expected => pid
            .filter(|p| *p > 0)
            .map(Pane::Loop)
            .context("tmux returned no live pane pid"),
        Some("0") if !command.is_empty() => Ok(Pane::Other),
        _ => bail!("tmux did not describe the pane"),
    }
}

async fn turn_phase(pid: u32) -> Result<&'static str> {
    let stat = format!("/proc/{pid}/stat");
    let before = process_start(&stat).await?;
    let result = output("ps", &["-o", "comm=", "--ppid", &pid.to_string()]).await?;
    let after = process_start(&stat).await?;
    ensure!(
        before == after,
        "pane pid changed while reading its children"
    );
    let children = std::str::from_utf8(&result.stdout)?;
    if result.status.success() {
        return Ok(if children.lines().any(|name| name.trim() == "timeout") {
            "in-turn"
        } else {
            "between-turns"
        });
    }
    // procps returns 1 for an empty selection, as well as for a failed read.
    ensure!(
        result.status.code() == Some(1) && children.trim().is_empty() && result.stderr.is_empty(),
        "ps could not read the pane's children ({})",
        result.status
    );
    Ok("between-turns")
}

async fn process_start(path: &str) -> Result<u64> {
    stat_field(path, 19)
        .await
        .context("pane process start time unread")
}

/// One number of a `/proc/<pid>/stat`, counted after the command name.
async fn stat_field(path: &str, nth: usize) -> Result<u64> {
    tokio::fs::read_to_string(path)
        .await?
        .rsplit_once(") ")
        .and_then(|(_, fields)| fields.split_whitespace().nth(nth))
        .and_then(|field| field.parse().ok())
        .with_context(|| format!("{path} holds no such field"))
}

pub(super) async fn parent(pid: u32) -> Result<u32> {
    Ok(stat_field(&format!("/proc/{pid}/stat"), 1)
        .await?
        .try_into()?)
}

/// How many seconds `pid` has run.
pub(super) async fn process_age(pid: u32) -> Result<u64> {
    let result = output("ps", &["-o", "etimes=", "-p", &pid.to_string()]).await?;
    std::str::from_utf8(&result.stdout)?
        .trim()
        .parse()
        .context("ps gave no age")
}

async fn read_switch(path: &Path) -> Switch {
    match read_file(path, false).await {
        Ok(Some(bytes)) => {
            let document: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            Switch::Off {
                by: document["by"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("platform owner (legacy switch)")
                    .into(),
                why: document["why"].as_str().map(str::to_owned),
            }
        }
        Ok(None) => Switch::Wanted,
        Err(e) => Switch::Unread { why: e.to_string() },
    }
}

async fn local_records(
    home: Option<&Path>,
    name: &str,
    default: bool,
) -> (Observed<Beat>, Observed<String>) {
    let Some(home) = home else {
        return (
            Observed::Unread("HOME is unset".into()),
            Observed::Unread("HOME is unset".into()),
        );
    };
    let log = if default {
        "factory-loop.log".into()
    } else {
        format!("factory-loop-{name}.log")
    };
    let state = home.join(".local/state/boss");
    let beat = state.join(format!("{log}.beat.json"));
    let log = state.join(log);
    let (beat, log) = tokio::join!(read_file(&beat, false), read_file(&log, true));
    let beat = beat.and_then(|bytes| {
        bytes
            .map(|bytes| {
                let document =
                    serde_json::from_slice::<Value>(&bytes).context("invalid local beat JSON")?;
                Beat::read(&document["factory_turn"], name)
            })
            .transpose()
    });
    // The file also carries CLI output. Only expose supervisor lines.
    let last_line = log.map(|bytes| {
        bytes.and_then(|bytes| {
            let text = String::from_utf8_lossy(&bytes);
            let (complete, _) = text.rsplit_once('\n')?;
            complete
                .lines()
                .rev()
                .find(|line| {
                    line.strip_prefix("factory-loop ")
                        .and_then(|tail| tail.split_whitespace().next())
                        .and_then(|stamp| stamp.strip_suffix(':'))
                        .is_some_and(|timestamp| {
                            chrono::DateTime::parse_from_rfc3339(timestamp).is_ok()
                        })
                })
                .map(|line| line.chars().take(512).collect())
        })
    });
    (observed(beat), observed(last_line))
}

async fn read_file(path: &Path, tail: bool) -> Result<Option<Vec<u8>>> {
    let mut file = match tokio::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .await
    {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        result => result.with_context(|| format!("could not read {}", path.display()))?,
    };
    let metadata = file.metadata().await?;
    ensure!(
        metadata.is_file(),
        "{} is not a regular file",
        path.display()
    );
    if tail && metadata.len() > LOCAL_READ_LIMIT {
        file.seek(SeekFrom::End(-(LOCAL_READ_LIMIT as i64))).await?;
    }
    let mut bytes = Vec::new();
    file.take(LOCAL_READ_LIMIT + 1)
        .read_to_end(&mut bytes)
        .await?;
    ensure!(
        tail || bytes.len() as u64 <= LOCAL_READ_LIMIT,
        "{} exceeded the read limit",
        path.display()
    );
    Ok(Some(bytes))
}

fn work_session(sessions: &Result<Vec<Value>>, name: &str) -> Observed<WorkSession> {
    observed(
        sessions
            .as_ref()
            .map_err(|e| anyhow!("work-sessions unread: {e}"))
            .and_then(|sessions| {
                let mut matching = sessions
                    .iter()
                    .filter(|row| row["metadata"]["factory_turn"]["seat"].as_str() == Some(name));
                let Some(row) = matching.next() else {
                    return Ok(None);
                };
                ensure!(
                    matching.next().is_none(),
                    "multiple open work-sessions name {name}"
                );
                Ok(Some(WorkSession {
                    id: serde_json::from_value(row["id"].clone())
                        .context("invalid work-session id")?,
                    beat: Beat::read(&row["metadata"]["factory_turn"], name)?,
                }))
            }),
    )
}

fn observed<T>(result: Result<Option<T>>) -> Observed<T> {
    match result {
        Ok(Some(value)) => Observed::Read(value),
        Ok(None) => Observed::Missing,
        Err(e) => Observed::Unread(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn tmux_failure_is_unread_and_a_foreign_pane_is_name_taken() {
        let scratch = boss_testing::scratch_dir("seat-list-tmux");
        let path = scratch.join("tmux");
        boss_testing::write_exec(
            &path,
            "#!/bin/sh\ncase \"$1\" in\nlist-sessions) exit 1;;\nlist-panes) [ \"$3\" = '=claude-factory:' ] || exit 2; printf '0 12 bash\\n';;\n*) exit 99;;\nesac\n",
        );
        let path = path.to_str().unwrap();
        assert!(tmux_sessions(path).await.is_err());
        assert_eq!(
            observe_pane(
                path,
                "claude-factory",
                "/work/boss/infra/dev/factory-loop.sh claude-factory"
            )
            .await
            .unwrap(),
            Process::NameTaken
        );
        assert!(
            observe_pane(path, "claude", "/work/boss/infra/dev/factory-loop.sh")
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn local_beat_stays_separate_and_cli_output_is_not_a_loop_line() {
        let scratch = boss_testing::scratch_dir("seat-list-records");
        let state = scratch.join(".local/state/boss");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(
            state.join("factory-loop.log"),
            "factory-loop 2026-12-30T00:00:00Z: turn ended\nturn output\n",
        )
        .unwrap();
        std::fs::write(
            state.join("factory-loop.log.beat.json"),
            r#"{"factory_turn":{"seat":"codex-factory","turn":7,"phase":"end"}}"#,
        )
        .unwrap();
        let (beat, log) = local_records(Some(&scratch), "codex-factory", true).await;
        assert!(matches!(beat, Observed::Read(beat) if beat.turn == 7));
        assert_eq!(
            log,
            Observed::Read("factory-loop 2026-12-30T00:00:00Z: turn ended".into())
        );
        let (beat, log) = local_records(Some(&scratch), "other-factory", false).await;
        assert!(matches!(beat, Observed::Missing));
        assert_eq!(log, Observed::Missing);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn switch_reader_reports_legacy_and_attributed_off_and_refuses_links() {
        let scratch = boss_testing::scratch_dir("seat-list-switch");
        let path = scratch.join("switch");
        assert!(matches!(read_switch(&path).await, Switch::Wanted));
        std::fs::write(&path, "").unwrap();
        assert!(
            matches!(read_switch(&path).await, Switch::Off { by, why: None } if by == "platform owner (legacy switch)")
        );
        std::fs::write(
            &path,
            r#"{"by":"agent-claude","why":"ordered maintenance"}"#,
        )
        .unwrap();
        assert!(
            matches!(read_switch(&path).await, Switch::Off { by, why: Some(why) } if by == "agent-claude" && why == "ordered maintenance")
        );
        let link = scratch.join("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(matches!(read_switch(&link).await, Switch::Unread { .. }));
    }

    #[test]
    fn the_seat_name_alone_proves_no_loop() {
        let expected = "/work/boss/infra/dev/factory-loop.sh claude-factory";
        assert_eq!(pane("0 12 bash", expected).unwrap(), Pane::Other);
        assert_eq!(pane("1 12 ", expected).unwrap(), Pane::Dead);
        assert!(pane("0 12 ", expected).is_err());
        assert_eq!(
            pane(&format!("0 12 \"{expected}\""), expected).unwrap(),
            Pane::Loop(12)
        );
        assert!(pane(&format!("0 0 {expected}"), expected).is_err());
    }

    #[test]
    fn only_a_seen_twin_holds_the_seat() {
        let sessions = BTreeSet::from(["codex".into()]);
        assert_eq!(
            absent_seat(Some("codex"), &sessions),
            Process::HeldByTwin {
                twin: "codex".into()
            }
        );
        assert_eq!(absent_seat(Some("claude-b"), &sessions), Process::Down);
    }

    #[test]
    fn pane_and_beat_observation_match_the_launcher_and_loop() {
        let root = boss_testing::repo_root();
        let launcher = std::fs::read_to_string(root.join("infra/dev/dev-session.sh")).unwrap();
        let loop_source = std::fs::read_to_string(root.join("infra/dev/factory-loop.sh")).unwrap();
        assert!(launcher.contains(r#"local -a cmd=("$root/boss/infra/dev/factory-loop.sh")"#));
        assert!(launcher.contains(r#"[ "$seat" = "$first" ] || cmd+=("$seat")"#));
        assert_eq!(
            loop_command(Path::new("/work/boss"), "codex-factory", true),
            "/work/boss/infra/dev/factory-loop.sh"
        );
        assert_eq!(
            loop_command(Path::new("/work/boss"), "claude-factory", false),
            "/work/boss/infra/dev/factory-loop.sh claude-factory"
        );
        assert!(loop_source.contains(
            r#"log=${FACTORY_LOG:-$HOME/.local/state/boss/factory-loop${seat:+-$seat}.log}"#
        ));
        assert!(loop_source.contains("beat_body=$log.beat.json"));
        assert!(loop_source.contains("say() { printf 'factory-loop %s: %s\\n'"));
        assert!(loop_source.contains("seat_switch=$HOME/.config/boss/seat-off/$seat_name\n"));
        assert!(loop_source.contains("reads_switch: true"));
    }

    #[test]
    fn work_session_uses_exact_seat_and_reports_ambiguous_or_failed_reads() {
        let row = serde_json::json!({"id":"ecff78a1-8b7c-41f2-ba29-840a1022178c","metadata":{"factory_turn":{"seat":"codex-factory","turn":3,"phase":"end"}}});
        assert!(
            matches!(work_session(&Ok(vec![row.clone()]), "codex-factory"), Observed::Read(session) if session.beat.turn == 3)
        );
        assert!(matches!(
            work_session(&Ok(vec![row.clone()]), "codex"),
            Observed::Missing
        ));
        assert!(matches!(
            work_session(&Ok(vec![row.clone(), row]), "codex-factory"),
            Observed::Unread(_)
        ));
        assert!(matches!(
            work_session(&Err(anyhow!("offline")), "codex-factory"),
            Observed::Unread(_)
        ));
    }
}
