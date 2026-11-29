//! `boss handoff` and orient's HANDOFF section — a handoff is read and
//! written by verbs (design b40008a0, backlog bb8e56e8). Its key is the
//! ONE replaced `handoff` of design e17c81c9, which supersedes
//! b40008a0's dated key per write.
//!
//! WHY. Until this verb a session inherited its predecessor's state by
//! derivation. The drain (`infra/dev/drain.md` §1.4) listed every
//! work-session with a raw `GET /api/jobs?kind=work-session`, picked
//! its own and the one before it by actor and `started_at` by hand,
//! then chose between `handoff` and the newest dated `handoff_*` key by
//! reading the times in key names; and every wake wrote its handoff
//! with a hand-built `boss-api PATCH`. On 2026-11-25 the 117 sessions
//! in that list weighed 20 MB, and the choice a reader makes is a rule
//! (e17c81c9: `handoff`, else the newest `handoff_*` when it is newer)
//! that lived only in two prompts. A hand-off that is a derivation is a
//! belief about the record; this makes it a read.
//!
//! THE READ — orient's HANDOFF. The caller's two newest work-sessions,
//! found on a picked list paged to `.total` (three keys a row, not the
//! whole packet), then each read whole: the handoff each carries, in
//! full, chosen by [`current_handoff`]. Then each packet the handoffs
//! name by its FULL id, read whole (at most [`ITEM_READ_MAX`]), and
//! each backlog item among them printed with its own newest handoff
//! key. An 8-character prefix is not resolved here: resolving one pages
//! the whole job list, and orient already runs for minutes. `boss
//! handoff --item` resolves a prefix once, at write time, so the
//! handoff names it in full.
//!
//! THE WRITE — `boss handoff --file`. The file is prose, or a JSON
//! object of the keys the drain already writes; the verb adds `at`
//! from the clock and `by` as the actor running it, never a typed
//! value, and writes the one `handoff` key on the caller's own OPEN
//! work-session through the conditional metadata door, which lands it
//! only while the session is still open and reads as the verb read it
//! (review 0f08a780), and confirms it from that write's receipt.
//! Replacing it loses nothing: each write's `jobs.job.updated` event
//! carries the prior row, so `GET /api/jobs/<session>/events` is the
//! history (e17c81c9). It writes no other key — a dated key per write
//! is what grew session 2d013092 to 738,325 bytes.

use anyhow::{Context, Result, bail};
use boss_jobs::conditional_metadata::{Command, Expected, Receipt};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};

use crate::session_window::KIND;

/// The one key a session's handoff lives under (design e17c81c9).
pub(crate) const KEY: &str = "handoff";

/// A handoff over this many bytes is refused before the write. A
/// handoff is a summary and the packet it names is the state (drain.md
/// §1.4): on 2026-11-25 the median handoff value on the record was
/// 958 bytes, while seven replaced `handoff` objects had grown past it
/// to 38-170 KB by accumulating every observation of a session — the
/// packet-budget refusal of e17c81c9 again, one key at a time.
pub(crate) const MAX_BYTES: usize = 64 * 1024;

/// How many of the actor's sessions orient reads whole: the newest
/// (the one a resumed wake continues) and the one before it.
const SESSIONS_READ: usize = 2;

/// How many packets named in full orient reads, so a handoff naming
/// fifty ids costs a bounded number of reads; the rest are counted.
pub(crate) const ITEM_READ_MAX: usize = 12;

const ITEM_KIND: &str = "backlog-item";

#[derive(clap::Subcommand)]
pub enum Cmd {
    /// Write the one `handoff` key on your own open work-session: what
    /// is owed, held and in flight, for whoever wakes next.
    ///
    /// The file is prose, or a JSON object; the verb adds `at` (read
    /// from the clock) and `by` (the actor running it) and refuses a
    /// file that types either. It replaces the last handoff — the one
    /// before is in the session's `/events` — only while the session is
    /// still open and as read, confirmed by the write's receipt. `boss
    /// orient` prints it in its HANDOFF section (design b40008a0).
    Handoff {
        /// The handoff: prose, or a JSON object of named parts. A file,
        /// so prose keeps its backticks (2376b89e).
        #[arg(long)]
        file: std::path::PathBuf,
        /// An item the handoff names (full uuid or 8+ characters),
        /// written in full under `items` so orient reads it back with
        /// its own handoff key. Repeat it for each item.
        #[arg(long = "item")]
        items: Vec<String>,
        /// The work-session to write (full uuid or 8+ characters).
        /// Omit it to take your newest open one. It must be open and
        /// yours.
        #[arg(long)]
        session: Option<String>,
    },
}

/// The handoff a write leaves, built from the file. Pure: `now` is
/// handed in, so the stamp is pinned without a clock.
pub(crate) fn handoff_value(
    text: &str,
    items: &[String],
    actor: &str,
    now: DateTime<Utc>,
) -> Result<Value> {
    let body = text.trim();
    if body.is_empty() {
        bail!("the handoff file is empty: a handoff says what is owed, held and in flight");
    }
    let mut out = match serde_json::from_str::<Value>(body) {
        Ok(Value::Object(parts)) => {
            if let Some(k) = ["at", "by"].into_iter().find(|k| parts.contains_key(*k)) {
                bail!(
                    "the handoff file carries its own `{k}`: the verb writes `at` from the clock \
                     and `by` as the actor running it, never a typed value — remove it"
                );
            }
            if !items.is_empty() && parts.contains_key("items") {
                bail!(
                    "the handoff file carries `items` and --item was given: name the items one way"
                );
            }
            parts
        }
        _ => Map::from_iter([("text".to_string(), json!(body))]),
    };
    out.insert("at".into(), json!(crate::sor_client::stamp(now)));
    out.insert("by".into(), json!(actor));
    if !items.is_empty() {
        out.insert("items".into(), json!(items));
    }
    let value = Value::Object(out);
    let size = value.to_string().len();
    if size > MAX_BYTES {
        bail!(
            "the handoff is {size} bytes, over the {MAX_BYTES}-byte bound: a handoff is a summary \
             and the packets it names are the state — name them (--item) rather than copy them"
        );
    }
    Ok(value)
}

