//! `boss-ledger-replay-check` — reconstruction integrity check.
//!
//! Default (entry-level): replays every `financial_facts` row through the
//! active posting-rule registry inside an aborted transaction and diffs the
//! rebuilt `gl_journal_entries`/`gl_journal_lines` against the live
//! projection.
//!
//! `--deep` (fact-level): additionally reprojects `financial_facts` from
//! `audit_log` and diffs the rebuilt facts against live BEFORE the entry
//! diff. This is the only mode that catches live-vs-rebuild *fact-payload*
//! drift — the entry-level check can't see it because posting rules read
//! only a few payload keys and ignore the rest. Any divergence is either
//! non-determinism in a rule or a live-side write that bypassed the shared
//! projection shape. Both are bugs.
//!
//! Wire as a daily systemd timer alongside `boss-audit-integrity-check`,
//! and as a CI gate on every PR that touches `gl_rule_versions` or a
//! fact-emitting write path. Prefer `--deep` once the projection is clean.
//!
//! Exit codes:
//! - 0 — projection matches replay byte-for-byte
//! - 1 — divergence found (details on stderr)
//! - 2 — operational error (DB unreachable, etc.)
//! - 3 — nothing was compared, which is not a match
//!
//! Every locked period is named with what was compared of it: its facts
//! with the log (`--deep`), its entries with the checksum the lock
//! recorded, and that its entries were not re-posted.

use std::path::PathBuf;

use anyhow::{Context, Result};
use boss_ledger::config::LedgerApiConfig;
use boss_ledger::replay_check::{self, Divergence, FactDivergence, LockedPeriodCheck};
use clap::Parser;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

#[derive(Parser, Debug)]
#[command(
    name = "boss-ledger-replay-check",
    about = "Verify gl_journal_entries (and, with --deep, financial_facts) reconstruct 1:1",
    version
)]
struct Cli {
    /// Config path. Shares `boss-ledger-api.toml` since the DB URL is
    /// the same — the verifier just reads the same pool.
    #[arg(short, long, default_value = "/etc/boss-ledger-api.toml")]
    config: PathBuf,

    /// Maximum number of divergences to print before truncating output.
    /// Defaults to 25; the report's totals always reflect the full
    /// divergence set even when output is truncated.
    #[arg(long, default_value_t = 25)]
    max_print: usize,

    /// Run the DEEP fact-level check: reproject `financial_facts` from
    /// `audit_log` and diff the rebuilt facts against live, in addition to
    /// the entry-level diff. Catches fact-payload drift the default mode
    /// cannot see. Slower (a full TRUNCATE-then-reproject inside the
    /// aborted tx). Live state is untouched either way.
    #[arg(long, default_value_t = false)]
    deep: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .compact()
        .init();

    let cli = Cli::parse();
    let cfg = LedgerApiConfig::load(&cli.config)
        .with_context(|| format!("loading config from {}", cli.config.display()))?;

    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&cfg.postgres_url)
        .await
        .with_context(|| "connecting to Postgres")?;

    wait_for_outbox_drain(&pool).await?;

    if cli.deep {
        run_deep(&pool, cli.max_print).await
    } else {
        run_shallow(&pool, cli.max_print).await
    }
}

