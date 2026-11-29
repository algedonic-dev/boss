//! `boss job convert --cohort <kind>@<versions> [--to vN] [--dry-run]
//! [--limit N]` — the per-packet verdict across every OPEN packet of a
//! kind pinned to those versions, and the move of only the clean ones.
//!
//! WHY (backlog 56b81861, David 2026-11-10: "we are probably going to
//! have to reroute quite a few in-flight jobs as we converge"). Run
//! 4d5a0c24 measured 595 of 727 open packets at the platform-admin
//! station pinned to owner-less protocol versions — 561 backlog-items
//! on v16-v18 alone — and the door moved one packet per call. One call
//! per packet is hand work, and a shell loop over the verb is a
//! workaround that keeps no count of what it refused.
//!
//! ONE JUDGMENT, NOT TWO. Each member is judged by
//! [`crate::job::judge`] and moved by [`crate::job::move_judged`] —
//! the same two functions `boss job convert <packet>` runs — so the
//! cohort's verdict on a packet IS that packet's verdict, its move
//! writes the same `repins` entry and `jobs.job.repinned` event, and
//! the server refuses it on the same authority (`publish` on
//! `workflow`). Nothing here re-decides whether a move is safe.
//!
//! THE READ IS COMPLETE OR REFUSED. The cohort is every open packet of
//! the kind, paged on `.total` (a limit is not a filter); a read that
//! does not cover that total in DISTINCT packets under one unchanged
//! total is refused rather than judged as the whole cohort.
//!
//! BOUNDED AND RESUMABLE. `--limit N` moves at most N clean packets
//! and leaves the rest; a moved packet has left the cohort, so the same
//! command run again resumes where the last stopped. A failed move
//! stops the run — the packets already moved stay moved, and nothing
//! is forced.

use anyhow::{Context, Result, bail};
use serde_json::Value;

/// The cohort a run judges: every OPEN packet of `kind` pinned to a
/// version inside one of `ranges` (inclusive).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Cohort {
    pub(crate) kind: String,
    pub(crate) ranges: Vec<(i32, i32)>,
}

impl Cohort {
    pub(crate) fn holds(&self, version: i64) -> bool {
        self.ranges
            .iter()
            .any(|&(lo, hi)| (i64::from(lo)..=i64::from(hi)).contains(&version))
    }

    /// The versions as an operator wrote them, normalised: `v16-v18,v20`.
    pub(crate) fn versions_word(&self) -> String {
        self.ranges
            .iter()
            .map(|&(lo, hi)| {
                if lo == hi {
                    format!("v{lo}")
                } else {
                    format!("v{lo}-v{hi}")
                }
            })
            .collect::<Vec<_>>()
            .join(",")
    }
}

/// `backlog-item@v16-v18`, `backlog-item@16,17`, `ship-a-change@3` —
/// the kind, then a comma list of versions or inclusive ranges, each
/// bare or as `boss job get` prints it (`v16`). Refused before any
/// request: an unreadable cohort names nothing to judge.
pub(crate) fn parse_cohort(spec: &str) -> Result<Cohort> {
    let shape = "write <kind>@<versions>, e.g. backlog-item@v16-v18 or backlog-item@16,17";
    let (kind, versions) = spec
        .split_once('@')
        .with_context(|| format!("--cohort {spec:?} names no versions: {shape}"))?;
    let kind = kind.trim();
    // A kind is a registry slug; anything else would ride into the
    // list query unescaped.
    if kind.is_empty()
        || !kind
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        bail!("--cohort {spec:?}: {kind:?} is not a protocol kind: {shape}");
    }
    let version = |raw: &str| {
        raw.trim()
            .trim_start_matches(['v', 'V'])
            .parse::<i32>()
            .with_context(|| format!("--cohort {spec:?}: {raw:?} is not a protocol version"))
    };
    let ranges = versions
        .split(',')
        .map(|part| match part.split_once('-') {
            Some((lo, hi)) => {
                let (lo, hi) = (version(lo)?, version(hi)?);
                if lo > hi {
                    bail!("--cohort {spec:?}: the range {part:?} runs backwards");
                }
                Ok((lo, hi))
            }
            None => version(part).map(|v| (v, v)),
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Cohort {
        kind: kind.to_string(),
        ranges,
    })
}