/// The time a `handoff_*` key's name carries, at the precision it
/// carries it: `YYYYMMDD`, `YYYYMMDDHHMM` or `YYYYMMDDHHMMSS` — the
/// first eight digits in it, then six or four after a `T` or `_`. The
/// record holds `handoff_20261118`, `handoff_20261116_1338Z`,
/// `handoff_20261123T1405Z`, `handoff_20261122T160647Z` and prefixed
/// spellings such as `handoff_90b6_FULL_accepted_20261030T2300Z`.
/// Seconds are kept, not cut to the minute: review 7f9ecf05 found a
/// key 46 s newer than a `handoff`'s `at` read as the same minute and
/// hidden behind the older entry.
fn key_stamp(key: &str) -> Option<String> {
    let rest = key.strip_prefix(KEY)?.strip_prefix('_')?;
    let start = (0..rest.len()).find(|&i| {
        rest.get(i..i + 8)
            .is_some_and(|w| w.bytes().all(|b| b.is_ascii_digit()))
    })?;
    let after = &rest[start + 8..];
    let after = after.strip_prefix(['T', '_']).unwrap_or(after);
    let digits = after.bytes().take_while(u8::is_ascii_digit).count();
    let time = match digits {
        6.. => &after[..6],
        4 | 5 => &after[..4],
        _ => "",
    };
    Some(format!("{}{time}", &rest[start..start + 8]))
}

/// A replaced `handoff`'s own `at`, as `YYYYMMDDHHMMSS` — cut to a
/// key's precision before the two are compared.
fn at_stamp(v: &Value) -> Option<String> {
    let at = DateTime::parse_from_rfc3339(text(v, "at")?).ok()?;
    Some(at.with_timezone(&Utc).format("%Y%m%d%H%M%S").to_string())
}

/// Is a dated key newer than an `at`, judged at the key's own
/// precision? A minute key in the `at`'s own minute, or a bare date on
/// its own day, cannot say which came first, so it is not newer.
fn newer_than(key: &str, at: &str) -> bool {
    at.get(..key.len()).is_some_and(|cut| key > cut)
}

/// The order of dated keys among themselves: a coarser key reads as
/// the start of its minute or day, so a seconds key orders inside it.
fn sort_stamp(key: &str) -> String {
    format!("{key:0<14}")
}

/// The handoff a reader takes off a packet's metadata (e17c81c9):
/// `handoff`, unless a dated `handoff_*` key is newer than its `at`.
pub(crate) fn current_handoff(md: &Value) -> Option<(String, &Value)> {
    let obj = md.as_object()?;
    let newest_dated = obj
        .iter()
        .filter(|(_, v)| !v.is_null())
        .filter_map(|(k, v)| key_stamp(k).map(|s| (s, k, v)))
        .max_by(|a, b| (sort_stamp(&a.0), a.1).cmp(&(sort_stamp(&b.0), b.1)));
    match (obj.get(KEY).filter(|v| !v.is_null()), newest_dated) {
        (Some(plain), Some((s, k, v))) if at_stamp(plain).is_some_and(|p| newer_than(&s, &p)) => {
            Some((k.clone(), v))
        }
        (Some(plain), _) => Some((KEY.to_string(), plain)),
        (None, Some((_, k, v))) => Some((k.clone(), v)),
        (None, None) => None,
    }
}

/// Every full packet id named anywhere in a value, once, in order —
/// lower-cased, and only where it stands alone (not inside a longer
/// run of hex and hyphens).
pub(crate) fn named_ids(v: &Value) -> Vec<String> {
    let flat = v.to_string();
    let b = flat.as_bytes();
    let joins = |c: u8| c.is_ascii_hexdigit() || c == b'-';
    (0..b.len().saturating_sub(35))
        .filter(|&i| i == 0 || !joins(b[i - 1]))
        .filter(|&i| b.get(i + 36).is_none_or(|&c| !joins(c)))
        .filter_map(|i| flat.get(i..i + 36))
        .filter(|c| crate::job::looks_like_uuid(c))
        .map(str::to_ascii_lowercase)
        .fold(Vec::new(), |mut seen, id| {
            if !seen.contains(&id) {
                seen.push(id);
            }
            seen
        })
}

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// A row's metadata: whole on a packet, `picked` on a picked list row.
fn md_of(row: &Value) -> &Value {
    row.get("metadata")
        .filter(|m| m.is_object())
        .or_else(|| row.get("picked"))
        .unwrap_or(&Value::Null)
}

