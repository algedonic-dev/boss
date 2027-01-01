//! `boss block` / `boss unblock` — record that an item waits on another
//! packet, or on ONE STEP of it, on the item itself (backlog e6416efa).
//!
//! WHY. David, 2026-11-25: "we need a blocked command that also takes
//! the job step the item is blocked on so that the system can
//! automatically trigger the job for readiness when the blocking item is
//! done." The same day a coordinator barred urgent 5c58d393 in an ORDER
//! until 35f828cf's pull-seat activation landed; urgent-first, which
//! reads the item and not the order, refused every other step to Codex
//! for about 90 minutes, until `metadata.waiting_on` was hand-patched
//! with the reason in a free key. A sequencing wait is recorded as a
//! block on the item, never only in an order (design 3f6b579f, rule 3).
//!
//! WHAT IT WRITES. The `waiting_on` job edge every reader already
//! honours (urgent-first, `?waiting_on=`, the dispatcher's wake), plus
//! the fixed companion keys of `boss_jobs::block` — the blocker's step,
//! why, by whom, when — through the job's conditional door, `POST
//! /api/jobs/{id}/metadata/conditional`, which merges only these keys,
//! only while the item's block still reads as judged, and lands a
//! `jobs.job.updated` event. Then it reads the write's receipt: a 2xx is
//! a claim, the keys on the packet are the fact. The blocker is judged
//! again after the write and the block rolled back if it no longer holds
//! (review 9a79128e; [`block_item`] says why that order is enough).
//!
//! WHAT IT REFUSES, before any write: an item that is not open; a
//! blocker that is the item; a blocker already done (closed, or its
//! named step completed or skipped — nothing would ever wake the item);
//! a step the blocker does not have (naming the ones it has); a cycle
//! (the blocker's own chain of waits reaches the item); and an item
//! already blocked on something else, which `boss unblock` ends first —
//! a second block must not silently replace the first one's why.
//!
//! THE WAKE is the dispatcher's: `jobs-clear-waiting-on-step` clears a
//! step-level block when that step completes, `jobs-clear-waiting-on`
//! every block when the blocker closes. `boss unblock` is the hand end,
//! on the record with its own why.

use anyhow::{Context, Result, anyhow, bail};
use boss_jobs::block;
use boss_jobs::conditional_metadata::{Command, Receipt};
use serde_json::Value;

use crate::steps::Wire;

/// How far a blocker's chain of waits is followed looking for the item.
/// A chain longer than this is refused as unjudged rather than passed:
/// a cycle past the bound would be a deadlock nobody wakes.
pub(crate) const MAX_CHAIN: usize = 32;

#[derive(clap::Subcommand)]
pub enum Cmd {
    /// Record that an item waits on another packet, or on one step of it: urgent-first and dispatch pass over it until the dispatcher clears the block.
    ///
    /// `--on <packet>` waits for the packet to CLOSE; `--on
    /// <packet>:<step-slug>` waits for that one step to COMPLETE (a car's
    /// `merged`, an item's `build`). The dispatcher clears the block when
    /// it does, and the item is ready work again with no order.
    ///
    /// `--until '<condition>'` instead DEFERS the item: no packet ends the
    /// wait, so nothing ends it but `boss unblock <item> --until`, and no
    /// date does either (design d77b448d D6). Pulls and dispatch pass
    /// over it. An urgent item is refused: a deferral is no way round
    /// urgent-first.
    ///
    /// SINGLE-quote `--why`, or use `--why-file`: inside double quotes a
    /// backticked word is run by the shell (backlog 2376b89e).
    Block {
        /// The item that waits: the full uuid, or 8+ characters of it.
        item: String,
        /// What it waits on: `<packet>` or `<packet>:<step-slug>`.
        #[arg(long, required_unless_present = "until", conflicts_with = "until")]
        on: Option<String>,
        /// The condition or date the item is deferred to, in words. Nothing parses it.
        #[arg(long)]
        until: Option<String>,
        /// Whose decision the deferral is, when it is not yours. Needs --said-in.
        #[arg(long, requires = "until", requires = "said_in")]
        decided_by: Option<String>,
        /// The packet that holds that person's words.
        #[arg(long, requires = "decided_by")]
        said_in: Option<String>,
        /// Why it waits — the sequencing reason an order used to carry.
        #[arg(long, conflicts_with = "why_file")]
        why: Option<String>,
        /// Why, from this file. Exclusive with --why.
        #[arg(long)]
        why_file: Option<std::path::PathBuf>,
    },
    /// End an item's block by hand, on the record: the edge is cleared and `waiting_on_cleared` keeps what it was and why it ended.
    ///
    /// `--until` ends its deferral instead, and `waiting_until_cleared`
    /// keeps that. A deferral a person decided is ended by that person, or
    /// with `--said-in <packet>` naming the packet that holds their words.
    Unblock {
        /// The blocked item: the full uuid, or 8+ characters of it.
        item: String,
        /// End the item's deferral, not its block on a packet.
        #[arg(long)]
        until: bool,
        /// The packet holding the words of the person whose deferral this ends.
        #[arg(long, requires = "until")]
        said_in: Option<String>,
        /// Why the block ends now rather than when its blocker is done.
        #[arg(long, conflicts_with = "why_file")]
        why: Option<String>,
        /// Why, from this file. Exclusive with --why.
        #[arg(long)]
        why_file: Option<std::path::PathBuf>,
    },
}

pub async fn dispatch(cmd: Cmd, now: chrono::DateTime<chrono::Utc>) -> Result<()> {
    let wire = Wire::live()?;
    let at = now.to_rfc3339();
    let out = match cmd {
        Cmd::Block {
            item,
            on,
            until,
            decided_by,
            said_in,
            why,
            why_file,
        } => {
            let why = crate::prose::text_or_file("--why", "--why-file", why, why_file.as_deref())?;
            match (on, until) {
                (Some(on), None) => block_item(&wire, &item, &on, &why, &at).await?,
                (None, Some(until)) => {
                    let said = decided_by.as_deref().zip(said_in.as_deref());
                    defer_item(&wire, &item, &until, &why, said, &at).await?
                }
                _ => bail!("boss block takes one of --on and --until"),
            }
        }
        Cmd::Unblock {
            item,
            until,
            said_in,
            why,
            why_file,
        } => {
            let why = crate::prose::text_or_file("--why", "--why-file", why, why_file.as_deref())?;
            if until {
                end_deferral(&wire, &item, &why, said_in.as_deref(), &at).await?
            } else {
                unblock_item(&wire, &item, &why, &at).await?
            }
        }
    };
    println!("{out}");
    Ok(())
}