/// What the per-packet verdict answered for one member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Convertible: the move may be made.
    Clean,
    /// Refused, each obstacle as `(step, reason)` — `(protocol)` for
    /// one that names no step.
    Refused(Vec<(String, String)>),
    /// Nothing to move: the API's own reason (already pinned there).
    Already(String),
    /// The verdict could not be read; the error, verbatim. Never moved,
    /// and never counted as clean or refused.
    Unjudged(String),
}

/// The verdict a preview body states, read and not re-decided: the
/// `reason` arm first (nothing to judge), then the API's own
/// `convertible` word ([`crate::job::is_convertible`]).
pub(crate) fn verdict_of(preview: &Value) -> Verdict {
    if let Some(reason) = preview.get("reason") {
        return Verdict::Already(reason.as_str().unwrap_or("nothing to do").to_string());
    }
    if crate::job::is_convertible(preview) {
        return Verdict::Clean;
    }
    let obstacles = preview
        .get("obstacles")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|o| {
                    (
                        o.get("step")
                            .and_then(Value::as_str)
                            .unwrap_or("(protocol)")
                            .to_string(),
                        o.get("reason")
                            .and_then(Value::as_str)
                            .unwrap_or("?")
                            .to_string(),
                    )
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if obstacles.is_empty() {
        // Not convertible and no reason given is still a refusal — and
        // says so, rather than vanishing from the count.
        return Verdict::Refused(vec![(
            "(protocol)".into(),
            "the verdict refused the move and named no obstacle".into(),
        )]);
    }
    Verdict::Refused(obstacles)
}

/// What the run did with one member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Not moved: a dry run, or a member that was not clean.
    Stayed,
    /// Moved, and read back pinned to this version.
    Moved(i64),
    /// The move was tried and failed; the error, verbatim. The run
    /// stopped here.
    Failed(String),
    /// Clean, but not tried: past `--limit`, or after a failed move.
    Left,
}

#[derive(Debug, Clone)]
pub(crate) struct Member {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) from: i64,
    /// The preview body the verdict was read from (`None` when the read
    /// failed).
    pub(crate) preview: Option<Value>,
    pub(crate) verdict: Verdict,
    pub(crate) outcome: Outcome,
}

#[derive(Debug, Clone)]
pub(crate) struct Report {
    pub(crate) cohort: Cohort,
    pub(crate) to: Option<i32>,
    pub(crate) dry_run: bool,
    pub(crate) limit: Option<usize>,
    /// Open rows of the kind read, and the `.total` the API stated.
    pub(crate) read: usize,
    pub(crate) total: usize,
    pub(crate) members: Vec<Member>,
}

impl Report {
    fn count(&self, pick: impl Fn(&Member) -> bool) -> usize {
        self.members.iter().filter(|m| pick(m)).count()
    }

    pub(crate) fn clean(&self) -> usize {
        self.count(|m| m.verdict == Verdict::Clean)
    }

    pub(crate) fn refused(&self) -> usize {
        self.count(|m| matches!(m.verdict, Verdict::Refused(_)))
    }

    pub(crate) fn moved(&self) -> usize {
        self.count(|m| matches!(m.outcome, Outcome::Moved(_)))
    }

    pub(crate) fn failed(&self) -> usize {
        self.count(|m| matches!(m.outcome, Outcome::Failed(_)))
    }

    pub(crate) fn left(&self) -> usize {
        self.count(|m| m.outcome == Outcome::Left)
    }

    pub(crate) fn unjudged(&self) -> usize {
        self.count(|m| matches!(m.verdict, Verdict::Unjudged(_)))
    }

    /// The run's exit: a member whose verdict could not be read, or a
    /// move that failed, is not a pass — silence is refused exactly
    /// like failure.
    pub(crate) fn verdict(&self) -> Result<()> {
        let (unjudged, failed) = (self.unjudged(), self.failed());
        if unjudged > 0 || failed > 0 {
            bail!(
                "{unjudged} member(s) could not be judged and {failed} move(s) failed — each is \
                 named above; packets that moved stay moved, and the same command resumes"
            );
        }
        Ok(())
    }
}

