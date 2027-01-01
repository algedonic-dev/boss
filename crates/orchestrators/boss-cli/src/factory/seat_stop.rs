//! `boss seat stop`: switch one seat off, so its own loop ends it between
//! turns (design d7d6420a, D2, D4 and Q1; backlog 318bd6d1).
//!
//! No signal is sent. The verb writes the file the loop reads at the top of
//! every pass, so a turn in flight finishes first. A running loop too old to
//! read that file is refused, because a file it ignores only looks like a stop.
//!
//! WHO MAY: David decided (Q1, 2026-11-30) that every stop names an order he
//! gave for that seat and that act, used once, and that nobody stops the seat
//! they run in. An order is a `david_order_` key whose value is an object:
//! `{"at": …, "by": …, "seat": "<seat>", "act": "stop", "text": …}`. The two
//! fields are compared, never the prose: "do not stop codex-factory" holds the
//! same words as an order to stop it. This records an act and refuses a
//! mistaken one. It is not authentication, since agents relay the orders.
//!
//! THE RECORD is one key, `seat_act`, on the seat's work-session. It is
//! written before the switch and again with the outcome.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use boss_jobs::factory_seats::FactorySeat;
use chrono::{DateTime, SecondsFormat, Utc};
use reqwest::Method;
use serde_json::{Value, json};

use super::seat_list::{self, Beat, Observed, Process, SeatRow, Switch};
use crate::machine_http::MachineClient;
use crate::{session_window, sor_client};

/// The record's one key. The silent-factory rule ignores it: the cockpit
/// signs as the same agent as a seat, and its note is not that seat speaking.
pub(crate) const RECORD_KEY: &str = "seat_act";

const ACT: &str = "stop";

/// The loop's own bounds (`turn_timeout`, and the last rung of `backoff`),
/// held equal to infra/dev/factory-loop.sh by a test.
const TURN_SECONDS: u64 = 7_200;
const LONGEST_WAIT_SECONDS: u64 = 1_800;

/// How many of a session's newest events one read asks for. A codex event
/// carries the whole session, about 540 kB on 2026-12-31.
const EVENT_WINDOW: usize = 250;

#[derive(clap::Args)]
pub struct Args {
    /// The seat's published name, as `boss seat list` prints it.
    seat: String,
    /// David's order for this seat and this act, used once: the packet that
    /// holds it and its `david_order_` key.
    #[arg(long, value_name = "PACKET/KEY")]
    order: String,
    /// Why the seat is stopped. SINGLE-quote it, or use --why-file.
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
        "--why is empty: a stop says why it was run"
    );
    let by = super::signer("PATCH", "/api/jobs/{id}/metadata (the seat_act note)")?;
    let http = sor_client::machine_client()?;
    let home = PathBuf::from(std::env::var_os("HOME").context("REFUSED: HOME is unset")?);

    let (seat, row) = seat_list::one(&http, &args.seat).await?;
    let now = boss_clock_client::wall_now();
    let stopping = judge(&seat, &row, now).await?;
    let order = Order::read(&http, &args.order, &seat.name, ACT, now).await?;

    let spellings = super::registered(&http, &seat.agent).await?;
    let session = match &row.work_session {
        Observed::Read(session) => session.id.to_string(),
        Observed::Missing => super::record_session(&http, &seat.agent, &spellings).await?,
        Observed::Unread(why) => bail!(
            "REFUSED: the work-session of {} is unread ({why}); nothing written",
            seat.name
        ),
    };
    order.unused(&http, &spellings).await?;
    let held = runs_held(&http, &spellings).await?;

    let at = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    let note = |outcome: &str| {
        json!({ RECORD_KEY: {
            "at": at, "by": by, "act": ACT, "seat": seat.name, "why": why,
            "order": order.reference, "saw": row.process, "outcome": outcome,
            "runs_held": held,
        }})
    };
    super::write_confirmed(&http, &session, &note("writing"))
        .await
        .context("REFUSED: the act could not be recorded, so the switch was not written")?;

    let switch = json!({"at": at, "by": by, "why": why, "order": order.reference});
    let path = seat_list::switch_path(&home, &seat.name);
    if let Err(e) = write_switch(&path, &switch) {
        let recorded = super::write_confirmed(&http, &session, &note("failed")).await;
        return Err(match recorded {
            Ok(()) => e.context(format!("{} was NOT stopped", seat.name)),
            Err(dark) => e.context(format!(
                "{} was NOT stopped, and {session} still says `writing`: {dark:#}",
                seat.name
            )),
        });
    }
    let outcome = if stopping { "requested" } else { "off" };
    let recorded = super::write_confirmed(&http, &session, &note(outcome)).await;

    println!(
        "boss seat stop: {} {outcome} ({})",
        seat.name,
        path.display()
    );
    if stopping {
        println!(
            "  its loop ends it before the next turn: the turn in flight may take up to \
             {TURN_SECONDS} s, then the wait after it, {} s or up to {LONGEST_WAIT_SECONDS} s \
             after failed turns. `boss seat list` says stopping until it is gone.",
            seat.pause_seconds
        );
    }
    if held.is_empty() {
        println!("  no open run is claimed by {}", seat.agent);
    } else {
        println!(
            "  left as they are, {} open run(s) claimed by {}: {}",
            held.len(),
            seat.agent,
            held.join(", ")
        );
    }
    recorded.with_context(|| {
        format!("the switch IS written and {session} does not hold the outcome `{outcome}`")
    })
}