// ----------------------------------------------------------------------
// The pure core.
// ----------------------------------------------------------------------

/// `<packet>` or `<packet>:<step-slug>`, each part non-empty.
pub(crate) fn parse_on(on: &str) -> Result<(&str, Option<&str>), String> {
    let (job, step) = match on.split_once(':') {
        Some((job, step)) => (job.trim(), Some(step.trim())),
        None => (on.trim(), None),
    };
    if job.is_empty() {
        return Err(format!(
            "--on {on:?} names no packet: write <packet> or <packet>:<step-slug>"
        ));
    }
    if step == Some("") {
        return Err(format!(
            "--on {on:?} has a colon and no step: drop the colon to wait for the packet's close"
        ));
    }
    Ok((job, step))
}

/// A why the record will hold: non-empty, and bounded so a block cannot
/// grow the packet with prose (`block::WHY_MAX_CHARS`).
pub(crate) fn checked_why(why: &str) -> Result<&str, String> {
    let why = why.trim();
    if why.is_empty() {
        return Err(
            "--why is empty: a block that does not say why is the order-only wait \
                    this verb exists to retire"
                .into(),
        );
    }
    let n = why.chars().count();
    if n > block::WHY_MAX_CHARS {
        return Err(format!(
            "--why is {n} characters, over the {} a block records: put the detail on the \
             item and say the reason here",
            block::WHY_MAX_CHARS
        ));
    }
    Ok(why)
}

