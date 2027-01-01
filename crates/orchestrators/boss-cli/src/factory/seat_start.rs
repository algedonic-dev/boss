//! `boss seat start`: start one published seat that is down, through the
//! boot's own checks (design d7d6420a, D3, D4 and Q1; backlog 318bd6d1).
//!
//! It runs the main checkout's `dev-session.sh --detached --only <seat>`, so the
//! login, twin and identity checks are the boot's and are not written twice.
//! The exit status and the named seat's own output determine the outcome.
//!
//! WHO MAY (Q1, 2026-11-30): without an order, only the agent seated at the
//! company's own station, `algedonic`, and only for a seat that is not switched
//! off. A seat that is off, and a seat with no interactive twin, needs an order
//! David gave for that seat and `"act": "start"`, used once. The twinless seat
//! is the one that carries the drain: nothing on its row would show that its
//! agent already works in tmux `dev`, so the boot's own decision about the
//! drain must name it too.
//!
//! A switch is moved aside before the start and put back unless the seat
//! started, so a refused start leaves the seat as it was. The wait for the
//! boot has a limit (backlog cfc3be96): a boot that never answers, or a verb
//! stopped while it waits, is ended with every shell it started. Only then
//! does the switch come back, and the act is recorded `unknown`, because the
//! seat may have started before that.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use boss_jobs::factory_seats::FactorySeat;
use chrono::SecondsFormat;
use reqwest::Method;
use serde_json::{Value, json};

use super::seat_list::{self, Observed, Process, SeatRow, Switch};
use super::seat_stop::{Order, RECORD_KEY, runs_held};
use crate::dispatch_launch::{Stops, ignored_stops};
use crate::machine_http::MachineClient;
use crate::{session_start, sor_client};

const ACT: &str = "start";

/// How long a start waits for the boot script. Longer than the 300 s the pod
/// gives a boot of every seat, so the script's own limits speak first.
const LAUNCH_LIMIT: Duration = Duration::from_secs(360);

const OLD_LAUNCHER: &str = "REFUSED: the dev checkout's launcher does not support starting one \
     seat. Wait for the dev checkout to fast-forward to the matching launcher; nothing written";

/// The station whose agent holds the recovery grant over the seats below it.
const COMPANY_STATION: &str = "algedonic";

/// How much of the seat's own line the packet keeps. All of it is printed.
const SAID_CHARS: usize = 1_000;

#[derive(clap::Args)]
pub struct Args {
    /// The seat's published name, as `boss seat list` prints it.
    seat: String,
    /// David's order for this seat and this act, used once: the packet that
    /// holds it and its `david_order_` key. Needed unless you are seated at
    /// `algedonic` and the seat is not switched off.
    #[arg(long, value_name = "PACKET/KEY")]
    order: Option<String>,
    /// Why the seat is started. SINGLE-quote it, or use --why-file.
    #[arg(long, required_unless_present = "why_file")]
    why: Option<String>,
    /// The reason, read from this file.
    #[arg(long, conflicts_with = "why")]
    why_file: Option<PathBuf>,
}

