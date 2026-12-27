//! Compare the shared supervision fields before moving any seat consumer (37e71bb1).

use std::{collections::BTreeSet, num::NonZeroU64, path::Path};

use anyhow::{Context, Result, bail, ensure};
use boss_jobs::{
    agents::AgentRow,
    factory_seats::{FactorySeatCli, FactorySeatPull, FactorySeatRevision},
};
use reqwest::Method;
use serde_json::Value;

use crate::{identity, machine_http::MachineClient, sor_client};

pub(super) async fn compare_saved_draft(
    revision: NonZeroU64,
    digest: &str,
    seats_file: &Path,
) -> Result<()> {
    ensure!(
        digest.len() == 64
            && digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "expected the saved draft's lowercase SHA-256 digest"
    );
    let legacy = tokio::fs::read_to_string(seats_file)
        .await
        .context("read the legacy factory seat file")?;
    let http = sor_client::machine_client()?;
    let base = sor_client::jobs_base()?;
    let path = format!("/api/factory-seats/drafts/{revision}/{digest}");
    let receipt = read_record(&http, &base, &path).await?;
    let document = draft_document(&receipt, revision, digest)?;
    let roster = read_record(&http, &base, "/api/agents").await?;
    let agents = complete_roster(roster)?;
    let candidate = FactorySeatRevision::read(&document.to_string(), &agents)?;
    let matched = compare_tsv(&legacy, &candidate, &agents)?;
    println!("Factory seat parity: {matched} seats match saved revision {revision} ({digest})");
    Ok(())
}

pub(super) async fn read_record(http: &MachineClient, base: &str, path: &str) -> Result<Value> {
    let signature = identity::signature_for(&Method::GET, path, identity::caller());
    let (status, body) = sor_client::api_response_at_signed_with(
        http,
        base,
        Method::GET,
        path,
        None,
        signature,
        &[],
    )
    .await?;
    // Neither an error body nor serde's error text belongs in a comparison
    // report. The same surfaces carry executor aliases and their seat names.
    ensure!(status.is_success(), "GET {path} refused with HTTP {status}");
    serde_json::from_slice(&body).map_err(|_| anyhow::anyhow!("GET {path} returned invalid JSON"))
}

fn draft_document<'a>(receipt: &'a Value, revision: NonZeroU64, digest: &str) -> Result<&'a Value> {
    let document = &receipt["document"];
    ensure!(
        receipt["revision"].as_u64() == Some(revision.get())
            && receipt["digest"].as_str() == Some(digest)
            && document["revision"].as_u64() == Some(revision.get()),
        "the draft response does not match the requested revision and digest"
    );
    Ok(document)
}

pub(super) fn complete_roster(mut roster: Value) -> Result<Vec<AgentRow>> {
    let data = roster
        .get_mut("data")
        .context("the agents registry returned no roster")?;
    let agents: Vec<AgentRow> = serde_json::from_value(data.take())
        .map_err(|_| anyhow::anyhow!("the agents registry did not return a valid roster"))?;
    ensure!(
        !agents.is_empty() && roster["total"].as_u64() == Some(agents.len() as u64),
        "the agents registry did not return a complete roster"
    );
    Ok(agents)
}

pub(super) fn compare_tsv(
    legacy: &str,
    revision: &FactorySeatRevision,
    agents: &[AgentRow],
) -> Result<usize> {
    let mut names = BTreeSet::new();
    let mut differences = Vec::new();
    for (index, line) in legacy.split_terminator('\n').enumerate() {
        let line_no = index + 1;
        ensure!(
            line.bytes()
                .all(|byte| !byte.is_ascii_control() || byte == b'\t'),
            "TSV line {line_no} contains a control character"
        );
        let fields: Vec<_> = line.split_ascii_whitespace().collect();
        let used = fields
            .iter()
            .position(|field| field.starts_with('#'))
            .unwrap_or(fields.len());
        if used == 0 {
            continue;
        }
        // A comment occupying the pull column would be passed to the legacy loop.
        ensure!(
            used == fields.len() || used >= 7,
            "TSV line {line_no} puts a comment in a seat field"
        );
        let [name, cli, spelling, _prompt, pause, twin, options @ ..] = &fields[..used] else {
            bail!("TSV line {line_no} is missing a seat field");
        };
        let actual_cli = match *cli {
            "codex" => FactorySeatCli::Codex,
            "claude" => FactorySeatCli::Claude,
            _ => bail!("TSV line {line_no} has an unknown CLI"),
        };
        let actual_agent = canonical_executor(spelling, agents)
            .with_context(|| format!("TSV line {line_no} has an unknown or ambiguous agent"))?;
        let actual_pause = pause
            .parse::<u64>()
            .map_err(|_| anyhow::anyhow!("TSV line {line_no} has an invalid pause_seconds"))?;
        let actual_twin = (*twin != "-").then_some(*twin);
        let actual_pull = match options.first().copied() {
            None | Some("-") => FactorySeatPull::Manual,
            Some("next") => FactorySeatPull::Next,
            _ => bail!("TSV line {line_no} has an unknown pull mode"),
        };
        ensure!(
            matches!(options.get(1..).unwrap_or_default(), [] | ["login"]),
            "TSV line {line_no} has a billing setting outside the revision"
        );
        if names.is_empty() && *name != revision.default_seat().name {
            differences.push("TSV first seat differs in default_seat".to_owned());
        }
        ensure!(
            names.insert(*name),
            "TSV line {line_no} repeats a seat name"
        );
        let Some(expected) = revision.seat_named(name) else {
            differences.push(format!("TSV line {line_no} is missing from the revision"));
            continue;
        };
        differences.extend(
            [
                ("agent", actual_agent != expected.agent),
                ("cli", actual_cli != expected.cli),
                ("pause_seconds", actual_pause != expected.pause_seconds),
                ("pull", actual_pull != expected.pull),
                (
                    "interactive_twin",
                    actual_twin != expected.interactive_twin.as_deref(),
                ),
            ]
            .into_iter()
            .filter(|(_, differs)| *differs)
            .map(|(field, _)| format!("TSV line {line_no} differs in {field}")),
        );
    }
    ensure!(!names.is_empty(), "the legacy seat file contains no seats");
    for (index, seat) in revision.seats().iter().enumerate() {
        if !names.contains(seat.name.as_str()) {
            differences.push(format!(
                "revision seat {} is missing from the TSV",
                index + 1
            ));
        }
    }
    ensure!(differences.is_empty(), "{}", differences.join("\n"));
    Ok(names.len())
}

fn canonical_executor<'a>(spelling: &str, agents: &'a [AgentRow]) -> Option<&'a str> {
    let mut matches = agents.iter().filter(|agent| {
        agent.id == spelling || agent.aliases.iter().any(|alias| alias == spelling)
    });
    match (matches.next(), matches.next()) {
        (Some(agent), None) => Some(agent.id.as_str()),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