/// Is the blocker already done? Then nothing will ever wake the item.
/// `None`: it is not.
pub(crate) fn done_refusal(blocker: &Value, step: Option<&str>) -> Result<Option<String>, String> {
    let status = text(blocker, "status");
    if status != "open" {
        return Ok(Some(format!(
            "the blocker is {status}: nothing will ever wake a block on it"
        )));
    }
    let Some(slug) = step else {
        return Ok(None);
    };
    let s = crate::correct::step_by_slug(blocker, slug)?;
    Ok(match text(s, "status") {
        st @ ("completed" | "skipped") => Some(format!(
            "its `{slug}` step is already {st}: nothing will ever wake a block on it"
        )),
        _ => None,
    })
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn metadata(v: &Value) -> Value {
    v.get("metadata")
        .cloned()
        .unwrap_or_else(|| Value::Object(Default::default()))
}

fn short(id: &str) -> String {
    crate::train::id8(id)
}

/// Does an edge value (a full id, or an 8+ character prefix a hand
/// writer used) name `id`?
fn names(edge: &str, id: &str) -> bool {
    edge == id || (edge.len() >= 8 && id.starts_with(edge))
}

pub(crate) async fn read(wire: &Wire, packet: &str) -> Result<Value> {
    wire.call(reqwest::Method::GET, &format!("/api/jobs/{packet}"), None)
        .await?
        .with_context(|| format!("packet {packet} read back empty"))
}

/// What a guarded write ([`block::guarded`]) came to.
pub(crate) enum Wrote {
    /// It landed: the row as the write left it, off the door's receipt.
    Landed(Value),
    /// The row no longer read as judged, and nothing was written (409,
    /// the door's own words).
    Moved(String),
}

/// POST `command` to the jobs API's conditional door and read what it
/// answered. The receipt's row is the row as the write left it, read
/// under the same lock, not a later GET another writer could have moved.
pub(crate) async fn write_guarded(wire: &Wire, id: &str, command: &Command) -> Result<Wrote> {
    let path = format!("/api/jobs/{id}/metadata/conditional");
    let (status, body) = wire
        .call_answering(
            reqwest::Method::POST,
            &path,
            Some(serde_json::to_value(command)?),
        )
        .await?;
    let said = String::from_utf8_lossy(&body).trim().to_string();
    if status == reqwest::StatusCode::CONFLICT {
        return Ok(Wrote::Moved(said));
    }
    if !status.is_success() {
        bail!("POST {path} -> {status}: {said}");
    }
    let receipt: Receipt =
        serde_json::from_slice(&body).context("the conditional door answered no receipt")?;
    if receipt.command != *command || receipt.job_id.to_string() != id {
        bail!("the conditional door's receipt is not this command's on {id}");
    }
    Ok(Wrote::Landed(serde_json::to_value(&receipt.job)?))
}

/// The item as it reads now, in words, for a refusal that says the item
/// moved under a write.
async fn reads_now(wire: &Wire, item_id: &str) -> Result<String> {
    let now = read(wire, item_id).await?;
    let md = metadata(&now);
    Ok(format!(
        "it is {} and waits on {}",
        text(&now, "status"),
        block::describe(&md).unwrap_or_else(|| "nothing".into())
    ))
}

/// Why a block of `item_id` on `blocker` (at `step`) must not stand,
/// judged on the blocker as it was read: it is done, or the block would
/// close a cycle. `None`: it may stand. `target` names it in the words
/// the refusal prints. `boss bundle` runs it for every member before its
/// first write (review f9f99f13 B2).
pub(crate) async fn blocker_refusal(
    wire: &Wire,
    item_id: &str,
    blocker: &Value,
    step: Option<&str>,
    target: &str,
) -> Result<Option<String>> {
    let blocker_id = crate::envelope::job_id(blocker).context("the blocker has no id")?;
    if let Some(why_not) =
        done_refusal(blocker, step).map_err(|e| anyhow!("{}: {e}", short(blocker_id)))?
    {
        return Ok(Some(format!("{target}: {why_not}")));
    }
    // A cycle: follow the blocker's own waits; reaching the item means
    // the two would wait on each other forever.
    let mut chain = vec![short(blocker_id)];
    let mut cur = blocker.clone();
    for _ in 0..MAX_CHAIN {
        let Some(next) = block::waits_on(&metadata(&cur)).map(str::to_string) else {
            break;
        };
        if names(&next, item_id) {
            return Ok(Some(format!(
                "a cycle: {} → {} → {}",
                short(item_id),
                chain.join(" → "),
                short(item_id)
            )));
        }
        cur = read(wire, &next).await?;
        chain.push(short(&next));
        if chain.len() > MAX_CHAIN {
            return Ok(Some(format!(
                "the blocker's chain of waits is longer than {MAX_CHAIN} ({}…); a cycle \
                 beyond it cannot be ruled out",
                chain.join(" → ")
            )));
        }
    }
    Ok(None)
}

/// Record the block, refusing what must not be recorded, and read it back.
///
/// JUDGED AT THE WRITE (review 9a79128e of car b377a625). The item's own
/// edge is judged under the write's lock: the block lands through the
/// conditional door only while the item is open and its block keys still
/// read as they did when this verb judged them, so a block another writer
/// recorded in between is never replaced. The BLOCKER is another row,
/// which no lock on the item can hold, so it is judged again AFTER the
/// write: done, or a cycle, and the block that landed is rolled back on
/// the record. That second read cannot miss a completion. The wake lists
/// waiters after the completion commits, so a block that landed before
/// that listing is woken by it, and a block that landed after it is
/// followed by this read, which comes later still and sees the step
/// done. Two blocks closing a loop at once are each followed by a walk
/// made after their own write, so the later walk sees both edges and at
/// least one of the two is rolled back.
pub(crate) async fn block_item(
    wire: &Wire,
    item: &str,
    on: &str,
    why: &str,
    at: &str,
) -> Result<String> {
    let (blocker_ref, step) = parse_on(on).map_err(|e| anyhow!(e))?;
    let why = checked_why(why).map_err(|e| anyhow!(e))?;
    let by = wire
        .caller_id()
        .context("nothing names the actor running this verb: set BOSS_ACTOR (a block records who)")?
        .to_string();

    let waiter = read(wire, item).await?;
    let item_id = crate::envelope::job_id(&waiter)
        .context("the item has no id")?
        .to_string();
    let status = text(&waiter, "status");
    if status != "open" {
        bail!(
            "boss block: refused — item {} is {status}; only an open item waits",
            short(&item_id)
        );
    }
    let blocker = read(wire, blocker_ref).await?;
    let blocker_id = crate::envelope::job_id(&blocker)
        .context("the blocker has no id")?
        .to_string();
    let target = match step {
        Some(s) => format!("{}:{s}", short(&blocker_id)),
        None => short(&blocker_id),
    };
    if blocker_id == item_id {
        bail!("boss block: refused — an item cannot wait on itself ({target})");
    }

    // Already blocked: the same block again is a no-op; another is
    // refused, because replacing it would drop the first one's why.
    let md = metadata(&waiter);
    if let Some(existing) = block::waits_on(&md) {
        let same = names(existing, &blocker_id) && block::waits_on_step(&md) == step;
        let on_now = block::describe(&md).unwrap_or_default();
        if same {
            return Ok(format!(
                "boss block: {} already waits on {on_now} — nothing written",
                short(&item_id)
            ));
        }
        bail!(
            "boss block: refused — {} already waits on {on_now}; end that block first with \
             `boss unblock {} --why ...`",
            short(&item_id),
            short(&item_id)
        );
    }
    if let Some(refusal) = blocker_refusal(wire, &item_id, &blocker, step, &target).await? {
        bail!("boss block: refused — {refusal}");
    }

    let command = block::guarded(
        &md,
        block::block_patch(&blocker_id, step, why, &by, at),
        uuid::Uuid::new_v4(),
    );
    let after = match write_guarded(wire, &item_id, &command).await? {
        Wrote::Landed(row) => row,
        Wrote::Moved(said) => bail!(
            "boss block: refused — {} moved under the write, which took nothing: {} \
             (the door: {said})",
            short(&item_id),
            reads_now(wire, &item_id).await?
        ),
    };
    let md = metadata(&after);
    let landed = block::waits_on(&md) == Some(blocker_id.as_str())
        && block::waits_on_step(&md) == step
        && md.get(block::WAITING_ON_WHY).and_then(Value::as_str) == Some(why);
    if !landed {
        bail!(
            "boss block: the conditional door answered, but {} reads back waiting on {:?} — \
             the block is NOT recorded as written; read the packet before retrying",
            short(&item_id),
            block::describe(&md)
        );
    }

    // The blocker, judged again now the block stands (see above): a
    // completion or a loop that landed between the first judgement and
    // the write rolls the block back on the record.
    let blocker_now = read(wire, &blocker_id).await?;
    if let Some(refusal) = blocker_refusal(wire, &item_id, &blocker_now, step, &target).await? {
        let undo = block::guarded(
            &md,
            block::clear_patch(
                &md,
                &format!("rolled back by boss block: {refusal}"),
                &by,
                Some(at),
            ),
            uuid::Uuid::new_v4(),
        );
        match write_guarded(wire, &item_id, &undo).await? {
            Wrote::Landed(_) => bail!(
                "boss block: refused — {refusal}. It changed while the block was being written: \
                 the block landed and was rolled back on the record ({} on {} says so), and {} \
                 waits on nothing",
                block::WAITING_ON_CLEARED,
                short(&item_id),
                short(&item_id)
            ),
            Wrote::Moved(said) => {
                let now = read(wire, &item_id).await?;
                if block::as_read(&metadata(&now)) != block::as_read(&md) {
                    bail!(
                        "boss block: refused — {refusal}. The block that landed was already \
                         ended by another writer: {}",
                        reads_now(wire, &item_id).await?
                    );
                }
                bail!(
                    "boss block: {refusal} — and the block that landed on {} could NOT be \
                     rolled back (the door: {said}). {} still waits on {target}: end it with \
                     `boss unblock {} --why ...`",
                    short(&item_id),
                    short(&item_id),
                    short(&item_id)
                );
            }
        }
    }

    let wake = match step {
        Some(s) => format!("when {}'s `{s}` step completes", short(&blocker_id)),
        None => format!("when {} closes", short(&blocker_id)),
    };
    Ok(format!(
        "boss block: {} \"{}\" waits on {target} — recorded by {by}\n  \
         urgent-first and dispatch pass over it; the dispatcher clears the block {wake}",
        short(&item_id),
        crate::envelope::job_title(&after).unwrap_or("?"),
    ))
}

/// End the block by hand, on the record, and read it back.
pub(crate) async fn unblock_item(wire: &Wire, item: &str, why: &str, at: &str) -> Result<String> {
    let why = checked_why(why).map_err(|e| anyhow!(e))?;
    let by = wire
        .caller_id()
        .context(
            "nothing names the actor running this verb: set BOSS_ACTOR (an unblock records who)",
        )?
        .to_string();
    let waiter = read(wire, item).await?;
    let item_id = crate::envelope::job_id(&waiter)
        .context("the item has no id")?
        .to_string();
    let md = metadata(&waiter);
    let Some(was) = block::describe(&md) else {
        let deferred = match md.get(block::WAITING_UNTIL) {
            Some(_) => format!(
                ". It is deferred: `boss unblock {} --until --why '<reason>'` ends that",
                short(&item_id)
            ),
            None => String::new(),
        };
        bail!(
            "boss unblock: refused — {} waits on nothing; there is no block to end{deferred}",
            short(&item_id)
        );
    };
    // Ends only the block it read (review 9a79128e): a block recorded in
    // its place since this read is another writer's, and stays.
    let command = block::guarded(
        &md,
        block::clear_patch(&md, why, &by, Some(at)),
        uuid::Uuid::new_v4(),
    );
    let after = match write_guarded(wire, &item_id, &command).await? {
        Wrote::Landed(row) => metadata(&row),
        Wrote::Moved(said) => bail!(
            "boss unblock: refused — {} moved under the write, which took nothing: {} \
             (the door: {said})",
            short(&item_id),
            reads_now(wire, &item_id).await?
        ),
    };
    let cleared_why = after
        .pointer(&format!("/{}/why", block::WAITING_ON_CLEARED))
        .and_then(Value::as_str);
    if block::waits_on(&after).is_some() || cleared_why != Some(why) {
        bail!(
            "boss unblock: the conditional door answered, but {} reads back waiting on {:?} — \
             read the packet before retrying",
            short(&item_id),
            block::describe(&after)
        );
    }
    Ok(format!(
        "boss unblock: {} no longer waits on {was} — ended by {by}",
        short(&item_id)
    ))
}

/// The agents registry, whole. It says who the caller signs as (the
/// server records an agent's registered id, not the login it signed
/// with) and whether a decider is an agent.
async fn agents(wire: &Wire) -> Result<Vec<Value>> {
    let read = wire
        .call(reqwest::Method::GET, "/api/agents", None)
        .await?
        .context("the agents registry read back empty")?;
    let rows = read["data"]
        .as_array()
        .context("the agents registry answered no rows")?;
    if read["total"].as_u64() != Some(rows.len() as u64) {
        bail!(
            "the agents registry answered {} rows of {}",
            rows.len(),
            read["total"]
        );
    }
    Ok(rows.clone())
}

/// `id` as the server records it: an agent's one registered id, and any
/// other name as it is written.
fn recorded_name(agents: &[Value], id: &str) -> String {
    crate::dispatch::resolve_agent(agents, id).unwrap_or_else(|| id.to_string())
}

/// The rule the verb keeps on ending a deferral (design d77b448d Q1):
/// anyone ends one an agent or an automaton decided; one a person decided
/// is ended by that person, or on their words in a named packet. A decider
/// the record does not name reads as a person.
fn may_end(agents: &[Value], decided_by: &str, by: &str, said_in: Option<&str>) -> bool {
    recorded_name(agents, decided_by) == by
        || crate::dispatch::resolve_agent(agents, decided_by).is_some()
        || decided_by.starts_with("automation:")
        || said_in.is_some()
}

/// The full id of the packet that holds a person's words.
async fn words_in(wire: &Wire, packet: &str) -> Result<String> {
    let packet = read(wire, packet).await?;
    Ok(crate::envelope::job_id(&packet)
        .context("the --said-in packet has no id")?
        .to_string())
}

/// What a deferral write needs of the item and its writer.
struct Judged {
    item: Value,
    id: String,
    agents: Vec<Value>,
    by: String,
}

async fn judge(wire: &Wire, item: &str) -> Result<Judged> {
    let caller = wire
        .caller_id()
        .context(
            "nothing names the actor running this verb: set BOSS_ACTOR (a deferral records who)",
        )?
        .to_string();
    let item = read(wire, item).await?;
    let id = crate::envelope::job_id(&item)
        .context("the item has no id")?
        .to_string();
    let agents = agents(wire).await?;
    let by = recorded_name(&agents, &caller);
    Ok(Judged {
        item,
        id,
        agents,
        by,
    })
}

/// Send a deferral write that lands only on the deferral it read.
async fn write_deferral(wire: &Wire, judged: &Judged, verb: &str, patch: Value) -> Result<Value> {
    let command = block::guarded_deferral(&metadata(&judged.item), patch, uuid::Uuid::new_v4());
    match write_guarded(wire, &judged.id, &command).await? {
        Wrote::Landed(row) => Ok(row),
        Wrote::Moved(said) => bail!(
            "{verb}: refused — nothing was written on {} (the door: {said})",
            short(&judged.id)
        ),
    }
}

/// Record that the item is deferred. `said` is whose decision it is and
/// the packet holding their words, when the decision is not the caller's.
pub(crate) async fn defer_item(
    wire: &Wire,
    item: &str,
    until: &str,
    why: &str,
    said: Option<(&str, &str)>,
    at: &str,
) -> Result<String> {
    let why = checked_why(why).map_err(|e| anyhow!(e))?;
    let until = checked_why(until).map_err(|e| anyhow!("--until: {e}"))?;
    let judged = judge(wire, item).await?;
    let id8 = short(&judged.id);
    let row: boss_core::job::Job = serde_json::from_value(judged.item.clone())
        .context("the item does not read as a packet")?;
    if row.kind != "backlog-item" || row.status != boss_core::job::JobStatus::Open {
        bail!("boss block: refused — only an open backlog item is deferred, and {id8} is not one");
    }
    if let Some(now) = row.metadata.get(block::WAITING_UNTIL) {
        bail!(
            "boss block: refused — {id8} is already deferred until {}; end that first with \
             `boss unblock {id8} --until --why '<reason>'`",
            text(now, "until")
        );
    }
    if block::hurries(&row) {
        bail!(
            "boss block: refused — {id8} is urgent, and a deferral holds no urgent item back. \
             When it is not urgent now, say so first: `boss job priority {id8} high --why '<reason>'`"
        );
    }
    let (decided_by, said_in) = match said {
        Some((who, packet)) => (
            recorded_name(&judged.agents, who),
            Some(words_in(wire, packet).await?),
        ),
        None => (judged.by.clone(), None),
    };
    let patch = block::defer_patch(until, why, &decided_by, said_in.as_deref(), &judged.by, at);
    let after = write_deferral(wire, &judged, "boss block", patch).await?;
    // A deferral stops no run that already holds a step (D2).
    let running: Vec<&str> = judged.item["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|step| text(step, "status") == "active")
        .map(|step| {
            step.pointer("/metadata/agent_run")
                .and_then(Value::as_str)
                .unwrap_or_else(|| text(step, "title"))
        })
        .collect();
    let running = match running.is_empty() {
        true => String::new(),
        false => format!(
            "\n  already under way and NOT stopped by this: {}",
            running.join(", ")
        ),
    };
    Ok(format!(
        "boss block: {id8} \"{}\" is deferred until {until} — decided by {decided_by}, recorded by {}\n  \
         pulls and dispatch pass over it; no date ends it: `boss unblock {id8} --until --why '<reason>'` does{running}",
        crate::envelope::job_title(&after).unwrap_or("?"),
        judged.by,
    ))
}

/// End the item's deferral on the record, by the rule of [`may_end`].
pub(crate) async fn end_deferral(
    wire: &Wire,
    item: &str,
    why: &str,
    said_in: Option<&str>,
    at: &str,
) -> Result<String> {
    let why = checked_why(why).map_err(|e| anyhow!(e))?;
    let judged = judge(wire, item).await?;
    let id8 = short(&judged.id);
    let md = metadata(&judged.item);
    let Some(was) = md.get(block::WAITING_UNTIL) else {
        bail!("boss unblock: refused — {id8} is not deferred");
    };
    let decided_by = text(was, "decided_by");
    let said_in = match said_in {
        Some(packet) => Some(words_in(wire, packet).await?),
        None => None,
    };
    if !may_end(&judged.agents, decided_by, &judged.by, said_in.as_deref()) {
        bail!(
            "boss unblock: refused — {decided_by:?} decided this deferral of {id8}, and only they \
             end it. When they have said so, name the packet that holds their words: \
             `boss unblock {id8} --until --said-in <packet> --why '<reason>'`"
        );
    }
    let until = text(was, "until").to_string();
    let patch = block::end_deferral_patch(&md, why, said_in.as_deref(), &judged.by, at);
    write_deferral(wire, &judged, "boss unblock", patch).await?;
    Ok(format!(
        "boss unblock: {id8} is no longer deferred until {until} — ended by {}",
        judged.by
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn on_parses_a_packet_or_a_packet_and_a_step() {
        assert_eq!(parse_on("b13b8de9"), Ok(("b13b8de9", None)));
        assert_eq!(
            parse_on("b13b8de9:merged"),
            Ok(("b13b8de9", Some("merged")))
        );
        assert!(parse_on(":merged").is_err());
        assert!(parse_on("b13b8de9:").unwrap_err().contains("no step"));
    }

    #[test]
    fn a_why_is_required_and_bounded() {
        assert!(checked_why("  ").is_err());
        assert_eq!(
            checked_why(" after the pull seat "),
            Ok("after the pull seat")
        );
        let long = "x".repeat(block::WHY_MAX_CHARS + 1);
        assert!(checked_why(&long).unwrap_err().contains("characters"));
    }

    // ------------------------------------------------------------------
    // The whole verb against the REAL jobs router (in-memory adapter) on
    // an ephemeral port, as `correct` is tested.
    // ------------------------------------------------------------------

    use std::sync::Arc;

    use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepStatus, Subject};
    use boss_jobs::JobsRepository;
    use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};

    const ITEM: &str = "5c58d393-0000-4000-8000-000000000001";
    const CAR: &str = "b13b8de9-0000-4000-8000-000000000002";
    const OTHER: &str = "35f828cf-0000-4000-8000-000000000003";
    const AT: &str = "2026-11-25T19:30:00+00:00";

    fn job(id: &str, status: JobStatus, metadata: Value) -> Job {
        Job {
            id: JobId::from_uuid(uuid::Uuid::parse_str(id).unwrap()),
            kind: "backlog-item".into(),
            workflow_version: 1,
            subject: Subject::new("custom", "/it/backlog"),
            title: format!("packet {}", &id[..8]),
            owner_id: "emp-1".into(),
            status,
            priority: Priority::Urgent,
            opened_on: chrono::NaiveDate::from_ymd_opt(2026, 11, 25).unwrap(),
            opened_at: None,
            due_on: None,
            closed_on: None,
            metadata,
            tags: vec![],
            partition: boss_core::partition::Partition::Real,
        }
    }

    async fn step(jobs: &boss_jobs::InMemoryJobs, j: &Job, slug: &str, status: StepStatus) {
        let mut s = Step::new(j.id, "task", slug, 0);
        s.spec_slug = Some(slug.into());
        s.status = status;
        jobs.add_step(&s).await.unwrap();
    }

    /// ITEM (open), CAR (open: `merged` pending, `ci` completed) and
    /// OTHER (open), served by the real router.
    async fn serve(other_md: Value) -> (String, Arc<boss_jobs::InMemoryJobs>) {
        serve_drifting(other_md, Drift::None).await
    }

    fn id(s: &str) -> JobId {
        JobId::from_uuid(uuid::Uuid::parse_str(s).unwrap())
    }

    /// What another writer does between the verb's judgement and its
    /// write (review 9a79128e of car b377a625): applied to the store by
    /// the server itself, once, as the FIRST write to the item's
    /// metadata arrives and before the door handles it — so the verb has
    /// read everything it judges and has not yet written.
    #[derive(Clone, Copy)]
    enum Drift {
        None,
        /// CAR's `merged` step completes: the dispatcher's wake for it
        /// has already run, and found no waiter.
        StepCompletes,
        /// CAR comes to wait on ITEM: blocking ITEM on CAR closes a loop.
        CycleCloses,
        /// Another writer ends ITEM's block and blocks it on OTHER.
        ItemReblocked,
    }

    impl Drift {
        async fn apply(self, jobs: &boss_jobs::InMemoryJobs) {
            match self {
                Drift::None => {}
                Drift::StepCompletes => {
                    let mut s = jobs
                        .list_steps(&id(CAR))
                        .await
                        .unwrap()
                        .into_iter()
                        .find(|s| s.spec_slug.as_deref() == Some("merged"))
                        .unwrap();
                    let (_, read) = jobs.get_step_versioned(&s.id).await.unwrap().unwrap();
                    s.status = StepStatus::Completed;
                    jobs.update_step_if_unchanged_at(&s, read, chrono::Utc::now(), &[])
                        .await
                        .unwrap();
                }
                Drift::CycleCloses => {
                    let mut car = jobs.get_job(&id(CAR)).await.unwrap().unwrap();
                    car.metadata = json!({ "waiting_on": ITEM });
                    jobs.update_job(&car).await.unwrap();
                }
                Drift::ItemReblocked => {
                    let mut item = jobs.get_job(&id(ITEM)).await.unwrap().unwrap();
                    item.metadata =
                        block::block_patch(OTHER, None, "another writer's block", "agent-x", AT);
                    jobs.update_job(&item).await.unwrap();
                }
            }
        }
    }

    async fn serve_drifting(
        other_md: Value,
        drift: Drift,
    ) -> (String, Arc<boss_jobs::InMemoryJobs>) {
        let jobs = Arc::new(boss_jobs::InMemoryJobs::new());
        let item = job(ITEM, JobStatus::Open, json!({}));
        jobs.create_job(&item).await.unwrap();
        let car = job(CAR, JobStatus::Open, json!({}));
        jobs.create_job(&car).await.unwrap();
        step(&jobs, &car, "merged", StepStatus::Pending).await;
        step(&jobs, &car, "ci", StepStatus::Completed).await;
        jobs.create_job(&job(OTHER, JobStatus::Open, other_md))
            .await
            .unwrap();

        let bus = boss_testing::RecordingEventBus::new();
        let bus_dyn: Arc<dyn boss_core::port::EventBus> = bus.clone();
        let publisher = boss_core::publisher::DomainPublisher::new(bus_dyn, "jobs");
        // The registry names the login's agent, as the live door does: a
        // write signed with the login is recorded under the agent's id.
        let agents = Arc::new(
            boss_jobs::agents::InMemoryAgents::new()
                .with_agent("agent-claude-b", ["claude-b@algedonic.dev"]),
        );
        let login = Arc::new(boss_jobs::agents::LoginDoor::new(
            agents.clone(),
            publisher.clone(),
        ));
        let policy: Arc<dyn PolicyClient> = Arc::new(
            FakePolicyClient::builder()
                .allow(
                    "platform-admin",
                    Action::Update,
                    Resource::job(),
                    Scope::All,
                )
                .allow("platform-admin", Action::Read, Resource::job(), Scope::All)
                .build(),
        );
        let app = boss_jobs::http::router(boss_jobs::http::JobsApiState::minimal(
            jobs.clone(),
            bus,
            publisher,
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        ))
        .merge(boss_jobs::agents::http::router(
            boss_jobs::agents::http::AgentsApiState {
                registry: agents,
                classes: None,
                departments: None,
                pools: None,
                stations: None,
            },
        ))
        .layer(axum::middleware::from_fn_with_state(
            login,
            boss_jobs::agents::resolve_login,
        ));
        let fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let store = jobs.clone();
        let app = app.layer(axum::middleware::from_fn(
            move |req: axum::extract::Request, next: axum::middleware::Next| {
                let store = store.clone();
                let fired = fired.clone();
                async move {
                    if req.method() != axum::http::Method::GET
                        && req
                            .uri()
                            .path()
                            .starts_with(&format!("/api/jobs/{ITEM}/metadata"))
                        && !fired.swap(true, std::sync::atomic::Ordering::SeqCst)
                    {
                        drift.apply(&store).await;
                    }
                    next.run(req).await
                }
            },
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{addr}"), jobs)
    }

    fn named() -> Option<crate::identity::Caller> {
        Some(crate::identity::Caller {
            id: "claude-b@algedonic.dev".into(),
            source: crate::identity::Source::Env,
        })
    }

    async fn item_md(jobs: &boss_jobs::InMemoryJobs) -> Value {
        let id = JobId::from_uuid(uuid::Uuid::parse_str(ITEM).unwrap());
        jobs.get_job(&id).await.unwrap().unwrap().metadata
    }

    /// THE FINISH LINE'S SHAPE (backlog e6416efa): `boss block X --on
    /// Y:merged` records the step-level edge with its why, who and when,
    /// by prefix, read back; urgent-first then reads it as a wait on
    /// `Y:merged`; and `boss unblock` ends it on the record.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_step_level_block_is_recorded_read_back_and_ended_on_the_record() {
        let (base, jobs) = serve(json!({})).await;
        let wire = Wire::at(base, named()).unwrap();
        let out = block_item(
            &wire,
            "5c58d393",
            "b13b8de9:merged",
            "after the pull seat",
            AT,
        )
        .await
        .expect("recorded");
        assert!(out.contains("waits on b13b8de9:merged"), "{out}");
        assert!(out.contains("claude-b@algedonic.dev"), "{out}");

        let md = item_md(&jobs).await;
        assert_eq!(
            md[block::WAITING_ON],
            CAR,
            "the FULL id, not the prefix typed"
        );
        assert_eq!(md[block::WAITING_ON_STEP], "merged");
        assert_eq!(md[block::WAITING_ON_WHY], "after the pull seat");
        assert_eq!(md[block::WAITING_ON_BY], "claude-b@algedonic.dev");
        assert_eq!(md[block::WAITING_ON_AT], AT);
        assert_eq!(block::describe(&md).as_deref(), Some("b13b8de9:merged"));

        // The same block again writes nothing; a different one is
        // refused until this one ends.
        let again = block_item(&wire, ITEM, "b13b8de9:merged", "again", AT)
            .await
            .expect("idempotent");
        assert!(again.contains("nothing written"), "{again}");
        assert_eq!(
            item_md(&jobs).await[block::WAITING_ON_WHY],
            "after the pull seat"
        );
        let err = block_item(&wire, ITEM, "35f828cf", "another", AT)
            .await
            .expect_err("already blocked");
        assert!(err.to_string().contains("boss unblock"), "{err}");

        let out = unblock_item(&wire, ITEM, "landed by hand", AT)
            .await
            .expect("ended");
        assert!(out.contains("no longer waits on b13b8de9:merged"), "{out}");
        let md = item_md(&jobs).await;
        assert_eq!(md[block::WAITING_ON], "");
        assert!(md.get(block::WAITING_ON_STEP).is_none(), "{md}");
        assert_eq!(md[block::WAITING_ON_CLEARED]["step"], "merged");
        assert_eq!(md[block::WAITING_ON_CLEARED]["why"], "landed by hand");
        assert_eq!(
            md[block::WAITING_ON_CLEARED]["blocked_why"],
            "after the pull seat"
        );
        let err = unblock_item(&wire, ITEM, "again", AT)
            .await
            .expect_err("nothing to end");
        assert!(err.to_string().contains("waits on nothing"), "{err}");
    }

    /// A whole-packet block waits for the close: no step is recorded.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_job_level_block_records_no_step() {
        let (base, jobs) = serve(json!({})).await;
        let wire = Wire::at(base, named()).unwrap();
        let out = block_item(&wire, ITEM, CAR, "after the car closes", AT)
            .await
            .expect("recorded");
        assert!(out.contains("when b13b8de9 closes"), "{out}");
        let md = item_md(&jobs).await;
        assert_eq!(md[block::WAITING_ON], CAR);
        assert_eq!(block::waits_on_step(&md), None);
    }

    /// The refusals, each before any write: a done step, an unknown
    /// step (naming the ones the blocker has), itself, and a cycle
    /// through the blocker's own wait.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_done_blocker_an_unknown_step_itself_and_a_cycle_are_refused() {
        // OTHER already waits on ITEM: blocking ITEM on OTHER closes a loop.
        let (base, jobs) = serve(json!({ "waiting_on": ITEM })).await;
        let wire = Wire::at(base, named()).unwrap();

        let err = block_item(&wire, ITEM, "b13b8de9:ci", "w", AT)
            .await
            .expect_err("done step");
        assert!(err.to_string().contains("already completed"), "{err}");

        let err = block_item(&wire, ITEM, "b13b8de9:proven", "w", AT)
            .await
            .expect_err("no such step");
        let e = err.to_string();
        assert!(
            e.contains("no `proven` step") && e.contains("merged") && e.contains("ci"),
            "names the steps the blocker has: {e}"
        );

        let err = block_item(&wire, ITEM, ITEM, "w", AT)
            .await
            .expect_err("itself");
        assert!(err.to_string().contains("itself"), "{err}");

        let err = block_item(&wire, ITEM, OTHER, "w", AT)
            .await
            .expect_err("a cycle");
        assert!(err.to_string().contains("a cycle"), "{err}");

        assert_eq!(item_md(&jobs).await, json!({}), "nothing was written");
    }

    /// THE PREDECESSOR IS JUDGED AT THE WRITE (review 9a79128e, finding
    /// 1). The blocker's `merged` step completes after the verb judged it
    /// pending and before its write lands. The completion's wake has
    /// already run and found no waiter, so a block that landed now would
    /// wait for an event that has passed: the verb judges the blocker
    /// again after its own write, and rolls the block back on the record.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_blocker_step_completing_under_the_write_is_rolled_back_and_refused() {
        let (base, jobs) = serve_drifting(json!({}), Drift::StepCompletes).await;
        let wire = Wire::at(base, named()).unwrap();
        let err = block_item(&wire, ITEM, "b13b8de9:merged", "after the car", AT)
            .await
            .expect_err("the step completed under the write");
        let e = err.to_string();
        assert!(
            e.contains("already completed") && e.contains("rolled back"),
            "{e}"
        );
        let md = item_md(&jobs).await;
        assert_eq!(block::waits_on(&md), None, "nothing waits: {md}");
        assert_eq!(md[block::WAITING_ON_CLEARED]["step"], "merged", "{md}");
        assert!(
            md[block::WAITING_ON_CLEARED]["why"]
                .as_str()
                .is_some_and(|w| w.contains("rolled back")),
            "the rollback says why on the record: {md}"
        );
    }

    /// The graph, judged at the write the same way: CAR comes to wait on
    /// ITEM after the verb walked CAR's chain, so the block it lands
    /// closes a loop nobody would wake.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cycle_closing_under_the_write_is_rolled_back_and_refused() {
        let (base, jobs) = serve_drifting(json!({}), Drift::CycleCloses).await;
        let wire = Wire::at(base, named()).unwrap();
        let err = block_item(&wire, ITEM, CAR, "after the car closes", AT)
            .await
            .expect_err("a cycle closed under the write");
        let e = err.to_string();
        assert!(e.contains("a cycle") && e.contains("rolled back"), "{e}");
        assert_eq!(block::waits_on(&item_md(&jobs).await), None);
    }

    /// THE OUTGOING EDGE IS JUDGED AT THE WRITE (finding 1). Another
    /// writer blocked ITEM on OTHER after the verb read ITEM free: the
    /// verb's write must take nothing, and OTHER's block — its why with
    /// it — stays exactly as that writer left it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_block_recorded_under_the_write_is_not_replaced() {
        let (base, jobs) = serve_drifting(json!({}), Drift::ItemReblocked).await;
        let wire = Wire::at(base, named()).unwrap();
        let err = block_item(&wire, ITEM, "b13b8de9:merged", "after the car", AT)
            .await
            .expect_err("the item moved under the write");
        assert!(err.to_string().contains("moved under the write"), "{err}");
        let md = item_md(&jobs).await;
        assert_eq!(block::waits_on(&md), Some(OTHER), "{md}");
        assert_eq!(md[block::WAITING_ON_WHY], "another writer's block");
        assert_eq!(block::waits_on_step(&md), None);
    }

    /// And `boss unblock` ends only the block it read: a replacement
    /// recorded between its read and its write stays.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_unblock_does_not_end_a_block_that_replaced_the_one_it_read() {
        let (base, jobs) = serve_drifting(json!({}), Drift::ItemReblocked).await;
        let mut item = jobs.get_job(&id(ITEM)).await.unwrap().unwrap();
        item.metadata = block::block_patch(CAR, Some("merged"), "the first block", "agent-a", AT);
        jobs.update_job(&item).await.unwrap();
        let wire = Wire::at(base, named()).unwrap();
        let err = unblock_item(&wire, ITEM, "ended by hand", AT)
            .await
            .expect_err("the item moved under the write");
        assert!(err.to_string().contains("moved under the write"), "{err}");
        let md = item_md(&jobs).await;
        assert_eq!(block::waits_on(&md), Some(OTHER), "{md}");
        assert!(md.get(block::WAITING_ON_CLEARED).is_none(), "{md}");
    }

    /// A closed blocker is done: nothing would ever wake the item.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_closed_blocker_is_refused() {
        let (base, jobs) = serve(json!({})).await;
        let other = JobId::from_uuid(uuid::Uuid::parse_str(OTHER).unwrap());
        let mut closed = jobs.get_job(&other).await.unwrap().unwrap();
        closed.status = JobStatus::Closed;
        jobs.update_job(&closed).await.unwrap();
        let wire = Wire::at(base, named()).unwrap();
        let err = block_item(&wire, ITEM, OTHER, "w", AT)
            .await
            .expect_err("closed");
        assert!(err.to_string().contains("the blocker is closed"), "{err}");
        assert_eq!(item_md(&jobs).await, json!({}));
    }

    async fn lowered(jobs: &boss_jobs::InMemoryJobs) {
        let mut item = jobs.get_job(&id(ITEM)).await.unwrap().unwrap();
        item.priority = Priority::Standard;
        jobs.update_job(&item).await.unwrap();
    }

    /// A WAIT FOR A DATE (backlog f1e06d91): 7fe00359 and 312c9917 waited
    /// only for a day, `--on` takes a packet, and each pull opened a run on
    /// them. Recorded under the agent's own id, read as deferred by the
    /// pulls' predicate, and ended on the record beside a block it leaves.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_dated_wait_is_recorded_read_and_ended_on_the_record() {
        let (base, jobs) = serve(json!({})).await;
        let wire = Wire::at(base, named()).unwrap();
        let defer = || {
            defer_item(
                &wire,
                "5c58d393",
                "2027-01-05",
                "a week of readings",
                None,
                AT,
            )
        };

        let urgent = defer().await.unwrap_err().to_string();
        assert!(urgent.contains("is urgent"), "{urgent}");
        assert_eq!(item_md(&jobs).await, json!({}), "nothing written");

        lowered(&jobs).await;
        let out = defer().await.expect("recorded");
        assert!(out.contains("deferred until 2027-01-05"), "{out}");
        let row = jobs.get_job(&id(ITEM)).await.unwrap().unwrap();
        assert_eq!(row.metadata[block::WAITING_UNTIL]["by"], "agent-claude-b");
        assert!(matches!(
            block::withheld(&row),
            block::Withheld::Deferred(_)
        ));

        let again = defer().await.unwrap_err().to_string();
        assert!(again.contains("already deferred"), "{again}");
        let packet = unblock_item(&wire, ITEM, "no packet", AT)
            .await
            .unwrap_err();
        assert!(packet.to_string().contains("--until"), "{packet}");

        block_item(&wire, ITEM, "b13b8de9:merged", "both at once", AT)
            .await
            .expect("an item can hold both");
        end_deferral(&wire, ITEM, "the week is read", None, AT)
            .await
            .expect("ended");
        let row = jobs.get_job(&id(ITEM)).await.unwrap().unwrap();
        assert!(row.metadata.get(block::WAITING_UNTIL).is_none());
        let ended = &row.metadata[block::WAITING_UNTIL_CLEARED];
        assert_eq!(ended["was"]["until"], "2027-01-05");
        assert_eq!(ended["why"], "the week is read");
        assert_eq!(block::waits_on(&row.metadata), Some(CAR), "the block stays");
    }

    /// A PERSON'S DECISION (design d77b448d Q1): recorded for them only
    /// with the packet holding their words, and ended only on their words.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_persons_deferral_is_ended_only_on_their_words() {
        let (base, jobs) = serve(json!({})).await;
        lowered(&jobs).await;
        let wire = Wire::at(base, named()).unwrap();
        let said = Some(("emp-1", "35f828cf"));
        defer_item(&wire, ITEM, "the spring", "not now", said, AT)
            .await
            .expect("recorded for them");
        let record = item_md(&jobs).await[block::WAITING_UNTIL].clone();
        assert_eq!(record["decided_by"], "emp-1");
        assert_eq!(record["said_in"], OTHER, "the full id");

        let refused = end_deferral(&wire, ITEM, "I think so", None, AT)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("emp-1") && refused.contains("--said-in"),
            "{refused}"
        );
        assert_eq!(item_md(&jobs).await[block::WAITING_UNTIL], record);
        end_deferral(&wire, ITEM, "they said go", Some("35f828cf"), AT)
            .await
            .expect("on their words");
        assert_eq!(
            item_md(&jobs).await[block::WAITING_UNTIL_CLEARED]["said_in"],
            OTHER
        );
    }

    #[test]
    fn who_may_end_a_deferral() {
        let agents = [json!({ "id": "agent-a", "aliases": ["a@example.test"] })];
        for (decided_by, by, said_in, may) in [
            ("agent-a", "agent-b", None, true),
            ("a@example.test", "agent-b", None, true),
            ("automation:rule:x", "agent-b", None, true),
            ("emp-1", "emp-1", None, true),
            ("emp-1", "agent-a", None, false),
            ("emp-1", "agent-a", Some("35f828cf"), true),
            ("", "agent-a", None, false),
        ] {
            assert_eq!(
                may_end(&agents, decided_by, by, said_in),
                may,
                "{decided_by} {by}"
            );
        }
    }
}