pub(super) async fn run(args: Args) -> Result<()> {
    let why =
        crate::prose::text_or_file("--why", "--why-file", args.why, args.why_file.as_deref())?;
    let why = why.trim();
    ensure!(
        !why.is_empty(),
        "--why is empty: a start says why it was run"
    );
    let by = super::signer("PATCH", "/api/jobs/{id}/metadata (the seat_act note)")?;
    let http = sor_client::machine_client()?;
    let home = PathBuf::from(std::env::var_os("HOME").context("REFUSED: HOME is unset")?);
    let root = session_start::dev_root();

    let (seat, row) = seat_list::one(&http, &args.seat).await?;
    is_down(&seat.name, &row)?;
    if seat.interactive_twin.is_none() {
        carries_the_drain(&root, &seat.name)?;
    }
    let now = boss_clock_client::wall_now();
    let order = match (&args.order, needs_an_order(&seat, &row.switch)?) {
        (Some(spelled), _) => Some(Order::read(&http, spelled, &seat.name, ACT, now).await?),
        (None, Some(because)) => bail!(
            "REFUSED: {because}, so starting it needs an order David gave for it (--order \
             <packet>/<key>); nothing written"
        ),
        (None, None) => {
            ensure!(
                seated_at_the_company(&http, &by).await?,
                "REFUSED: {by} is not the agent seated at {COMPANY_STATION}, so starting {} needs \
                 an order David gave for it (--order <packet>/<key>); nothing written",
                seat.name
            );
            None
        }
    };

    // The published CLI can be newer than the dev checkout. Ask the
    // launcher before recording an act, using a form older menus refuse.
    let capability = within(
        LAUNCH_LIMIT,
        session_start::launch(&root, &["--detached", "--seat-start-check"]),
    )
    .await
    .context("REFUSED: the dev checkout's launcher did not answer; nothing written")??;
    ensure!(
        capability.code == 0 && capability.stdout.trim() == "boss-seat-start-v1",
        OLD_LAUNCHER
    );

    let spellings = super::registered(&http, &seat.agent).await?;
    let session = match &row.work_session {
        Observed::Read(session) => session.id.to_string(),
        Observed::Missing => super::record_session(&http, &seat.agent, &spellings).await?,
        Observed::Unread(why) => bail!(
            "REFUSED: the work-session of {} is unread ({why}); nothing written",
            seat.name
        ),
    };
    if let Some(order) = &order {
        order.unused(&http, &spellings).await?;
    }
    let held = runs_held(&http, &spellings).await?;

    let path = seat_list::switch_path(&home, &seat.name);
    let cleared = match &row.switch {
        Switch::Off { .. } => Some(
            std::fs::read_to_string(&path)
                .with_context(|| format!("REFUSED: reading {}", path.display()))?,
        ),
        _ => None,
    };
    let at = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    let note = |outcome: &str, said: &str| {
        json!({ RECORD_KEY: {
            "at": at, "by": by, "act": ACT, "seat": seat.name, "why": why,
            "order": order.as_ref().map(|order| &order.reference), "saw": row.process,
            "cleared_switch": cleared, "outcome": outcome,
            "said": said.chars().take(SAID_CHARS).collect::<String>(), "runs_held": held,
        }})
    };
    super::write_confirmed(&http, &session, &note("writing", ""))
        .await
        .context("REFUSED: the act could not be recorded, so nothing was started")?;

    // From here a stop is an ending this verb carries out: the boot runs in a
    // group of its own, where a Ctrl-C would not reach it.
    let ignored = ignored_stops();
    let mut stops = Stops::listen()?;
    let aside = cleared.is_some().then(|| Aside::take(&path)).transpose();
    let (said, outcome) = match &aside {
        Ok(_) => launched(&root, &seat.name, async {
            tokio::select! {
                () = tokio::time::sleep(LAUNCH_LIMIT) => silent(LAUNCH_LIMIT),
                signal = stopped(async || stops.next().await, &ignored) => format!("this start was stopped by {signal}"),
            }
        }).await,
        Err(e) => (
            format!("the switch could not be moved aside: {e:#}"),
            Outcome::NotStarted,
        ),
    };
    // The switch comes back before anything else can fail.
    let restored = match aside {
        Ok(Some(aside)) if outcome == Outcome::Started => aside.drop_it(),
        Ok(Some(aside)) => aside.put_back(),
        _ => Ok(()),
    };
    let word = outcome.word();
    let recorded = super::write_confirmed(&http, &session, &note(word, &said)).await;

    println!("boss seat start: {} {word}\n  {said}", seat.name);
    restored?;
    recorded.with_context(|| format!("{session} does not hold the outcome `{word}`"))?;
    match outcome {
        Outcome::Started => Ok(()),
        Outcome::NotStarted => bail!("{} was NOT started: {said}", seat.name),
        Outcome::Unknown => bail!("whether {} started is UNKNOWN: {said}", seat.name),
    }
}

/// What a start came to, in the words its record keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    Started,
    NotStarted,
    /// The boot never answered, so nobody saw which it was.
    Unknown,
}

impl Outcome {
    fn word(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::NotStarted => "not_started",
            Self::Unknown => "unknown",
        }
    }
}

/// `work`'s answer, or the words for having waited `limit` for none.
async fn within<T>(limit: Duration, work: impl Future<Output = T>) -> Result<T> {
    tokio::time::timeout(limit, work)
        .await
        .map_err(|_| anyhow::Error::msg(silent(limit)))
}

fn silent(limit: Duration) -> String {
    format!("dev-session.sh said nothing in {} s", limit.as_secs())
}