/// Every OPEN packet of `kind`, paged `page` at a time, answered only
/// when the read covers the `.total` the API states in DISTINCT
/// packets, under one unchanged total — REFUSED otherwise, before any
/// member is judged: a partial read judged as the whole cohort would
/// leave packets unmoved and uncounted.
///
/// WHY DISTINCT, NOT OFFSET SLOTS (review ff17eca5, 2026-11-13). The
/// live list is newest-first and OFFSET-paged, so a packet opened
/// between two page reads shifts every later page by one: a row comes
/// back twice and the last is never served. Counting the slots consumed
/// called that read complete (pages a,b then b,c against total 4
/// answered a,b,c). So a row with no id refuses — it cannot be counted
/// as covered, nor silently dropped — and a total that moved between
/// pages refuses, because the rows read then belong to no one moment
/// of the list, however their count compares.
async fn open_rows(
    wire: &crate::steps::Wire,
    kind: &str,
    page: usize,
) -> Result<(Vec<Value>, usize)> {
    let mut rows: Vec<Value> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut offset = 0usize;
    let mut stated: Option<usize> = None;
    loop {
        let body = wire
            .call(
                reqwest::Method::GET,
                &format!("/api/jobs?kind={kind}&status=open&limit={page}&offset={offset}"),
                None,
            )
            .await?
            .context("the open-packet list answered no body")?;
        let total = crate::train::list_total(&body)?;
        if let Some(first) = stated.filter(|&first| first != total) {
            bail!(
                "the open {kind} list changed while it was read ({first} packet(s) counted at \
                 offset 0, {total} at offset {offset}) — a read across a moving list is not a \
                 cohort; nothing was judged, run it again"
            );
        }
        stated = Some(total);
        let got = crate::train::rows(Some(body))?;
        if got.is_empty() {
            break;
        }
        let at = offset;
        offset += got.len();
        for row in got {
            let id = crate::envelope::job_id(&row)
                .with_context(|| {
                    format!(
                        "a row of the open {kind} list in the page at offset {at} has no id — it \
                         cannot be counted as read; nothing was judged"
                    )
                })?
                .to_string();
            // A packet served twice is read once, and counts once.
            if seen.insert(id) {
                rows.push(row);
            }
        }
        if offset >= total {
            break;
        }
    }
    let total = stated.context("the open-packet list answered no page")?;
    if rows.len() != total {
        bail!(
            "read {} distinct of the {total} open {kind} packet(s) the API counts ({offset} \
             row(s) served) — a read that does not cover every packet exactly once is not a \
             cohort; nothing was judged, run it again",
            rows.len()
        );
    }
    Ok((rows, total))
}

/// The cohort run, over any wire: read the cohort, judge every member
/// with [`crate::job::judge`], then — unless `dry_run` — move the clean
/// ones with [`crate::job::move_judged`], at most `limit` of them,
/// stopping at the first failed move.
pub(crate) async fn run_on(
    wire: &crate::steps::Wire,
    cohort: &Cohort,
    to: Option<i32>,
    dry_run: bool,
    page: usize,
    limit: Option<usize>,
) -> Result<Report> {
    let (rows, total) = open_rows(wire, &cohort.kind, page).await?;
    let read = rows.len();
    let mut members = Vec::new();
    for row in &rows {
        let from = row
            .get("workflow_version")
            .and_then(Value::as_i64)
            .unwrap_or_default();
        // The server filtered on kind and status; held to both here as
        // well, so a server that ignored a filter judges nothing extra.
        let in_cohort = row.get("kind").and_then(Value::as_str) == Some(cohort.kind.as_str())
            && row.get("status").and_then(Value::as_str) == Some("open")
            && cohort.holds(from);
        if !in_cohort {
            continue;
        }
        let id = crate::envelope::job_id(row)
            .context("a cohort row has no id")?
            .to_string();
        let title = row
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let (preview, verdict) = match crate::job::judge(wire, &id, to).await {
            Ok(p) => {
                let v = verdict_of(&p);
                (Some(p), v)
            }
            Err(e) => (None, Verdict::Unjudged(format!("{e:#}"))),
        };
        members.push(Member {
            id,
            title,
            from,
            preview,
            verdict,
            outcome: Outcome::Stayed,
        });
    }

    if !dry_run {
        let mut moved = 0usize;
        let mut stopped = false;
        for m in members.iter_mut().filter(|m| m.verdict == Verdict::Clean) {
            if stopped || limit.is_some_and(|n| moved >= n) {
                m.outcome = Outcome::Left;
                continue;
            }
            let preview = m
                .preview
                .as_ref()
                .context("a clean member has no preview")?;
            m.outcome = match crate::job::move_judged(wire, &m.id, to, preview).await {
                Ok(v) => {
                    moved += 1;
                    Outcome::Moved(v)
                }
                Err(e) => {
                    stopped = true;
                    Outcome::Failed(format!("{e:#}"))
                }
            };
        }
    }

    Ok(Report {
        cohort: cohort.clone(),
        to,
        dry_run,
        limit,
        read,
        total,
        members,
    })
}