/// Whether the seat is running and so has a turn boundary to wait for.
/// Every state in which a switch would not do what it says is refused.
async fn judge(seat: &FactorySeat, row: &SeatRow, now: DateTime<Utc>) -> Result<bool> {
    let name = &seat.name;
    match &row.switch {
        Switch::Wanted => {}
        Switch::Off { by, .. } => {
            bail!("REFUSED: {name} is already switched off by {by}; nothing written")
        }
        Switch::Unread { why } => {
            bail!("REFUSED: the switch of {name} is unread ({why}); nothing written")
        }
    }
    let pid = match &row.process {
        Process::Down | Process::HeldByTwin { .. } | Process::DeadPane => return Ok(false),
        Process::Running { pid, .. } => *pid,
        Process::NameTaken => bail!(
            "REFUSED: tmux `{name}` runs something other than that seat's loop; nothing written"
        ),
        Process::Unread { why } => bail!(
            "REFUSED: whether {name} runs is unread ({why}); nothing written. Run this in the dev pod."
        ),
    };
    ensure!(
        !runs_under(pid)
            .await
            .context("REFUSED: which seat this command runs in is unread; nothing written")?,
        "REFUSED: this command runs inside {name}, and nobody stops the seat they run in; \
         nothing written"
    );
    let age = seat_list::process_age(pid).await.with_context(|| {
        format!("REFUSED: how long the loop of {name} has run is unread; nothing written")
    })?;
    reads_its_switch(name, &row.local_beat, now, age)?;
    Ok(true)
}

/// The loop runs the code it started with, so its own beat, written since it
/// started, is what says it reads the switch.
fn reads_its_switch(name: &str, beat: &Observed<Beat>, now: DateTime<Utc>, age: u64) -> Result<()> {
    let ran = format!("{}h {:02}m", age / 3600, age % 3600 / 60);
    let beat = match beat {
        Observed::Read(beat) => beat,
        Observed::Missing | Observed::Unread(_) => bail!(
            "REFUSED: the loop of {name} has run for {ran} and its local beat is {}; nothing \
             written",
            beat.text(|_| String::new())
        ),
    };
    // A beat left by an earlier loop says nothing about this one. The age and
    // the beat are both cut to whole seconds, so allow for the two cuts.
    let started = now - chrono::TimeDelta::seconds(i64::try_from(age)? + 2);
    ensure!(
        beat.at.is_some_and(|at| at >= started),
        "REFUSED: the loop of {name} has run for {ran} and has written no beat since it started; \
         nothing written. Try again after its next turn starts."
    );
    ensure!(
        beat.reads_switch,
        "REFUSED: the loop of {name} has run for {ran} on code that does not read its switch, so \
         a switch would not stop it; nothing written. It reads one after its next start."
    );
    Ok(())
}

/// Whether `pid` is this process or one above it.
async fn runs_under(pid: u32) -> Result<bool> {
    let mut at = std::process::id();
    while at > 1 {
        if at == pid {
            return Ok(true);
        }
        at = seat_list::parent(at).await?;
    }
    Ok(false)
}

/// One of David's orders, read off the packet that holds it.
#[derive(Debug)]
pub(super) struct Order {
    /// `<full packet id>/<key>`, so a short id is not a second spelling.
    pub(super) reference: String,
    at: DateTime<Utc>,
}

impl Order {
    pub(super) async fn read(
        http: &MachineClient,
        spelled: &str,
        seat: &str,
        act: &str,
        now: DateTime<Utc>,
    ) -> Result<Self> {
        let (packet, key) = spelled
            .split_once('/')
            .filter(|(packet, _)| {
                !packet.is_empty() && packet.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
            })
            .context("REFUSED: --order is <packet id>/<key>; nothing written")?;
        let body = sor_client::api(http, Method::GET, &format!("/api/jobs/{packet}"), None)
            .await?
            .with_context(|| format!("REFUSED: packet {packet} answered no body"))?;
        let id = body["id"]
            .as_str()
            .with_context(|| format!("REFUSED: packet {packet} has no id"))?;
        Self::judge(id, key, &body["metadata"][key], (seat, act), now)
    }