/// The next stop this process does not ignore.
async fn stopped(mut next: impl AsyncFnMut() -> &'static str, ignored: &[&str]) -> &'static str {
    loop {
        let signal = next().await;
        if !ignored.contains(&signal) {
            return signal;
        }
    }
}

fn is_down(name: &str, row: &SeatRow) -> Result<()> {
    match &row.process {
        Process::Down => Ok(()),
        Process::Running { .. } => bail!("REFUSED: {name} is already running; nothing written"),
        Process::HeldByTwin { twin } => bail!(
            "REFUSED: the agent of {name} works in tmux `{twin}`, and two drains on one agent race \
             for one queue; nothing written"
        ),
        Process::NameTaken | Process::DeadPane => bail!(
            "REFUSED: tmux already has a session `{name}` that is not that seat's loop; nothing \
             written"
        ),
        Process::Unread { why } => bail!(
            "REFUSED: whether {name} runs is unread ({why}); nothing written. Run this in the dev pod."
        ),
    }
}

/// Why this start needs an order whoever runs it, or `None`.
fn needs_an_order(seat: &FactorySeat, switch: &Switch) -> Result<Option<String>> {
    let name = &seat.name;
    match switch {
        Switch::Unread { why } => {
            bail!("REFUSED: the switch of {name} is unread ({why}); nothing written")
        }
        Switch::Off { by, .. } => Ok(Some(format!("{name} is switched off by {by}"))),
        Switch::Wanted if seat.interactive_twin.is_none() => {
            Ok(Some(format!("{name} is the seat that carries the drain")))
        }
        Switch::Wanted => Ok(None),
    }
}

/// The boot decides once whether the drain runs in tmux `dev` or in a seat,
/// and writes the seat's name here when it is the seat.
fn carries_the_drain(root: &Path, name: &str) -> Result<()> {
    let path = root.join("drain-seat");
    let holds = std::fs::read_to_string(&path)
        .with_context(|| format!("REFUSED: reading {}; nothing written", path.display()))?;
    ensure!(
        holds.trim() == name,
        "REFUSED: {} says {:?}, not {name}: this boot left the drain in tmux `dev`, and two drains \
         on one agent race for one queue; nothing written",
        path.display(),
        holds.trim()
    );
    Ok(())
}

async fn seated_at_the_company(http: &MachineClient, by: &str) -> Result<bool> {
    let agents = sor_client::api(http, Method::GET, "/api/agents", None)
        .await?
        .context("the agents registry (GET /api/agents) answered no body")?;
    seated(&agents, by)
}

fn seated(agents: &Value, by: &str) -> Result<bool> {
    let names = |value: &Value, wanted: &str| {
        value
            .as_array()
            .is_some_and(|all| all.iter().any(|one| one == wanted))
    };
    let rows = agents["data"]
        .as_array()
        .context("REFUSED: the agents registry answered no list; nothing written")?;
    Ok(rows
        .iter()
        .filter(|row| row["id"] == by || names(&row["aliases"], by))
        .any(|row| names(&row["stations"], COMPANY_STATION)))
}

/// What the boot said of this seat, and whether it started it. `ended` ends
/// the wait, and its words say why.
async fn launched(
    root: &Path,
    name: &str,
    ended: impl Future<Output = String>,
) -> (String, Outcome) {
    // Even if the checkout changes after the capability read, older
    // launchers refuse an unknown --detached option before starting.
    let start = ["--detached", "--only", name];
    match session_start::launch_until(root, &start, ended).await {
        Ok(Ok(run)) => {
            let (said, started) = judge(name, run.code, &run.stdout, &run.stderr);
            let outcome = if started {
                Outcome::Started
            } else {
                Outcome::NotStarted
            };
            (said, outcome)
        }
        Ok(Err(why)) => (
            format!(
                "{why}, and the boot was ended; read `boss seat list` before starting {name} again"
            ),
            Outcome::Unknown,
        ),
        Err(e) => (format!("{e:#}"), Outcome::NotStarted),
    }
}

/// The seat's LAST line decides: a start that waited for the registry says
/// `waiting` first.
fn judge(name: &str, code: i32, stdout: &str, stderr: &str) -> (String, bool) {
    let mine = format!("seat {name}: ");
    if let Some(line) = stdout
        .lines()
        .find(|line| line.starts_with("seat ") && !line.starts_with(&mine))
    {
        return (
            format!("starting {name} returned an unexpected seat line: {line}"),
            false,
        );
    }
    match stdout
        .lines()
        .rev()
        .find(|line| line.starts_with(&mine) && code == 0)
    {
        Some(line) => (line.to_owned(), line[mine.len()..].starts_with("started ")),
        None => (
            format!(
                "dev-session.sh exited {code} and said nothing of {name}: {} {}",
                stdout.trim(),
                stderr.trim()
            ),
            false,
        ),
    }
}

/// A seat's switch, held out of the way of the boot while it starts.
struct Aside {
    path: PathBuf,
    held: PathBuf,
}

impl Aside {
    fn take(path: &Path) -> Result<Self> {
        let dir = path.parent().context("the switch has no directory")?;
        let held = dir.join(format!(".{}.aside", uuid::Uuid::new_v4()));
        std::fs::rename(path, &held).with_context(|| format!("moving {}", path.display()))?;
        Ok(Self {
            path: path.to_owned(),
            held,
        })
    }

    /// The link fails on a switch another hand wrote meanwhile, which stands.
    fn put_back(self) -> Result<()> {
        match std::fs::hard_link(&self.held, &self.path) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
                return Err(e).with_context(|| {
                    format!(
                        "THE SEAT IS NO LONGER SWITCHED OFF: {} could not be put back; its content \
                         is in {}",
                        self.path.display(),
                        self.held.display()
                    )
                });
            }
            _ => {}
        }
        self.drop_it()
    }

    fn drop_it(self) -> Result<()> {
        std::fs::remove_file(&self.held)
            .with_context(|| format!("{} is left behind", self.held.display()))
    }
}

#[cfg(test)]
mod tests;