fn short(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

/// The ids of the actor's newest sessions, newest first — or the one
/// line saying why there are none to read.
pub(crate) fn sessions_to_read(rows: &[Value], actor: &str) -> Result<Vec<String>, String> {
    if rows.is_empty() {
        return Err(format!(
            "  HANDOFF — the {KIND} list answered 0 rows: a wrong target or a denied scope answers \
             0 too, so this is not read as no handoff"
        ));
    }
    let started = |r: &Value| {
        text(md_of(r), "started_at")
            .or_else(|| text(r, "opened_at"))
            .unwrap_or("")
            .to_string()
    };
    let mut mine: Vec<&Value> = rows.iter().filter(|r| is_actors(md_of(r), actor)).collect();
    if mine.is_empty() {
        return Err(format!(
            "  HANDOFF — none of the {} {KIND}(s) read names {actor} as its actor or opener",
            rows.len()
        ));
    }
    mine.sort_by_key(|r| std::cmp::Reverse(started(r)));
    Ok(mine
        .into_iter()
        .take(SESSIONS_READ)
        .filter_map(|r| r.get("id").and_then(Value::as_str).map(str::to_string))
        .collect())
}

/// The actor's, by either spelling: the hook writes `actor`, the door
/// stamps `opened_by`, and an alias makes them differ (eaf1cfac).
fn is_actors(md: &Value, actor: &str) -> bool {
    text(md, "actor") == Some(actor) || text(md, "opened_by") == Some(actor)
}

/// A handoff, line by line: prose as it was written, an object part by
/// part (`at` and `by` ride in the heading), anything else as JSON.
fn render(v: &Value) -> Vec<String> {
    match v {
        Value::String(s) => s.lines().map(str::to_string).collect(),
        Value::Object(parts) => parts
            .iter()
            .filter(|(k, _)| !matches!(k.as_str(), "at" | "by"))
            .flat_map(|(k, part)| match part {
                Value::String(s) if !s.contains('\n') => vec![format!("{k}: {s}")],
                Value::String(s) => std::iter::once(format!("{k}:"))
                    .chain(s.lines().map(|l| format!("  {l}")))
                    .collect(),
                other => vec![format!("{k}: {other}")],
            })
            .collect(),
        other => vec![other.to_string()],
    }
}

/// `, at T by A` when a handoff carries them.
fn stamp_of(v: &Value) -> String {
    let mut out = String::new();
    if let Some(at) = text(v, "at") {
        out.push_str(&format!(", at {at}"));
    }
    if let Some(by) = text(v, "by") {
        out.push_str(&format!(" by {by}"));
    }
    out
}

/// One session's lines: its handoff in full, or that it carries none.
pub(crate) fn session_block(label: &str, id: &str, job: &Result<Value, String>) -> Vec<String> {
    let job = match job {
        Ok(j) => j,
        Err(e) => return vec![format!("    {label} {} — unread: {e}", short(id))],
    };
    let md = md_of(job);
    let head = format!(
        "    {label} {} ({}, started {})",
        short(id),
        text(job, "status").unwrap_or("?"),
        text(md, "started_at").unwrap_or("?")
    );
    match current_handoff(md) {
        None => vec![format!("{head}: carries no handoff")],
        Some((key, v)) => std::iter::once(format!("{head}: {key}{}", stamp_of(v)))
            .chain(render(v).into_iter().map(|l| format!("      {l}")))
            .collect(),
    }
}

/// The packets the handoffs name in full, and each item's own handoff.
pub(crate) fn items_block(
    named: &[String],
    reads: &[(String, Result<Value, String>)],
) -> Vec<String> {
    if named.is_empty() {
        return vec![
            "    ITEMS — the handoff names no packet by its full id (boss handoff --item writes \
             an item in full)"
                .into(),
        ];
    }
    let is_item =
        |r: &Result<Value, String>| r.as_ref().is_ok_and(|j| text(j, "kind") == Some(ITEM_KIND));
    let items = reads.iter().filter(|(_, r)| is_item(r)).count();
    let unread = reads.iter().filter(|(_, r)| r.is_err()).count();
    let cut = if reads.len() < named.len() {
        format!("; CUT: the first {} read", reads.len())
    } else {
        String::new()
    };
    let head = format!(
        "    ITEMS — {items} backlog item(s) among the {} packet(s) the handoff names in full ({} \
         other, {unread} unread{cut})",
        named.len(),
        reads.len() - items - unread
    );
    std::iter::once(head)
        .chain(reads.iter().flat_map(|(id, r)| match r {
            Err(e) => vec![format!("      {} — unread: {e}", short(id))],
            Ok(j) if text(j, "kind") == Some(ITEM_KIND) => {
                let line = format!(
                    "      {} {}  {}",
                    short(id),
                    text(j, "status").unwrap_or("?"),
                    text(j, "title").unwrap_or("?")
                );
                let own = match current_handoff(md_of(j)) {
                    None => vec!["        no handoff key of its own".to_string()],
                    Some((key, v)) => match render(v).as_slice() {
                        [one] => vec![format!("        {key}: {one}")],
                        many => std::iter::once(format!("        {key}:"))
                            .chain(many.iter().map(|l| format!("          {l}")))
                            .collect(),
                    },
                };
                std::iter::once(line).chain(own).collect()
            }
            Ok(_) => Vec::new(),
        }))
        .collect()
}

/// A write goes only onto the caller's own open work-session.
pub(crate) fn own_open_session(job: &Value, actor: &str) -> Result<()> {
    let id = text(job, "id").unwrap_or("?");
    let kind = text(job, "kind").unwrap_or("?");
    if kind != KIND {
        bail!("{id} is a {kind}, not a {KIND}: a handoff goes on a session");
    }
    let status = text(job, "status").unwrap_or("?");
    if status != "open" {
        bail!(
            "{id} is {status}: a {status} session takes no handoff — open a successor naming it \
             as previous_session (infra/dev/drain.md) and write there"
        );
    }
    let md = md_of(job);
    if !is_actors(md, actor) {
        bail!(
            "{id} is {}'s session, not {actor}'s: a handoff goes on your own",
            text(md, "actor")
                .or_else(|| text(md, "opened_by"))
                .unwrap_or("?")
        );
    }
    Ok(())
}

/// The picked page of every work-session, paged on `total` by the caller.
fn sessions_path(offset: usize) -> String {
    format!(
        "/api/jobs?kind={KIND}&limit={}&offset={offset}&pick=actor,opened_by,started_at",
        crate::train::PAGE_LIMIT
    )
}

/// One packet, whole — its failure as text, for a line that says so.
async fn read(http: &crate::machine_http::MachineClient, id: &str) -> Result<Value, String> {
    crate::sor_client::api(http, reqwest::Method::GET, &format!("/api/jobs/{id}"), None)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "the read answered no body".to_string())
}