    fn judge(
        id: &str,
        key: &str,
        value: &Value,
        (seat, act): (&str, &str),
        now: DateTime<Utc>,
    ) -> Result<Self> {
        ensure!(
            key.starts_with("david_order_"),
            "REFUSED: {key} is not one of David's orders (its key does not begin david_order_); nothing \
             written"
        );
        ensure!(
            !value.is_null(),
            "REFUSED: packet {id} holds no {key}; nothing written"
        );
        ensure!(
            value["seat"].as_str() == Some(seat) && value["act"].as_str() == Some(act),
            "REFUSED: {id}/{key} does not order this act on this seat; nothing written. It must be \
             an object holding \"seat\": \"{seat}\" and \"act\": \"{act}\""
        );
        let at = instant(&value["at"])
            .filter(|at| *at <= now)
            .with_context(|| {
                format!(
                    "REFUSED: {id}/{key} has no `at` that has passed, so whether it was used \
                     before cannot be read; nothing written"
                )
            })?;
        Ok(Self {
            reference: format!("{id}/{key}"),
            at,
        })
    }

    /// Refuses an order an earlier act used. Every session of the seat's
    /// agent is read, because a stopped seat starts again on a new one.
    pub(super) async fn unused(&self, http: &MachineClient, spellings: &[String]) -> Result<()> {
        for session in listed(http, session_window::KIND, "actor", spellings, "").await? {
            let act = &session["metadata"][RECORD_KEY];
            if !self.needs_the_log(act)? {
                continue;
            }
            let id = session["id"].as_str().context("a work-session has no id")?;
            let path = format!("/api/jobs/{id}/events?limit={EVENT_WINDOW}");
            let log = sor_client::api(http, Method::GET, &path, None).await?;
            let events = log
                .as_ref()
                .and_then(|log| log["data"].as_array())
                .with_context(|| format!("REFUSED: the event log of {id} is unread"))?;
            self.unused_in(id, events)?;
        }
        Ok(())
    }

    /// `seat_act` holds a session's LAST act. One given before the order
    /// proves that every act there was, so its log need not be read.
    fn needs_the_log(&self, act: &Value) -> Result<bool> {
        if act.is_null() {
            return Ok(false);
        }
        ensure!(
            act["order"].as_str() != Some(self.reference.as_str()),
            "REFUSED: {} was used at {}; nothing written. An order is used once.",
            self.reference,
            act["at"]
        );
        Ok(instant(&act["at"]).is_none_or(|at| at >= self.at))
    }

    fn unused_in(&self, id: &str, events: &[Value]) -> Result<()> {
        for event in events {
            self.needs_the_log(&event["payload"]["metadata"][RECORD_KEY])?;
        }
        // The door answers oldest first. A full window that starts after the
        // order may have cut off the act that used it.
        let reaches = events.len() < EVENT_WINDOW
            || instant(&events[0]["at"]).is_some_and(|oldest| oldest <= self.at);
        ensure!(
            !events.is_empty() && reaches,
            "REFUSED: the {} events read from {id} do not reach back to {}, so whether {} was used \
             is unread; nothing written. A new order is needed.",
            events.len(),
            self.at,
            self.reference
        );
        Ok(())
    }
}

fn instant(value: &Value) -> Option<DateTime<Utc>> {
    let at = DateTime::parse_from_rfc3339(value.as_str()?).ok()?;
    Some(at.with_timezone(&Utc))
}

/// Every packet of `kind` whose `field` is one of `spellings`.
async fn listed(
    http: &MachineClient,
    kind: &str,
    field: &str,
    spellings: &[String],
    more: &str,
) -> Result<Vec<Value>> {
    let mut all = Vec::new();
    for who in spellings {
        let filter = super::containment(field, who);
        let rows = crate::train::list_all_pages(|offset| {
            let path = format!(
                "/api/jobs?kind={kind}&metadata={filter}{more}&limit={}&offset={offset}",
                crate::train::PAGE_LIMIT
            );
            async move { sor_client::api(http, Method::GET, &path, None).await }
        })
        .await?;
        // An API that ignored the filter would answer for somebody else.
        all.extend(
            rows.into_iter()
                .filter(|row| row["metadata"][field].as_str() == Some(who)),
        );
    }
    Ok(all)
}

pub(super) async fn runs_held(http: &MachineClient, spellings: &[String]) -> Result<Vec<String>> {
    let runs = listed(
        http,
        crate::dispatch::RUN_KIND,
        "agent",
        spellings,
        "&status=open",
    )
    .await?;
    runs.iter()
        .map(|run| Ok(run["id"].as_str().context("a run has no id")?.to_owned()))
        .collect()
}

/// Write the switch whole, and only where none is: the link is atomic, and
/// fails on a file another hand put there since it was read.
fn write_switch(path: &Path, document: &Value) -> Result<()> {
    let dir = path.parent().context("the switch has no directory")?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let draft = dir.join(format!(".{}.draft", uuid::Uuid::new_v4()));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        // mode-bits-ok: a data file; nothing execs it
        .mode(0o644)
        .open(&draft)
        .and_then(|mut file| {
            file.write_all(document.to_string().as_bytes())?;
            file.sync_all()?;
            std::fs::hard_link(&draft, path)
        });
    // The draft is a second name for the same bytes. One left behind switches
    // nothing off, so it never turns a written switch into a failure.
    if let Err(e) = std::fs::remove_file(&draft) {
        eprintln!("boss seat stop: {} is left behind: {e}", draft.display());
    }
    written.with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests;