/// Relay-lag watermark (transactional outbox, phase 2). Outbox-migrated
/// emitters commit their event and their state TOGETHER — but the event
/// reaches `audit_log` only when boss-event-relay drains it. In that
/// window live projections legitimately LEAD the log, and a replay
/// comparison would report false divergence. A healthy relay drains in
/// milliseconds, so: wait (bounded) for pending = 0, and FAIL LOUDLY if
/// the backlog doesn't clear — a stuck relay masks real divergence and
/// is itself the incident, not a reason to skip the check silently.
///
/// Pending is the RELAY's own predicate, read through the relay's own
/// function (`boss_events::outbox::pending_count`): a dead-lettered row
/// is finished with, not lag. Until backlog e22b692e this counted
/// `delivered_at IS NULL`, so one dead letter held the check for its
/// whole bound and then failed it as a stuck relay — the wrong cause.
/// Open dead letters are named separately instead: their facts are in
/// `audit_log` (the relay logs before it publishes) but never reached
/// the bus, so a projection a subscriber builds may lack them, and a
/// divergence below may be exactly that.
async fn wait_for_outbox_drain(pool: &PgPool) -> Result<()> {
    use boss_events::outbox::{dead_lettered_count, pending_count};
    const ATTEMPTS: u32 = 30; // × 1s = 30s bound
    let dead_lettered = dead_lettered_count(pool)
        .await
        .map_err(anyhow::Error::msg)
        .with_context(|| "counting dead-lettered event_outbox rows")?;
    if dead_lettered > 0 {
        warn!(
            dead_lettered,
            "event_outbox holds dead-lettered rows: their events are in audit_log but never \
             reached the bus, so a divergence below may be a projection that never saw them \
             — read them in event_outbox (dead_lettered_at, dead_letter_reason) and redeliver \
             or resolve each with `boss events redeliver <outbox id>`"
        );
    }
    for attempt in 0..ATTEMPTS {
        let pending = pending_count(pool)
            .await
            .map_err(anyhow::Error::msg)
            .with_context(|| "querying event_outbox backlog")?;
        if pending == 0 {
            if attempt > 0 {
                info!(
                    waited_s = attempt,
                    "outbox drained; replay comparison is watermark-safe"
                );
            }
            return Ok(());
        }
        info!(
            pending,
            attempt, "waiting for the event relay to drain the outbox"
        );
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    error!(
        dead_lettered,
        "event_outbox backlog did not drain within {ATTEMPTS}s — the relay is stuck \
         (check boss-event-relay); a replay comparison against a lagging log would \
         report false divergence, and a stuck relay is itself the incident. \
         Dead-lettered rows are not counted as pending: this is rows the relay \
         still owes a publish"
    );
    std::process::exit(2);
}

/// Entry-level check (default): financial_facts → gl_journal_entries.
async fn run_shallow(pool: &PgPool, max_print: usize) -> Result<()> {
    info!("running ledger 1:1 reconstruction integrity check (entry-level)");

    let report = match replay_check::replay_check(pool).await {
        Ok(r) => r,
        Err(e) => {
            error!("replay-check failed: {e}");
            std::process::exit(2);
        }
    };

    info!(
        facts_replayed = report.facts_replayed,
        open_periods = report.open_periods,
        live_entries = report.live_entries,
        replay_entries = report.replay_entries,
        divergences = report.divergences.len(),
        "replay-check complete"
    );

    report_locked_periods(&report.locked_periods, max_print);
    if report.is_ok() {
        info!("OK — projection matches replay 1:1");
        return Ok(());
    }
    if report.compared_nothing() {
        exit_compared_nothing();
    }

    if !report.divergences.is_empty() {
        eprintln!(
            "DIVERGENCE: {} entries differ between live and replay",
            report.divergences.len()
        );
    }
    for (i, d) in report.divergences.iter().take(max_print).enumerate() {
        eprintln!("--- divergence {} ---", i + 1);
        print_entry_divergence(d);
    }
    if report.divergences.len() > max_print {
        eprintln!(
            "... {} more divergences truncated (raise --max-print to see them)",
            report.divergences.len() - max_print
        );
    }

    std::process::exit(1);
}

/// Fact-level check (`--deep`): audit_log → financial_facts → gl_journal_entries.
async fn run_deep(pool: &PgPool, max_print: usize) -> Result<()> {
    info!("running DEEP audit-log-rooted reconstruction integrity check (fact + entry level)");

    let report = match replay_check::replay_check_from_audit_log(pool).await {
        Ok(r) => r,
        Err(e) => {
            error!("deep replay-check failed: {e}");
            std::process::exit(2);
        }
    };

    info!(
        events_scanned = report.events_scanned,
        facts_in_live = report.facts_in_live,
        facts_in_replay = report.facts_in_replay,
        fact_divergences = report.fact_divergences.len(),
        open_periods = report.open_periods,
        live_entries = report.live_entries,
        replay_entries = report.replay_entries,
        entry_divergences = report.entry_divergences.len(),
        "deep replay-check complete"
    );

    report_locked_periods(&report.locked_periods, max_print);
    if report.is_ok() {
        info!("OK — facts AND entries reconstruct 1:1 from audit_log");
        return Ok(());
    }

    let bad_values = report
        .rebuild_report
        .unprojectable
        .iter()
        .filter(|u| !u.error.is_missing_field());
    if report.rebuild_report.events_skipped_bad_value > 0 {
        eprintln!(
            "UNPROJECTABLE: {} events owe a fact and hold a value no rule can read",
            report.rebuild_report.events_skipped_bad_value
        );
        for u in bad_values.take(max_print) {
            eprintln!("  {u}");
        }
    }
    if !report.fact_divergences.is_empty() {
        eprintln!(
            "FACT DIVERGENCE: {} facts differ between live and rebuild",
            report.fact_divergences.len()
        );
        for (i, d) in report.fact_divergences.iter().take(max_print).enumerate() {
            eprintln!("--- fact divergence {} ---", i + 1);
            print_fact_divergence(d);
        }
    }
    if !report.entry_divergences.is_empty() {
        eprintln!(
            "ENTRY DIVERGENCE: {} entries differ between live and replay",
            report.entry_divergences.len()
        );
        for (i, d) in report.entry_divergences.iter().take(max_print).enumerate() {
            eprintln!("--- entry divergence {} ---", i + 1);
            print_entry_divergence(d);
        }
    }
    if report.compared_nothing() {
        exit_compared_nothing();
    }

    std::process::exit(1);
}

/// One line for every locked period, ok or not: what was compared of it
/// and what was not. The facts that should have posted and did not are
/// named under it.
fn report_locked_periods(periods: &[LockedPeriodCheck], max_print: usize) {
    for p in periods {
        if p.is_ok() {
            info!("{p}");
            continue;
        }
        eprintln!("LOCKED PERIOD: {p}");
        for (kind, table, id) in p.unposted.iter().take(max_print) {
            eprintln!("  no entry: kind={kind} src={table}/{id}");
        }
    }
}

/// Neither side held anything, so there is no verdict to record as OK
/// (backlog 21f1f91b).
fn exit_compared_nothing() -> ! {
    eprintln!(
        "NOTHING COMPARED: no fact, no entry and no locked period's checksum on either side; \
         this run says nothing about the ledger and is not OK"
    );
    std::process::exit(3);
}

/// Render one entry-level divergence to stderr. Shared by both modes.
fn print_entry_divergence(d: &Divergence) {
    match d {
        Divergence::OnlyInLive { key, live } => {
            eprintln!("only-in-live  fact={} rv={}", key.0, key.1);
            eprintln!("  posted_on={} memo={:?}", live.posted_on, live.memo);
            for l in &live.lines {
                eprintln!(
                    "    {} dr={} cr={} {} {:?}",
                    l.account_code, l.debit_cents, l.credit_cents, l.currency, l.memo
                );
            }
        }
        Divergence::OnlyInReplay { key, replay } => {
            eprintln!("only-in-replay fact={} rv={}", key.0, key.1);
            eprintln!("  posted_on={} memo={:?}", replay.posted_on, replay.memo);
            for l in &replay.lines {
                eprintln!(
                    "    {} dr={} cr={} {} {:?}",
                    l.account_code, l.debit_cents, l.credit_cents, l.currency, l.memo
                );
            }
        }
        Divergence::Mismatch { key, live, replay } => {
            eprintln!("mismatch       fact={} rv={}", key.0, key.1);
            eprintln!(
                "  live    posted_on={} memo={:?}",
                live.posted_on, live.memo
            );
            for l in &live.lines {
                eprintln!(
                    "    L {} dr={} cr={} {} {:?}",
                    l.account_code, l.debit_cents, l.credit_cents, l.currency, l.memo
                );
            }
            eprintln!(
                "  replay  posted_on={} memo={:?}",
                replay.posted_on, replay.memo
            );
            for l in &replay.lines {
                eprintln!(
                    "    R {} dr={} cr={} {} {:?}",
                    l.account_code, l.debit_cents, l.credit_cents, l.currency, l.memo
                );
            }
        }
    }
}

/// Render one fact-level divergence to stderr. The key is
/// `(kind, source_table, source_id)`; payloads are printed compactly so an
/// operator can see exactly which keys drifted.
fn print_fact_divergence(d: &FactDivergence) {
    match d {
        FactDivergence::OnlyInLive { key, live } => {
            eprintln!("only-in-live  kind={} src={}/{}", key.0, key.1, key.2);
            eprintln!(
                "  happened_on={} created_by={} payload={}",
                live.happened_on, live.created_by, live.payload
            );
        }
        FactDivergence::OnlyInReplay { key, replay } => {
            eprintln!("only-in-replay kind={} src={}/{}", key.0, key.1, key.2);
            eprintln!(
                "  happened_on={} created_by={} payload={}",
                replay.happened_on, replay.created_by, replay.payload
            );
        }
        FactDivergence::Mismatch { key, live, replay } => {
            eprintln!("mismatch       kind={} src={}/{}", key.0, key.1, key.2);
            eprintln!("  live   payload={}", live.payload);
            eprintln!("  replay payload={}", replay.payload);
        }
    }
}