/// The section `boss orient` prints.
pub(crate) async fn section(http: &crate::machine_http::MachineClient) -> Vec<String> {
    let Some(actor) = crate::identity::caller().map(|c| c.id) else {
        return vec![
            "  HANDOFF — unread: nothing names the actor running this (BOSS_ACTOR or the actor \
             file), so whose handoff is unknown"
                .into(),
        ];
    };
    let rows = crate::train::list_all_pages(|offset| async move {
        crate::sor_client::api(http, reqwest::Method::GET, &sessions_path(offset), None).await
    })
    .await;
    let rows = match rows {
        Ok(r) => r,
        Err(e) => return vec![format!("  HANDOFF — unread: {e}")],
    };
    let ids = match sessions_to_read(&rows, &actor) {
        Ok(ids) => ids,
        Err(line) => return vec![line],
    };
    let mut out = vec![format!(
        "  HANDOFF — the handoff on {actor}'s {} newest work-session(s), in full (write one with \
         boss handoff --file)",
        ids.len()
    )];
    let mut handoffs = Vec::new();
    for (i, id) in ids.iter().enumerate() {
        let job = read(http, id).await;
        let label = if i == 0 { "newest" } else { "previous" };
        out.extend(session_block(label, id, &job));
        if let Some((_, v)) = job.as_ref().ok().and_then(|j| current_handoff(md_of(j))) {
            handoffs.push(v.clone());
        }
    }
    let named: Vec<String> = named_ids(&Value::Array(handoffs))
        .into_iter()
        .filter(|n| !ids.contains(n))
        .collect();
    let mut reads = Vec::new();
    for id in named.iter().take(ITEM_READ_MAX) {
        reads.push((id.clone(), read(http, id).await));
    }
    out.extend(items_block(&named, &reads));
    out
}

/// `boss handoff --file`: write the one `handoff` key, read it back.
pub async fn dispatch(cmd: Cmd) -> Result<()> {
    let Cmd::Handoff {
        file,
        items,
        session,
    } = cmd;
    let body =
        std::fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?;
    let actor = crate::identity::caller()
        .map(|c| c.id)
        .context("a handoff is signed by the actor running it: set BOSS_ACTOR")?;
    let http = crate::sor_client::machine_client()?;
    let mut item_ids = Vec::new();
    for r in &items {
        item_ids.push(crate::job::fetch_and_resolve(&http, r).await?);
    }
    let id = match &session {
        Some(s) => crate::job::fetch_and_resolve(&http, s).await?,
        None => {
            let rows = crate::session_window::open_sessions(&http).await?;
            crate::session_window::pick_session(&rows, &actor)
                .and_then(|r| r.get("id").and_then(Value::as_str))
                .map(str::to_string)
                .with_context(|| {
                    format!(
                        "no open {KIND} names {actor} as its actor or opener ({} open): open \
                         one, or name it with --session",
                        rows.len()
                    )
                })?
        }
    };
    let value = handoff_value(&body, &item_ids, &actor, boss_clock_client::wall_now())?;
    let wire = crate::steps::Wire::live()?;
    println!("{}", write(&wire, &id, &actor, value).await?);
    Ok(())
}

/// The command a handoff write sends to the conditional metadata door:
/// the one key, landed only on a row that is still OPEN
/// ([`boss_jobs::conditional_metadata::Command::matches`]) and still
/// reads as `job` read — its handoff, and the two keys that made it the
/// caller's — judged under the write's own row lock. Review 0f08a780:
/// the verb judged open-and-yours on a GET and then sent an unguarded
/// merge, which a close between the two did not stop; a second read
/// cannot close that window, the lock the write takes can.
pub(crate) fn write_command(job: &Value, value: Value) -> Command {
    let md = md_of(job);
    let as_read = |key: &str| match md.get(key) {
        Some(v) => Expected {
            present: true,
            value: v.clone(),
        },
        None => Expected {
            present: false,
            value: Value::Null,
        },
    };
    Command {
        contract_version: 2,
        idempotency_key: uuid::Uuid::new_v4(),
        expected: [KEY, "actor", "opened_by"]
            .into_iter()
            .map(|k| (k.to_string(), as_read(k)))
            .collect(),
        patch: Map::from_iter([(KEY.to_string(), value)]),
        immutable_keys: Vec::new(),
        guarded_keys: Vec::new(),
    }
}