/// The report an operator reads: the counts first, then every refused
/// packet by reason and by packet, then what the run wrote. Pure.
pub(crate) fn render(r: &Report) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let target =
        r.to.map_or_else(|| "the active version".to_string(), |v| format!("v{v}"));
    let _ = writeln!(
        out,
        "boss job convert --cohort {}@{} -> {target}: {} member(s) among {} open {} packet(s) \
         (read {} of {})",
        r.cohort.kind,
        r.cohort.versions_word(),
        r.members.len(),
        r.read,
        r.cohort.kind,
        r.read,
        r.total,
    );
    let already = r.count(|m| matches!(m.verdict, Verdict::Already(_)));
    let _ = writeln!(out, "  clean     {}", r.clean());
    let _ = writeln!(out, "  refused   {}", r.refused());
    let _ = writeln!(out, "  already   {already}  (pinned to the target already)");
    let _ = writeln!(out, "  unjudged  {}", r.unjudged());

    // Refused, counted by reason: each obstacle a member carries counts
    // once for that member.
    let mut by_reason: std::collections::BTreeMap<String, usize> = Default::default();
    for m in &r.members {
        if let Verdict::Refused(obstacles) = &m.verdict {
            for (step, reason) in obstacles {
                *by_reason.entry(format!("{step}: {reason}")).or_default() += 1;
            }
        }
    }
    if !by_reason.is_empty() {
        let _ = writeln!(out, "refused, by reason:");
        let mut ranked: Vec<_> = by_reason.into_iter().collect();
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        for (reason, n) in ranked {
            let _ = writeln!(out, "  {n:>5}  {reason}");
        }
        let _ = writeln!(out, "refused packets:");
        for m in &r.members {
            if let Verdict::Refused(obstacles) = &m.verdict {
                let to = m
                    .preview
                    .as_ref()
                    .and_then(|p| p.get("to"))
                    .and_then(Value::as_i64)
                    .map_or_else(|| "?".to_string(), |v| v.to_string());
                let _ = writeln!(out, "  {}  v{} -> v{to}  {}", m.id, m.from, m.title);
                for (step, reason) in obstacles {
                    let _ = writeln!(out, "      {step}: {reason}");
                }
            }
        }
    }
    for m in &r.members {
        if let Verdict::Unjudged(why) = &m.verdict {
            let _ = writeln!(out, "unjudged  {}  v{}  {}: {why}", m.id, m.from, m.title);
        }
    }

    if r.dry_run {
        let _ = writeln!(
            out,
            "dry run — nothing written; without --dry-run the {} clean packet(s) move",
            r.clean()
        );
        return out;
    }
    let _ = writeln!(
        out,
        "  moved     {}  (each confirmed by reading it back)",
        r.moved()
    );
    let _ = writeln!(out, "  failed    {}", r.failed());
    let _ = writeln!(
        out,
        "  left      {}  (clean, not tried{}; run the same command again to resume)",
        r.left(),
        r.limit
            .map(|n| format!(" — --limit {n}"))
            .unwrap_or_default()
    );
    for m in &r.members {
        match &m.outcome {
            Outcome::Moved(v) => {
                let _ = writeln!(out, "moved   {}  v{} -> v{v}  {}", m.id, m.from, m.title);
            }
            Outcome::Failed(why) => {
                let _ = writeln!(out, "FAILED  {}  v{}  {}: {why}", m.id, m.from, m.title);
            }
            Outcome::Stayed | Outcome::Left => {}
        }
    }
    out
}

/// The verb: parse, run against the system of record, print, and exit
/// on [`Report::verdict`].
pub async fn run(spec: &str, to: Option<&str>, dry_run: bool, limit: Option<usize>) -> Result<()> {
    let cohort = parse_cohort(spec)?;
    let to = to.map(crate::job::parse_version).transpose()?;
    let wire = crate::steps::Wire::live()?;
    let report = run_on(&wire, &cohort, to, dry_run, crate::train::PAGE_LIMIT, limit).await?;
    print!("{}", render(&report));
    report.verdict()
}

#[cfg(test)]
mod tests;
