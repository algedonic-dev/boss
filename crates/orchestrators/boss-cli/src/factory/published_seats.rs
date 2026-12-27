//! The one reader of the published factory seats, for the loop, the boot
//! and recovery (design 1bd241ef, backlog 37e71bb1).
//!
//! `boss factory seats` reads the newest published revision, validates it
//! against the registered executors with the type the publish door uses, and
//! prints it as the table `infra/dev/seats.tsv` holds, so a seat script takes
//! either through the list path it already has.
//!
//! NOTHING CALLS IT YET. The design cuts the consumers over after a saved
//! revision matches the source table (`boss factory compare-seats`) and David
//! approves its publication, and neither exists as of 2026-12-25. What a boot
//! would do differently from the table is held in `tests::launch`, and one of
//! those is a lost guard to repair first.
//!
//! THREE ANSWERS, NEVER MIXED. A valid revision prints its table and exits 0.
//! A jobs API that says no revision is published exits [`NOT_PUBLISHED_EXIT`].
//! Everything else exits 1: a dark API, a refused read, an API too old to have
//! the route, a revision that does not validate. Only the first writes to
//! stdout, so a failed read cannot be taken for a table with no seats.
//!
//! IT KEEPS NO COPY. The design refuses to start a seat from a stale copy, so
//! there is none here to go stale. A caller that decides otherwise owns that
//! copy and its age.

use anyhow::{Context, Result, ensure};
use boss_jobs::factory_seats::{
    FactorySeat, FactorySeatCli, FactorySeatPull, FactorySeatRevision, SeatDraftError,
};
use reqwest::{Method, StatusCode};
use serde_json::Value;

use super::seat_parity::{complete_roster, read_record};
use crate::{identity, machine_http::MachineClient, sor_client};

const PUBLISHED: &str = "/api/factory-seats/published";

/// "No revision is published", as an exit code: not 1 (the read failed) nor
/// clap's 2, so an older CLI without this verb is never read as this answer.
pub(super) const NOT_PUBLISHED_EXIT: i32 = 3;

/// The prompt a seat's turns run. No row holds it (design 65d19d13): until
/// the drain files are gone it stays in source. One agent still has a file of
/// its own, named by its registry id so that renaming its seat keeps it.
fn prompt_of(agent: &str) -> &'static str {
    match agent {
        "agent-claude" => "infra/dev/drain.md",
        _ => "infra/dev/factory-drain.md",
    }
}

#[derive(Debug)]
pub(super) enum Published {
    /// The jobs API said so itself: [`SeatDraftError::Unpublished`].
    Nothing,
    Table(String),
}

pub(super) async fn print() -> Result<()> {
    let http = sor_client::machine_client()?;
    match read(&http, &sor_client::jobs_base()?).await? {
        Published::Table(table) => print!("{table}"),
        Published::Nothing => {
            eprintln!("boss factory seats: {}", SeatDraftError::Unpublished);
            std::process::exit(NOT_PUBLISHED_EXIT);
        }
    }
    Ok(())
}

pub(super) async fn read(http: &MachineClient, base: &str) -> Result<Published> {
    let signature = identity::signature_for(&Method::GET, PUBLISHED, identity::caller());
    let (status, body) = sor_client::api_response_at_signed_with(
        http,
        base,
        Method::GET,
        PUBLISHED,
        None,
        signature,
        &[],
    )
    .await?;
    let answer = serde_json::from_slice::<Value>(&body).ok();
    // An API built before the route answers 404 too, with no body. Only the
    // door's own sentence says that nothing is published.
    let unpublished = SeatDraftError::Unpublished.to_string();
    if status == StatusCode::NOT_FOUND
        && answer.as_ref().and_then(|a| a["reason"].as_str()) == Some(unpublished.as_str())
    {
        return Ok(Published::Nothing);
    }
    // A body can carry executor aliases beside seat names, so no refusal
    // repeats one (see seat_parity::read_record).
    ensure!(
        status.is_success(),
        "GET {PUBLISHED} refused with HTTP {status}, so whether a revision is published is unknown"
    );
    let receipt = answer.with_context(|| format!("GET {PUBLISHED} returned invalid JSON"))?;
    let roster = complete_roster(read_record(http, base, "/api/agents").await?)?;
    let (digest, document) = (&receipt["digest"], &receipt["document"]);
    let text = document.to_string();
    ensure!(
        digest.as_str() == Some(super::sha256_hex(text.as_bytes()).as_str()),
        "the published revision does not hash to its own digest"
    );
    let revision = FactorySeatRevision::read(&text, &roster)?;
    ensure!(
        receipt["revision"].as_u64() == Some(revision.revision()),
        "the published revision's document names another revision number"
    );
    Ok(Published::Table(table(
        &revision,
        digest.as_str().unwrap_or_default(),
    )?))
}

/// The revision in the source table's columns, its default seat first,
/// because every reader of that table takes the first row for the default.
/// There is no billing column: the revision holds none, and a row without one
/// asks for `login`.
fn table(revision: &FactorySeatRevision, digest: &str) -> Result<String> {
    let default = revision.default_seat();
    let rows = std::iter::once(default)
        .chain(revision.seats().iter().filter(|seat| seat.id != default.id))
        .map(row)
        .collect::<Result<String>>()?;
    Ok(format!(
        "# Factory seat revision {}, digest {digest}. Generated by boss factory seats.\n\
         # seat cli actor prompt pause twin pull\n{rows}",
        revision.revision()
    ))
}

fn row(seat: &FactorySeat) -> Result<String> {
    // The revision's reader holds names and twins to a slug. An agent id is
    // the registry's, so one that would shift a column is refused here.
    ensure!(
        seat.agent.bytes().all(|byte| byte.is_ascii_graphic()) && !seat.agent.contains('#'),
        "factory seat {} names an executor id that does not fit in a table column",
        seat.id
    );
    let cli = match seat.cli {
        FactorySeatCli::Codex => "codex",
        FactorySeatCli::Claude => "claude",
    };
    let pull = match seat.pull {
        FactorySeatPull::Manual => "-",
        FactorySeatPull::Next => "next",
    };
    Ok(format!(
        "{} {cli} {} {} {} {} {pull}\n",
        seat.name,
        seat.agent,
        prompt_of(&seat.agent),
        seat.pause_seconds,
        seat.interactive_twin.as_deref().unwrap_or("-"),
    ))
}

#[cfg(test)]
mod tests;