/// Write `value` as the one `handoff` key on session `id`, judged on a
/// fresh read of it — open, and `actor`'s own — and landed only while
/// the row still reads so ([`write_command`]). Confirmed from the
/// door's receipt: the row as the write left it, under the same lock.
pub(crate) async fn write(
    wire: &crate::steps::Wire,
    id: &str,
    actor: &str,
    value: Value,
) -> Result<String> {
    let job = wire
        .call(reqwest::Method::GET, &format!("/api/jobs/{id}"), None)
        .await?
        .with_context(|| format!("reading {id} answered no packet"))?;
    own_open_session(&job, actor)?;
    let command = write_command(&job, value);
    let path = format!("/api/jobs/{id}/metadata/conditional");
    let (status, body) = wire
        .call_answering(
            reqwest::Method::POST,
            &path,
            Some(serde_json::to_value(&command)?),
        )
        .await
        .with_context(|| {
            format!(
                "the handoff write to {id} (command {}) got no answer — it may have landed: read \
                 GET /api/jobs/{id}",
                command.idempotency_key
            )
        })?;
    let said = String::from_utf8_lossy(&body);
    if status == reqwest::StatusCode::CONFLICT {
        bail!(
            "nothing was written: {id} moved between this verb's read and its write — closed, \
             or its handoff or owner changed — and the door lands a handoff only on the open \
             session as read: {}. Read it again; a closed session takes no handoff (open a \
             successor naming it as previous_session)",
            said.trim()
        );
    }
    if !status.is_success() {
        bail!("POST {path} -> {status}: {}", said.trim());
    }
    let receipt: Receipt = serde_json::from_slice(&body)
        .with_context(|| format!("the handoff write to {id} answered no receipt: {said}"))?;
    if receipt.command != command || receipt.job_id.to_string() != id {
        bail!("the handoff write's receipt on {id} is not this command's — nothing to trust");
    }
    let now = serde_json::to_value(&receipt.job)?;
    own_open_session(&now, actor).context(
        "the receipt shows the session the handoff landed on is no longer open and yours",
    )?;
    let sent = Value::Object(command.patch.clone());
    let (_, took) = crate::job::confirm_patch(md_of(&now), &sent);
    if !took {
        bail!(
            "the door answered but {id} does not hold the handoff sent — nothing to trust: {}",
            md_of(&now).get(KEY).unwrap_or(&Value::Null)
        );
    }
    Ok(format!(
        "boss handoff: {id} `{KEY}` at {} written by {actor} — confirmed by the write's receipt \
         on the open session; the handoff it replaced is in GET /api/jobs/{id}/events",
        sent[KEY]["at"].as_str().unwrap_or("?")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    const SESSION: &str = "e10cc629-0000-4000-8000-000000000001";
    const ITEM: &str = "bb8e56e8-0094-40bc-adae-5a3312592463";
    const RUN: &str = "df01b8ea-dadb-4f99-836b-b7bfd135815b";

    /// Prose becomes `text`; `at` is the clock's reading and `by` the
    /// actor running the verb — the two facts a hand-written handoff
    /// typed, and the drain had to be told to read `date -u` for.
    #[test]
    fn a_prose_file_becomes_the_handoff_stamped_from_the_clock() {
        let v = handoff_value(
            "NOW: gate f88e8347 launched\nNEXT: report the run\n\n",
            &[],
            "agent-claude-b",
            at("2026-11-25T07:00:09Z"),
        )
        .unwrap();
        assert_eq!(
            v,
            json!({"at": "2026-11-25T07:00:09Z", "by": "agent-claude-b",
                   "text": "NOW: gate f88e8347 launched\nNEXT: report the run"})
        );
    }

    /// The drain already writes a JSON object of named parts; the verb
    /// keeps them and adds the stamp, and `--item` lands in full.
    #[test]
    fn a_json_object_file_keeps_its_parts_and_names_its_items_in_full() {
        let v = handoff_value(
            r#"{"NOW": "car 187409d8 boarding", "NEXT": "repair 97fac683"}"#,
            &[ITEM.to_string()],
            "agent-codex",
            at("2026-11-25T06:52:25Z"),
        )
        .unwrap();
        assert_eq!(
            v,
            json!({"NOW": "car 187409d8 boarding", "NEXT": "repair 97fac683",
                   "at": "2026-11-25T06:52:25Z", "by": "agent-codex", "items": [ITEM]})
        );
    }

    /// A typed time is refused, never kept: the time is the clock's. An
    /// empty file and one past the bound are refused before any write.
    #[test]
    fn a_typed_stamp_an_empty_file_and_an_oversized_one_are_refused() {
        let now = at("2026-11-25T07:00:00Z");
        for typed in [
            r#"{"at": "2026-11-25T06:00:00Z"}"#,
            r#"{"by": "emp-david"}"#,
        ] {
            let e = handoff_value(typed, &[], "agent-claude-b", now).unwrap_err();
            assert!(e.to_string().contains("never a typed value"), "{e}");
        }
        let e = handoff_value(
            r#"{"items": []}"#,
            &[ITEM.to_string()],
            "agent-claude-b",
            now,
        )
        .unwrap_err();
        assert!(e.to_string().contains("one way"), "{e}");
        assert!(handoff_value("  \n", &[], "agent-claude-b", now).is_err());
        let big = "x".repeat(MAX_BYTES + 1);
        let e = handoff_value(&big, &[], "agent-claude-b", now).unwrap_err();
        assert!(e.to_string().contains(&MAX_BYTES.to_string()), "{e}");
    }

    /// e17c81c9's reader rule, on the key shapes measured on the record
    /// 2026-11-25: `handoff`, unless a dated key is newer than its
    /// `at`; with no `handoff`, the newest dated key whatever its
    /// spelling (`_HHMMZ`, `THHMMZ`, a bare date, a prefix before it).
    #[test]
    fn the_reader_takes_handoff_unless_a_dated_key_is_newer() {
        let md = json!({
            "handoff": {"at": "2026-11-16T12:00:00Z", "text": "old"},
            "handoff_20261116_1157Z": "older",
            "handoff_20261116_1338Z": "newest",
        });
        assert_eq!(
            current_handoff(&md),
            Some(("handoff_20261116_1338Z".to_string(), &json!("newest")))
        );
        let md = json!({
            "handoff": {"at": "2026-11-17T09:00:00Z", "text": "current"},
            "handoff_20261116_1338Z": "left over",
        });
        assert_eq!(current_handoff(&md).unwrap().0, "handoff");
        let md = json!({
            "handoff_20261118": "a day",
            "handoff_90b6_FULL_accepted_20261030T2300Z": "prefixed",
            "handoff_20261123T1405Z": "newest",
            "handoff_20261123T1352Z": "earlier that hour",
            "handoffs_seen": 3,
        });
        assert_eq!(current_handoff(&md).unwrap().0, "handoff_20261123T1405Z");
        assert_eq!(current_handoff(&json!({"actor": "agent-codex"})), None);
    }

    /// Review 7f9ecf05 (car 05d28e1e): the reader dropped seconds on
    /// both sides, so a `handoff` at 16:06:01Z and a legacy
    /// `handoff_20261122T160647Z` written 46 s later read as the same
    /// minute, and the strict newer-than kept the OLDER `handoff`. Each
    /// key is compared at the precision its own name carries: seconds
    /// against seconds, a minute against the `at`'s minute, a bare date
    /// against its day.
    #[test]
    fn a_dated_key_is_compared_at_the_precision_its_name_carries() {
        let plain = json!({"at": "2026-11-22T16:06:01Z", "text": "fixed"});
        let with = |key: &str| {
            let mut md = json!({"handoff": plain.clone()});
            md[key] = json!("dated");
            md
        };
        // Newer by seconds, in the same minute: the dated key is current.
        assert_eq!(
            current_handoff(&with("handoff_20261122T160647Z"))
                .unwrap()
                .0,
            "handoff_20261122T160647Z"
        );
        // Older by one second, in the same minute: `handoff` stays.
        assert_eq!(
            current_handoff(&with("handoff_20261122T160600Z"))
                .unwrap()
                .0,
            "handoff"
        );
        // A minute key in the `at`'s own minute is not newer than it,
        // and a bare date on the `at`'s own day is not either.
        for same in ["handoff_20261122T1606Z", "handoff_20261122"] {
            assert_eq!(current_handoff(&with(same)).unwrap().0, "handoff", "{same}");
        }
        // The next minute, and the next day, are.
        for later in ["handoff_20261122T1607Z", "handoff_20261123"] {
            assert_eq!(current_handoff(&with(later)).unwrap().0, later);
        }
        // Among dated keys a seconds-bearing key orders inside its minute.
        let md = json!({
            "handoff_20261122T1606Z": "the minute",
            "handoff_20261122T160647Z": "46 s into it",
        });
        assert_eq!(current_handoff(&md).unwrap().0, "handoff_20261122T160647Z");
        // Each spelling on the record keeps the precision it carries.
        for (key, stamp) in [
            ("handoff_20261122T160647Z", "20261122160647"),
            ("handoff_20261116_1338Z", "202611161338"),
            ("handoff_90b6_FULL_accepted_20261030T2300Z", "202610302300"),
            ("handoff_20261118", "20261118"),
        ] {
            assert_eq!(key_stamp(key).as_deref(), Some(stamp), "{key}");
        }
        assert_eq!(key_stamp("handoff"), None);
    }

    /// Only a FULL id is a name orient can read without paging the job
    /// list; a prefix is left to the prose. Each once, in order.
    #[test]
    fn every_full_id_a_handoff_names_is_found_once_in_order() {
        let v = json!([
            {"text": format!("run {RUN} built item {ITEM}; car 187409d8 boarding; again {RUN}")},
            {"items": [ITEM.to_uppercase()], "sha": format!("{RUN}0")},
        ]);
        assert_eq!(named_ids(&v), vec![RUN.to_string(), ITEM.to_string()]);
        assert!(named_ids(&json!("no ids — 187409d8 only")).is_empty());
    }

    /// The actor's sessions are found by either spelling (the hook's
    /// `actor`, the door's `opened_by`), newest first, two of them; a
    /// list that answered nothing is not read as no handoff.
    #[test]
    fn the_actors_two_newest_sessions_are_chosen_and_an_empty_read_says_so() {
        let row = |id: &str, actor: &str, opener: &str, started: &str| {
            json!({"id": id, "kind": KIND, "picked":
                   {"actor": actor, "opened_by": opener, "started_at": started}})
        };
        let rows = vec![
            row(
                "old",
                "claude-b@algedonic.dev",
                "agent-claude-b",
                "2026-11-18T14:30:41Z",
            ),
            row(
                "codex",
                "agent-codex",
                "agent-codex",
                "2026-11-18T17:01:04Z",
            ),
            row(
                "new",
                "claude-b@algedonic.dev",
                "agent-claude-b",
                "2026-11-18T15:57:00Z",
            ),
            row(
                "mid",
                "claude-b@algedonic.dev",
                "agent-claude-b",
                "2026-11-18T15:54:32Z",
            ),
        ];
        assert_eq!(
            sessions_to_read(&rows, "agent-claude-b").unwrap(),
            vec!["new".to_string(), "mid".to_string()]
        );
        assert_eq!(
            sessions_to_read(&rows, "claude-b@algedonic.dev").unwrap(),
            vec!["new".to_string(), "mid".to_string()]
        );
        let none = sessions_to_read(&rows, "emp-david").unwrap_err();
        assert!(none.contains("none of the 4"), "{none}");
        let empty = sessions_to_read(&[], "agent-claude-b").unwrap_err();
        assert!(empty.contains("not read as no handoff"), "{empty}");
    }

    #[test]
    fn a_session_block_prints_the_handoff_in_full_and_says_when_there_is_none() {
        let job = Ok(
            json!({"id": SESSION, "kind": KIND, "status": "open", "metadata": {
            "started_at": "2026-11-18T15:57:00Z",
            "handoff": {"at": "2026-11-25T06:54:00Z", "by": "agent-claude-b",
                        "text": "NOW: claimed bb8e56e8\nNEXT: gate it"}}}),
        );
        let lines = session_block("newest", SESSION, &job);
        assert_eq!(
            lines,
            vec![
                "    newest e10cc629 (open, started 2026-11-18T15:57:00Z): handoff, at \
                 2026-11-25T06:54:00Z by agent-claude-b"
                    .to_string(),
                "      text:".to_string(),
                "        NOW: claimed bb8e56e8".to_string(),
                "        NEXT: gate it".to_string(),
            ]
        );
        let bare =
            Ok(json!({"status": "closed", "metadata": {"started_at": "2026-11-18T15:54:32Z"}}));
        assert_eq!(
            session_block("previous", SESSION, &bare),
            vec![
                "    previous e10cc629 (closed, started 2026-11-18T15:54:32Z): carries no handoff"
                    .to_string()
            ]
        );
        assert_eq!(
            session_block("newest", SESSION, &Err("HTTP 503".into())),
            vec!["    newest e10cc629 — unread: HTTP 503".to_string()]
        );
    }

    /// Each backlog item named in full, with its own newest handoff
    /// key; other packets and failed reads are counted, never dropped.
    #[test]
    fn the_items_block_prints_each_items_own_handoff_and_counts_the_rest() {
        let gate = "f88e8347-0000-4000-8000-000000000002";
        let named = vec![ITEM.to_string(), RUN.to_string(), gate.to_string()];
        let reads = vec![
            (
                ITEM.to_string(),
                Ok(json!({"kind": ITEM_KIND, "status": "open",
                          "title": "boss orient does not show the previous session handoff keys",
                          "metadata": {"handoff_20261118": "triaged; design b40008a0 decided"}})),
            ),
            (
                RUN.to_string(),
                Ok(json!({"kind": "agent-run", "status": "open"})),
            ),
            (gate.to_string(), Err("HTTP 404".to_string())),
        ];
        let lines = items_block(&named, &reads);
        assert_eq!(
            lines,
            vec![
                "    ITEMS — 1 backlog item(s) among the 3 packet(s) the handoff names in full \
                 (1 other, 1 unread)"
                    .to_string(),
                "      bb8e56e8 open  boss orient does not show the previous session handoff keys"
                    .to_string(),
                "        handoff_20261118: triaged; design b40008a0 decided".to_string(),
                "      f88e8347 — unread: HTTP 404".to_string(),
            ]
        );
        let cut = items_block(&named, &reads[..1]);
        assert!(cut[0].contains("CUT: the first 1 read"), "{cut:?}");
        let none = items_block(&[], &[]);
        assert_eq!(none.len(), 1);
        assert!(none[0].contains("boss handoff --item"), "{none:?}");
    }

    /// The write's one target: the caller's own session, still open.
    #[test]
    fn a_write_goes_only_onto_the_callers_own_open_session() {
        let session = |status: &str, actor: &str| {
            json!({"id": SESSION, "kind": KIND, "status": status,
                   "metadata": {"actor": actor, "opened_by": "agent-claude-b"}})
        };
        own_open_session(&session("open", "claude-b@algedonic.dev"), "agent-claude-b").unwrap();
        own_open_session(
            &session("open", "claude-b@algedonic.dev"),
            "claude-b@algedonic.dev",
        )
        .unwrap();
        let e =
            own_open_session(&session("closed", "agent-claude-b"), "agent-claude-b").unwrap_err();
        assert!(e.to_string().contains("previous_session"), "{e}");
        let e = own_open_session(&session("open", "claude-b@algedonic.dev"), "agent-codex")
            .unwrap_err();
        assert!(e.to_string().contains("your own"), "{e}");
        let e = own_open_session(
            &json!({"kind": ITEM_KIND, "status": "open", "metadata": {"actor": "agent-claude-b"}}),
            "agent-claude-b",
        )
        .unwrap_err();
        assert!(e.to_string().contains("not a work-session"), "{e}");
    }

    /// The REAL jobs router over an in-memory store, holding one open
    /// work-session of `agent-claude-b`. With `close_before_write`, a
    /// layer closes that session in front of the first request that is
    /// not a read — after the verb's own GET judged it open, before its
    /// write reaches the door: the interleaving review 0f08a780 named.
    async fn serve_one_session(
        close_before_write: bool,
    ) -> (
        String,
        std::sync::Arc<boss_jobs::InMemoryJobs>,
        boss_core::job::JobId,
    ) {
        use boss_core::job::{Job, JobStatus, Priority, Subject};
        use boss_jobs::JobsRepository;
        use boss_policy_client::{Action, FakePolicyClient, Resource, Scope};
        use std::sync::Arc;
        let jobs = Arc::new(boss_jobs::InMemoryJobs::new());
        let bus = boss_testing::RecordingEventBus::new();
        let bus_dyn: Arc<dyn boss_core::port::EventBus> = bus.clone();
        let policy = Arc::new(
            FakePolicyClient::builder()
                .allow("platform-admin", Action::Read, Resource::job(), Scope::All)
                .allow(
                    "platform-admin",
                    Action::Update,
                    Resource::job(),
                    Scope::All,
                )
                .build(),
        );
        let state = boss_jobs::http::JobsApiState::minimal(
            jobs.clone(),
            bus,
            boss_core::publisher::DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        );
        let mut session = Job::new(
            KIND,
            Subject::new("custom", "drain"),
            "Algedonic drain",
            "agent-claude-b",
            Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 11, 26).unwrap(),
        );
        session.status = JobStatus::Open;
        session.metadata = json!({"actor": "agent-claude-b", "opened_by": "agent-claude-b",
                                  "started_at": "2026-11-26T10:00:00Z"});
        jobs.create_job(&session).await.unwrap();
        let id = session.id;
        let closer = jobs.clone();
        let closed = Arc::new(std::sync::atomic::AtomicBool::new(!close_before_write));
        let app = boss_jobs::http::router(state).layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let closer = closer.clone();
                let closed = closed.clone();
                let session = session.clone();
                async move {
                    if request.method() != reqwest::Method::GET
                        && !closed.swap(true, std::sync::atomic::Ordering::SeqCst)
                    {
                        let mut now = closer.get_job(&session.id).await.unwrap().unwrap();
                        now.status = JobStatus::Closed;
                        now.closed_on =
                            Some(chrono::NaiveDate::from_ymd_opt(2026, 11, 26).unwrap());
                        closer.update_job(&now).await.unwrap();
                    }
                    next.run(request).await
                }
            },
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (base, jobs, id)
    }

    fn claude_b_wire(base: String) -> crate::steps::Wire {
        crate::steps::Wire::at(
            base,
            Some(crate::identity::Caller {
                id: "agent-claude-b".into(),
                source: crate::identity::Source::Env,
            }),
        )
        .unwrap()
    }

    /// Review 0f08a780 (car 05d28e1e), blocking: the verb read the
    /// session open and then sent an UNGUARDED merge, which the door
    /// lands on a closed packet, and its read-back then printed success
    /// on it. The session here closes between that read and the write.
    /// The write must refuse, and the closed session must hold no
    /// handoff — a guard at the write's own lock, not a second read.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_session_closed_between_the_read_and_the_write_takes_no_handoff() {
        use boss_jobs::JobsRepository;
        let (base, jobs, id) = serve_one_session(true).await;
        let value = json!({"at": "2026-11-26T11:00:00Z", "by": "agent-claude-b", "text": "late"});
        let said = write(
            &claude_b_wire(base),
            &id.to_string(),
            "agent-claude-b",
            value,
        )
        .await;
        let session = jobs.get_job(&id).await.unwrap().unwrap();
        assert_eq!(session.status, boss_core::job::JobStatus::Closed);
        assert_eq!(
            session.metadata.get(KEY),
            None,
            "the closed session took the handoff; the verb said {said:?}"
        );
        let e = format!("{:#}", said.unwrap_err());
        assert!(e.contains("nothing was written"), "{e}");
    }

    /// The command the write sends pins what its read judged — the
    /// handoff as read, and both ownership keys — and the door's own
    /// predicate refuses it once the row closed or any of those moved:
    /// a second handoff written in between is not overwritten blind.
    #[test]
    fn the_write_command_lands_only_on_the_open_session_as_read() {
        use boss_core::job::{Job, JobStatus, Priority, Subject};
        let read = json!({"id": SESSION, "kind": KIND, "status": "open", "metadata":
                          {"actor": "agent-claude-b", "handoff": {"text": "before"}}});
        let value = json!({"at": "2026-11-26T11:00:00Z", "by": "agent-claude-b", "text": "x"});
        let command = write_command(&read, value.clone());
        command.validate().unwrap();
        assert_eq!(command.patch, Map::from_iter([(KEY.to_string(), value)]));
        assert_eq!(
            serde_json::to_value(&command.expected).unwrap(),
            json!({"actor": {"present": true, "value": "agent-claude-b"},
                   "handoff": {"present": true, "value": {"text": "before"}},
                   "opened_by": {"present": false, "value": null}})
        );
        let row = |status: JobStatus, metadata: Value| Job {
            status,
            metadata,
            ..Job::new(
                KIND,
                Subject::new("custom", "drain"),
                "drain",
                "agent-claude-b",
                Priority::Standard,
                chrono::NaiveDate::from_ymd_opt(2026, 11, 26).unwrap(),
            )
        };
        let as_read = md_of(&read).clone();
        assert!(command.matches(&row(JobStatus::Open, as_read.clone())));
        assert!(!command.matches(&row(JobStatus::Closed, as_read.clone())));
        assert!(!command.matches(&row(JobStatus::Cancelled, as_read)));
        let rewritten = json!({"actor": "agent-claude-b", "handoff": {"text": "another"}});
        assert!(!command.matches(&row(JobStatus::Open, rewritten)));
        let handed = json!({"actor": "agent-codex", "handoff": {"text": "before"}});
        assert!(!command.matches(&row(JobStatus::Open, handed)));
    }

    /// The ordinary write: an open session of the caller's takes the
    /// one key, and the verb's line is confirmed by the write's receipt.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_open_session_takes_the_handoff_and_keeps_its_other_keys() {
        use boss_jobs::JobsRepository;
        let (base, jobs, id) = serve_one_session(false).await;
        let value = json!({"at": "2026-11-26T11:00:00Z", "by": "agent-claude-b", "text": "NOW"});
        let line = write(
            &claude_b_wire(base),
            &id.to_string(),
            "agent-claude-b",
            value.clone(),
        )
        .await
        .unwrap();
        assert!(line.contains("confirmed"), "{line}");
        let session = jobs.get_job(&id).await.unwrap().unwrap();
        assert_eq!(session.metadata.get(KEY), Some(&value));
        assert_eq!(
            session.metadata.get("started_at"),
            Some(&json!("2026-11-26T10:00:00Z"))
        );
    }

    #[test]
    fn the_verb_takes_a_file_repeated_items_and_a_session() {
        use clap::Parser;
        #[derive(clap::Parser)]
        struct Cli {
            #[command(subcommand)]
            cmd: Cmd,
        }
        let Cmd::Handoff {
            file,
            items,
            session,
        } = Cli::try_parse_from([
            "boss", "handoff", "--file", "h.md", "--item", "bb8e56e8", "--item", ITEM,
        ])
        .expect("parses")
        .cmd;
        assert_eq!(file, std::path::PathBuf::from("h.md"));
        assert_eq!(items, vec!["bb8e56e8".to_string(), ITEM.to_string()]);
        assert_eq!(session, None);
        assert!(
            Cli::try_parse_from(["boss", "handoff"]).is_err(),
            "--file is required"
        );
    }
}
