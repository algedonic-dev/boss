//! THE BOUNDED START — the CLI half of the execution-inputs/v1 contract
//! (design e72dc7c9, answering backlog 40f0436c; Q1 approved 2026-10-15).
//!
//! WHY. `boss dispatch` printed every value a packet had ever recorded and
//! the worker receipt asked for the ENTIRE START to be read first: 1,002,073
//! bytes on SOURCE f08a8483 and 1,003,270 on 266f06e8, an executor still
//! reading Oct 10 gate-window observations at byte 280,000 of an urgent
//! repair. The large brief was already conserved as a verified attachment
//! (`dispatch_brief`); what nothing bounded was the reading.
//!
//! WHAT. A packet whose PINNED Workflow version declares the contract (see
//! `boss_jobs::execution_inputs`, which owns every rule about which value is
//! which) is dispatched with a START that prints its REQUIRED inputs in full
//! — the current scope, the step's specification, the rules, the own-run
//! section — and then a manifest of the values it does not print, each a
//! MANDATORY original the worker still reads in full before `--started`, or
//! an AVAILABLE original it is not claimed to have read. Nothing is reduced:
//! the packet GET's raw bytes and the complete legacy brief are both retained
//! as verified attachments, every manifest entry binds a pointer into that
//! snapshot with its exact size and sha256, and `boss dispatch <run>
//! --original <n|snapshot|legacy>` reads any of them back through the same
//! verifier. The START is bounded at 128 KiB including the rules and the
//! manifest, and a packet whose required material does not fit is REFUSED,
//! naming what is too large — never clipped.
//!
//! A packet whose row declares nothing, a handed prompt, and every run
//! admitted before this are untouched: legacy whole-START, as before.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::collections::BTreeSet;

use boss_jobs::execution_inputs::{self as ei, Class, Declaration, Evaluation};

/// The run-metadata key the admitted contract rides under: the manifest, the
/// two whole originals, and which declaration it was rendered with.
pub(crate) const RUN_KEY: &str = ei::RUN_RECORD_KEY;

/// The packet's pinned Workflow version, if it carries one.
pub(crate) fn pinned_version(job: &Value) -> Option<i64> {
    job.get("workflow_version").and_then(Value::as_i64)
}

/// The declaration the packet's PINNED version carries. `active` is the
/// registry's active row as the dispatch already read it; when it is not the
/// pinned version, `fetch` reads `/api/workflows/{kind}/versions/{v}`.
///
/// `Ok(None)` is the legacy contract: the row declares none, the packet
/// carries no pinned version, or the pinned row could not be read — and the
/// last is SAID, because it falls back to the whole START, which conserves
/// everything and bounds nothing. A row that declares the contract
/// malformed is an `Err`: a declaration this CLI cannot apply honestly never
/// makes anything optional and never quietly becomes legacy.
pub(crate) async fn declared_for<F, Fut>(
    job: &Value,
    active: Option<&Value>,
    fetch: F,
) -> Result<Option<(Declaration, i64)>>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>>>,
{
    let Some(pinned) = pinned_version(job) else {
        return Ok(None);
    };
    let kind = job.get("kind").and_then(Value::as_str).unwrap_or("-");
    let same = active.filter(|r| r.get("version").and_then(Value::as_i64) == Some(pinned));
    let row = match same {
        Some(row) => row.clone(),
        None => match fetch(format!("/api/workflows/{kind}/versions/{pinned}")).await {
            Ok(Some(row)) => row,
            Ok(None) | Err(_) => {
                eprintln!(
                    "boss dispatch: {kind} v{pinned} (this packet's pinned version) could not be \
                     read, so whether it declares {} is unknown — the run keeps the legacy \
                     whole-START contract",
                    ei::CONTRACT
                );
                return Ok(None);
            }
        },
    };
    let row = row.get("data").filter(|d| d.is_object()).unwrap_or(&row);
    Declaration::of_row(row)
        .map(|d| d.map(|d| (d, pinned)))
        .map_err(|e| anyhow::anyhow!("{kind} v{pinned}: {e}"))
}

/// The pointers a bounded packet section lists rather than prints.
pub(crate) fn listed(eval: &Evaluation) -> BTreeSet<String> {
    eval.listed().map(|i| i.pointer.clone()).collect()
}

/// The manifest: every listed value, MANDATORY first, numbered from 1 in
/// the order a reader meets them.
pub(crate) fn manifest(eval: &Evaluation) -> Value {
    let ordered = eval
        .inputs
        .iter()
        .filter(|i| i.class == Class::MandatoryOriginal)
        .chain(
            eval.inputs
                .iter()
                .filter(|i| i.class == Class::AvailableHistorical),
        );
    Value::Array(
        ordered
            .enumerate()
            .map(|(n, i)| {
                json!({
                    "n": n + 1,
                    "pointer": i.pointer,
                    "class": i.class.word(),
                    "size_bytes": i.size_bytes,
                    "sha256": i.sha256,
                    "purpose": i.purpose,
                    "provenance": i.provenance,
                })
            })
            .collect(),
    )
}

/// What the run records about its contract — the one object the START's
/// closing section is rendered from and `--original` reads back.
pub(crate) fn record(
    kind: &str,
    version: i64,
    declared: &Declaration,
    eval: &Evaluation,
    snapshot: Value,
    legacy: Value,
) -> Value {
    let manifest = manifest(eval);
    json!({
        "contract": ei::CONTRACT,
        "workflow": { "kind": kind, "version": version },
        "declaration_sha256": declared.sha256(),
        "start_bytes_bound": ei::START_BYTES,
        "snapshot": snapshot,
        "legacy_brief": legacy,
        "manifest_sha256": ei::sha256_hex(&ei::value_bytes(&manifest)),
        "manifest": manifest,
        "unapplied": eval.unapplied,
    })
}

/// When the receipt is taken, beside "after reading this ENTIRE START",
/// in both receipt lines (this one and dispatch's unbounded one). Backlog
/// 47f42c1a, f1661ab6, e35404e4: taken on the harness's auto-named
/// worktree branch it admits no car, and taken before a repair's checkout
/// it binds the worker to origin/main, which the car never descends from.
/// Kept to one clause: every byte here is a byte of every bounded START,
/// and the first draft's 330 pushed the native-shaped START over its
/// 128 KiB bound (gate 88210f08).
pub(crate) const RECEIPT_AFTER_CHECKOUT: &str = "for a builder, after checking out the car's \
     branch (builder rule 1, or the REPAIR section's tracking branch)";

/// A requested cwd can be changed by the Codex login shell (9b07bf5d).
pub(crate) fn receipt_cwd_guidance(worker_root: &str) -> &'static str {
    if worker_root.is_empty() {
        ""
    } else {
        "\nFor Codex exec_command, set workdir to your linked worktree and login: false. \
         Verify pwd -P matches that worktree and .git is a regular file before running \
         the receipt with the same tool options.\n"
    }
}

/// Shared by bounded and legacy START; item answers are never inferred.
pub(crate) const EARLY_CAR_GUIDANCE: &str = "\nFor an early builder car, add --car-file <file> to \
    --started: bounded JSON {\"summary\":\"scope\",\"excludes\":\"boundary\",\"item\":{\"partial_item\":\"FULL packet UUID\"}}. \
    Choose exactly one item key: partial_item leaves the parent open, backlog_item closes it, \
    no_item states a reason. Without the file, an existing car is still adopted but no new \
    early car is filed; normal gate filing remains. The gate must confirm the explicit answer.\n";

/// The worker-receipt sentence for a bounded run: what `--started` will
/// state, and — as plainly — what it will not.
pub(crate) fn receipt_line(run_id: &str, worker_root: &str) -> String {
    let mut line = format!(
        "{cwd_guidance}\nWorker receipt: this START runs the {contract} contract. After reading this ENTIRE \
         START, and every MANDATORY original THE ORIGINALS lists below in full (`boss dispatch \
         {run_id} --original <n>` verifies each against the run's manifest and prints it) — \
         and, {RECEIPT_AFTER_CHECKOUT} — run \
         `BOSS_AGENT_RUN={run_id} boss dispatch {run_id} --started{worker_root}`. That receipt states \
         exactly that, bound to this START's sha256 and the manifest's; it claims nothing \
         about the AVAILABLE originals. When your own run's building step is READY and \
         assigned to your running actor, the command takes it through the claim door, \
         which makes it ACTIVE — after it binds this run's worker, when it names a local \
         root, so a worker refusal claims nothing. It carries no timestamp and claims neither physical execution \
         nor delivery. A coordinator claim, host or session cannot substitute; if the command \
         refuses because the step is assigned to another actor or to nobody, report that \
         blocker to the coordinator and claim nothing.\n",
        contract = ei::CONTRACT,
        cwd_guidance = receipt_cwd_guidance(worker_root),
    );
    line.push_str(EARLY_CAR_GUIDANCE);
    line
}

/// One numbered original. Its read command is not here: THE ORIGINALS
/// print it once, above the entries, and `[n]` is the one part of it that
/// changes (backlog f99ef3bb — it was 1,751 bytes of the native-shaped
/// builder START, one copy per entry).
fn entry_line(e: &Value) -> String {
    let s = |k: &str| e.get(k).and_then(Value::as_str).unwrap_or("?");
    format!(
        "  [{n}] {pointer} — {bytes} bytes — sha256 {sha}\n      purpose: {purpose}\n      \
         classified by: {by}\n",
        n = e.get("n").and_then(Value::as_u64).unwrap_or(0),
        pointer = s("pointer"),
        bytes = e.get("size_bytes").and_then(Value::as_u64).unwrap_or(0),
        sha = s("sha256"),
        purpose = s("purpose"),
        by = s("provenance"),
    )
}

fn whole_line(run_id: &str, name: &str, what: &str, r: &Value) -> String {
    format!(
        "  {name} — {what}: {} bytes, sha256 {}, file {} — boss dispatch {run_id} --original \
         {name}\n",
        r.get("size_bytes").and_then(Value::as_u64).unwrap_or(0),
        r.get("sha256").and_then(Value::as_str).unwrap_or("?"),
        r.get("file_id").and_then(Value::as_str).unwrap_or("?"),
    )
}

/// THE ORIGINALS — the START's last section, AFTER the run section on
/// purpose (design e72dc7c9: authority and the own-run identity are reached
/// before the historical inventory).
pub(crate) fn originals_section(run_id: &str, record: &Value) -> String {
    let manifest: Vec<&Value> = record
        .get("manifest")
        .and_then(Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    let class = |e: &&Value| e.get("class").and_then(Value::as_str).map(str::to_string);
    let mandatory: Vec<&Value> = manifest
        .iter()
        .copied()
        .filter(|e| class(e).as_deref() == Some(Class::MandatoryOriginal.word()))
        .collect();
    let available: Vec<&Value> = manifest
        .iter()
        .copied()
        .filter(|e| class(e).as_deref() == Some(Class::AvailableHistorical.word()))
        .collect();
    let w = &record["workflow"];
    let mut out = format!(
        "\n== THE ORIGINALS — what this START lists instead of printing ({contract}) ==\n\n\
         {kind} v{version}, pinned at admission, declares {contract} (declaration sha256 {decl}). \
         Every value of the packet that is not listed here is printed above in full. Each \
         listed value is retained verbatim in the packet snapshot below, and the run's manifest \
         (sha256 {msha}) binds its pointer, size and sha256. Read a numbered original \
         [n] with `boss dispatch {run_id} --original <n>`, which verifies it against that \
         manifest and prints it.\n",
        contract = ei::CONTRACT,
        kind = w.get("kind").and_then(Value::as_str).unwrap_or("?"),
        version = w.get("version").and_then(Value::as_i64).unwrap_or(0),
        decl = record
            .get("declaration_sha256")
            .and_then(Value::as_str)
            .unwrap_or("?"),
        msha = record
            .get("manifest_sha256")
            .and_then(Value::as_str)
            .unwrap_or("?"),
    );
    out.push_str(&format!(
        "\nMANDATORY originals ({}) — read each IN FULL before your `--started` receipt:\n",
        mandatory.len()
    ));
    if mandatory.is_empty() {
        out.push_str("  (none)\n");
    }
    for e in &mandatory {
        out.push_str(&entry_line(e));
    }
    out.push_str(&format!(
        "\nAVAILABLE originals ({}) — retained verbatim and retrievable. NOT required reading \
         and NOT claimed read by your receipt; available is not current, not satisfied, not \
         green and not superseded — read one whenever the work turns on it:\n",
        available.len()
    ));
    if available.is_empty() {
        out.push_str("  (none)\n");
    }
    for e in &available {
        out.push_str(&entry_line(e));
    }
    out.push_str("\nWHOLE originals, verified byte for byte on every read:\n");
    out.push_str(&whole_line(
        run_id,
        "snapshot",
        "the packet GET exactly as the jobs API answered it at this dispatch",
        &record["snapshot"],
    ));
    out.push_str(&whole_line(
        run_id,
        "legacy",
        "the complete legacy brief, every value printed",
        &record["legacy_brief"],
    ));
    let unapplied: Vec<&str> = record
        .get("unapplied")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if !unapplied.is_empty() {
        out.push_str(
            "\nCLASSIFICATIONS NOT APPLIED — each value stays required and is printed above:\n",
        );
        for u in unapplied {
            out.push_str(&format!("  {u}\n"));
        }
    }
    out
}

/// Text and UTF-8 byte counts from the same render. Only the renderer
/// names sections, so a heading inside a packet value cannot change its count.
#[derive(Default)]
pub(crate) struct RenderedStart {
    text: String,
    sections: Vec<(&'static str, usize)>,
}

impl RenderedStart {
    pub(crate) fn push(&mut self, section: &'static str, text: &str) {
        if text.is_empty() {
            return;
        }
        self.text.push_str(text);
        if let Some((_, bytes)) = self.sections.iter_mut().find(|(name, _)| *name == section) {
            *bytes += text.len();
        } else {
            self.sections.push((section, text.len()));
        }
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.text
    }

    pub(crate) fn into_text(self) -> String {
        self.text
    }

    #[cfg(test)]
    pub(crate) fn section_sizes(&self) -> &[(&'static str, usize)] {
        &self.sections
    }
}

fn section_lines(total: usize, sections: &[(&str, usize)]) -> String {
    debug_assert_eq!(
        sections.iter().map(|(_, bytes)| bytes).sum::<usize>(),
        total
    );
    let mut ranked = sections.to_vec();
    ranked.sort_by_key(|(_, bytes)| std::cmp::Reverse(*bytes));
    ranked
        .iter()
        .map(|(name, bytes)| format!("  {bytes:>7} bytes  {name}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The positive pre-flight report uses the same byte counts as the refusal.
#[cfg(test)]
pub(crate) fn size_report(what: &str, total: usize, sections: &[(&str, usize)]) -> String {
    format!(
        "{what}: {total} bytes of the {}-byte bound, headroom {} bytes. By section, largest \
         first:\n{}\n",
        ei::START_BYTES,
        ei::START_BYTES as i64 - total as i64,
        section_lines(total, sections)
    )
}

/// The refusal when the START does not fit its bound or lists more
/// originals than the manifest holds individually — naming the largest
/// REQUIRED sources with their exact sizes, because those are the only
/// things a classification could move, and the START's signed headroom
/// and its bytes by renderer section, because a START pushed over by its rules or
/// invariants rather than by a packet value is moved by no classification
/// (backlog f99ef3bb: a 571-byte builder rule did exactly that).
pub(crate) fn bound_refusal(
    start: &RenderedStart,
    eval: &Evaluation,
    record: &Value,
) -> Option<String> {
    let listed = record
        .get("manifest")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    if listed > ei::MANIFEST_ENTRIES {
        return Some(format!(
            "the START would list {listed} originals, over the {} a manifest holds \
             individually — refusing rather than hiding any of them in an inventory nobody \
             must read; no run was admitted",
            ei::MANIFEST_ENTRIES
        ));
    }
    let bytes = start.as_str().len();
    if bytes <= ei::START_BYTES {
        return None;
    }
    let mut required: Vec<_> = eval.required().collect();
    required.sort_by_key(|i| std::cmp::Reverse(i.size_bytes));
    let largest: Vec<String> = required
        .iter()
        .take(10)
        .map(|i| {
            format!(
                "  {} — {} bytes — {}",
                i.pointer, i.size_bytes, i.provenance
            )
        })
        .collect();
    let headroom = ei::START_BYTES as i64 - bytes as i64;
    Some(format!(
        "the bounded START is {} bytes, over the {} byte bound of {} (headroom {headroom} \
         bytes) — refusing rather than clipping required material; no run was admitted. The \
         largest REQUIRED values:\n{}\n\
         A value that is historical can be classified as an original by a holder of publish \
         on workflow (`boss classify <packet> --pointer <p> --class available_historical`), \
         bound to its exact sha256; a value that still decides the current work stays \
         required. The START by section, largest first:\n{}",
        bytes,
        ei::START_BYTES,
        ei::CONTRACT,
        largest.join("\n"),
        section_lines(bytes, &start.sections)
    ))
}

/// What `--original` names: a manifest entry by number, or a whole original.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Which {
    Entry(u64),
    Snapshot,
    Legacy,
    Selection,
}

impl Which {
    pub(crate) fn parse(text: &str) -> Result<Which> {
        match text.trim() {
            "snapshot" => Ok(Which::Snapshot),
            "legacy" => Ok(Which::Legacy),
            "selection" => Ok(Which::Selection),
            n => n
                .parse::<u64>()
                .ok()
                .filter(|n| *n > 0)
                .map(Which::Entry)
                .with_context(|| {
                    format!(
                        "--original takes a manifest number, `snapshot`, `legacy` or `selection` — not {n:?}"
                    )
                }),
        }
    }
}

/// Read one original of a bounded run back, verified: a whole original
/// against its immutable attachment reference, a manifest entry against
/// the snapshot AND its own recorded size and sha256. Returns the exact
/// text and a one-line account of what was checked.
pub(crate) async fn original_at(
    http: &crate::machine_http::MachineClient,
    base: &str,
    content: &str,
    actor: &str,
    run_id: &str,
    which: &Which,
) -> Result<(String, String)> {
    let run = crate::sor_client::api_at_signed(
        http,
        base,
        reqwest::Method::GET,
        &format!("/api/jobs/{run_id}"),
        None,
        crate::identity::Signature::As(actor.to_string()),
    )
    .await?
    .context("the run read returned no body")?;
    let run = run.get("data").filter(|d| d.is_object()).unwrap_or(&run);
    if run.get("kind").and_then(Value::as_str) != Some("agent-run") {
        bail!("{run_id} is not an agent-run");
    }
    if matches!(which, Which::Selection) {
        let original = run
            .pointer("/metadata/selected_by/next/receipt_json")
            .context("run records no native selection original")?;
        let text = crate::dispatch_brief::read_at(http, content, actor, original).await?;
        let receipt = boss_jobs::station_claim::SelectionReceipt::from_json(text.clone())?;
        let packet = run
            .pointer("/metadata/packet")
            .and_then(Value::as_str)
            .context("run lacks its source packet identity")?;
        uuid::Uuid::parse_str(packet).context("run source packet identity is malformed")?;
        let claim = run
            .pointer("/metadata/claim_receipt")
            .filter(|v| v.is_object())
            .context("run lacks its complete source claim")?;
        let step_id = claim
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())
            .context("run source claim lacks its step identity")?;
        let request = receipt["request_id"]
            .as_str()
            .context("selection original lacks its request identity")?;
        uuid::Uuid::parse_str(request)
            .context("selection original request identity is malformed")?;
        if receipt["selected"]["job_id"] != packet
            || &receipt["claimed_step"] != claim
            || receipt["selected"]["step_id"] != step_id
            || claim["job_id"] != packet
            || claim["status"] != "active"
            || claim["assignee_id"]
                .as_str()
                .is_none_or(|id| id.trim().is_empty())
        {
            bail!(
                "selection original disagrees with the run's immutable source packet or claim; not printed"
            );
        }
        return Ok((text, "complete native selection original: reference verified and source packet and claim agree".into()));
    }
    let Some(record) = run.get("metadata").and_then(|m| m.get(RUN_KEY)) else {
        bail!(
            "run {run_id} was admitted under the legacy whole-START contract: its START is its \
             one original, and it lists none"
        );
    };
    let expectation = crate::dispatch_started::expectation(run)
        .context("the building step has no execution input manifest expectation")?;
    ei::verify_manifest_binding(record, expectation).map_err(anyhow::Error::msg)?;
    let snapshot_ref = &record["snapshot"];
    let read_snapshot = crate::dispatch_brief::read_at(http, content, actor, snapshot_ref);
    match which {
        Which::Selection => bail!("selection original was not resolved before the START manifest"),
        Which::Snapshot => {
            let text = read_snapshot.await?;
            Ok((text, whole_account("snapshot", snapshot_ref)))
        }
        Which::Legacy => {
            let legacy = &record["legacy_brief"];
            let text = crate::dispatch_brief::read_at(http, content, actor, legacy).await?;
            Ok((text, whole_account("legacy", legacy)))
        }
        Which::Entry(n) => {
            let entry = record
                .get("manifest")
                .and_then(Value::as_array)
                .and_then(|m| {
                    m.iter()
                        .find(|e| e.get("n").and_then(Value::as_u64) == Some(*n))
                })
                .with_context(|| format!("run {run_id}'s manifest lists no original [{n}]"))?;
            let pointer = entry
                .get("pointer")
                .and_then(Value::as_str)
                .context("the manifest entry names no pointer")?;
            let snapshot: Value = serde_json::from_str(&read_snapshot.await?)
                .context("the verified snapshot is not the JSON the jobs API answered")?;
            let value = ei::resolve(&snapshot, pointer).with_context(|| {
                format!("the verified snapshot holds no single value at {pointer}")
            })?;
            let bytes = ei::value_bytes(value);
            let sha = ei::sha256_hex(&bytes);
            if Some(bytes.len() as u64) != entry.get("size_bytes").and_then(Value::as_u64)
                || Some(sha.as_str()) != entry.get("sha256").and_then(Value::as_str)
            {
                bail!(
                    "original [{n}] at {pointer} does not match the run's manifest (size or \
                     sha256 disagrees) — not printed, and not readable as that original"
                );
            }
            let text = String::from_utf8(bytes)
                .context("the original is not UTF-8, so it has no readable representation")?;
            let class = entry.get("class").and_then(Value::as_str).unwrap_or("?");
            Ok((
                text,
                format!(
                    "original [{n}] {pointer} ({class}) — {} bytes, sha256 {sha}: matches the \
                     run's manifest and its verified snapshot",
                    entry["size_bytes"]
                ),
            ))
        }
    }
}

fn whole_account(name: &str, r: &Value) -> String {
    format!(
        "{name} — {} bytes, sha256 {}: verified against file {}",
        r.get("size_bytes").and_then(Value::as_u64).unwrap_or(0),
        r.get("sha256").and_then(Value::as_str).unwrap_or("?"),
        r.get("file_id").and_then(Value::as_str).unwrap_or("?"),
    )
}

/// `boss dispatch <run> --original <n|snapshot|legacy>`: the text on
/// stdout exactly, what was verified on stderr.
pub(crate) async fn original(run: Option<String>, which: String) -> Result<()> {
    let run = run.context("--original names the run: boss dispatch <run> --original <n>")?;
    let which = Which::parse(&which)?;
    let base = crate::sor_client::resolve_jobs_base(None)?;
    let content = crate::tenant_publish::service_on_door(&base, "content")?;
    let actor = crate::identity::reader();
    let (text, account) = original_at(
        &crate::sor_client::machine_client()?,
        &base,
        &content,
        &actor,
        &run,
        &which,
    )
    .await?;
    print!("{text}");
    eprintln!("\nboss dispatch: {account}");
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn a_nonworktree_bounded_receipt_keeps_its_own_started_instruction() {
        let line = receipt_line("own-run", "");
        assert!(line.contains("boss dispatch own-run --started`"));
        assert!(!line.contains("--local-root"));
        assert!(!line.contains("login: false"));
    }

    #[test]
    fn worktree_receipt_checks_the_effective_cwd_before_start() {
        let line = receipt_line("own-run", " --local-root \"$PWD\"");
        let started = line.find("--started --local-root").unwrap();
        for instruction in ["login: false", "pwd -P", "linked worktree"] {
            assert!(line[..started].contains(instruction), "{line}");
        }
        assert!(include_str!("dispatch.rs").contains("receipt_cwd_guidance(worker_root)"));
    }

    /// Backlog f1661ab6, e35404e4 (47f42c1a): "after reading this ENTIRE
    /// START, run --started" sent builders to the receipt on the harness's
    /// worktree branch, where it admits no car, and repairs to it before
    /// their checkout, where it binds the worker to origin/main. Both
    /// receipt lines place it after the car branch is checked out.
    #[test]
    fn both_receipt_lines_take_the_receipt_after_the_car_branch_checkout() {
        let bounded = receipt_line("own-run", "");
        let at = bounded
            .find(RECEIPT_AFTER_CHECKOUT)
            .unwrap_or_else(|| panic!("the bounded receipt must carry it: {bounded}"));
        assert!(at < bounded.find("--started").unwrap(), "{bounded}");
        for want in ["builder rule 1", "REPAIR section", "tracking branch"] {
            assert!(RECEIPT_AFTER_CHECKOUT.contains(want), "{want}");
        }
        let dispatch = include_str!("dispatch.rs");
        assert!(
            dispatch.contains("{RECEIPT_AFTER_CHECKOUT}"),
            "the unbounded receipt line in dispatch.rs must carry the same clause"
        );
    }

    #[test]
    fn a_start_accounts_for_multibyte_text_and_heading_like_packet_values() {
        let mut start = RenderedStart::default();
        let packet = "== THE PACKET — é ==\n== THE RULES ==\ninside the packet";
        let rules = "== THE RULES ==\nactual rules";
        start.push("Packet", packet);
        start.push("Framing", "\n\n");
        start.push("Rules", rules);
        start.push("Framing", "\n");
        assert_eq!(start.as_str(), format!("{packet}\n\n{rules}\n"));
        assert_ne!(packet.len(), packet.chars().count(), "multibyte");
        assert_eq!(
            start.section_sizes(),
            &[
                ("Packet", packet.len()),
                ("Framing", 3),
                ("Rules", rules.len())
            ]
        );
        assert_eq!(
            start
                .section_sizes()
                .iter()
                .map(|(_, bytes)| bytes)
                .sum::<usize>(),
            start.as_str().len()
        );

        let total = start.as_str().len();
        let report = size_report("bounded builder START", total, start.section_sizes());
        assert!(
            report.starts_with(&format!(
                "bounded builder START: {total} bytes of the {}-byte bound, headroom {} bytes.",
                ei::START_BYTES,
                ei::START_BYTES - total
            )),
            "{report}"
        );
        assert!(report.contains(&format!("  {:>7} bytes  Packet", packet.len())));
        assert!(!report.contains("== THE RULES =="), "{report}");

        let over = ei::START_BYTES + 3;
        assert!(
            size_report("over", over, &[("Packet", over)]).contains("headroom -3 bytes"),
            "the headroom is signed"
        );
    }

    /// THE ORIGINALS STATE THEIR READ COMMAND ONCE (backlog f99ef3bb,
    /// design cc50af09: a body is rendered once in the START and
    /// referenced after that). Measured on origin/main 8aa0bcbf
    /// (2026-12-11), the native-shaped builder START was 129,752 bytes,
    /// 1,320 under its bound, and its ORIGINALS section printed `read it:
    /// boss dispatch <run> --original <n>` under each of its 22 entries —
    /// 1,751 bytes of one command with only `<n>` changing, which the
    /// entry's own `[n]` already says. So the section's command bytes grew
    /// with every classification. Now the command is printed once, above
    /// the entries, and the run id appears a fixed number of times however
    /// many originals the manifest lists; every entry keeps its number,
    /// pointer, size, sha256, purpose and provenance. Measured through the
    /// real renderer (dispatch's bounded_start tests, the same fixture):
    /// ORIGINALS 10,078 -> 8,485 bytes, the builder START 129,752 ->
    /// 128,159, headroom 1,320 -> 2,913, every other section unchanged.
    #[test]
    fn the_originals_state_their_read_command_once_however_many_they_list() {
        let run = "2b0635b8-37d9-45fd-bc2a-5eb649d72baf";
        let entry = |n: u64, class: &str| {
            json!({ "n": n, "class": class, "pointer": format!("/metadata/history_{n:02}"),
                "size_bytes": 100 + n, "sha256": format!("{n:064x}"),
                "purpose": format!("purpose {n}"), "provenance": format!("provenance {n}") })
        };
        let record = |available: u64| {
            let mut manifest = vec![entry(1, Class::MandatoryOriginal.word())];
            manifest
                .extend((2..2 + available).map(|n| entry(n, Class::AvailableHistorical.word())));
            json!({ "manifest": manifest, "workflow": { "kind": "backlog-item", "version": 7 },
                "snapshot": { "size_bytes": 1, "sha256": "s", "file_id": "f" },
                "legacy_brief": { "size_bytes": 2, "sha256": "l", "file_id": "g" } })
        };
        let few = originals_section(run, &record(2));
        let many = originals_section(run, &record(21));
        assert_eq!(
            few.matches(run).count(),
            many.matches(run).count(),
            "the run id is printed per original:\n{many}"
        );
        // Once for the numbered entries, once for each WHOLE original.
        assert_eq!(many.matches(run).count(), 3, "{many}");
        assert_eq!(
            many.matches(&format!("boss dispatch {run} --original <n>"))
                .count(),
            1,
            "{many}"
        );
        assert!(!many.contains("read it:"), "{many}");
        for n in 1..=22u64 {
            for part in [
                format!(
                    "  [{n}] /metadata/history_{n:02} — {} bytes — sha256 {n:064x}\n",
                    100 + n
                ),
                format!("      purpose: purpose {n}\n"),
                format!("      classified by: provenance {n}\n"),
            ] {
                assert_eq!(many.matches(&part).count(), 1, "{part}");
            }
        }
        // The whole originals keep their own named command.
        assert!(many.contains(&format!("boss dispatch {run} --original snapshot\n")));
        assert!(many.contains(&format!("boss dispatch {run} --original legacy\n")));
        println!(
            "THE ORIGINALS for 3 entries: {} bytes; for 22: {} bytes",
            few.len(),
            many.len()
        );
    }

    #[test]
    fn which_parses_a_number_or_a_whole_original_and_nothing_else() {
        assert_eq!(Which::parse("3").unwrap(), Which::Entry(3));
        assert_eq!(Which::parse("snapshot").unwrap(), Which::Snapshot);
        assert_eq!(Which::parse("legacy").unwrap(), Which::Legacy);
        assert_eq!(Which::parse("selection").unwrap(), Which::Selection);
        for bad in ["0", "-1", "all", "https://other.invalid/x"] {
            assert!(Which::parse(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn originals_require_a_bound_manifest_before_reading_attachment_bytes() {
        let manifest = json!([]);
        let expected = ei::start_expectation("bounded START", &manifest, 15);
        let run = std::sync::Arc::new(std::sync::Mutex::new(json!({
            "kind": "agent-run",
            "metadata": {
                "execution_inputs": {
                    "contract": ei::CONTRACT,
                    "manifest": manifest,
                    "manifest_sha256": expected["manifest_sha256"],
                    "snapshot": "retained snapshot",
                    "legacy_brief": "retained legacy brief",
                }
            },
            "steps": [{
                "spec_slug": "building",
                "metadata": {"worker_start_expectation": expected}
            }]
        })));
        let captured = run.clone();
        let app = axum::Router::new().route(
            "/api/jobs/fixture-run",
            axum::routing::get(move || {
                let captured = captured.clone();
                async move { axum::Json(captured.lock().unwrap().clone()) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = crate::sor_client::machine_client().unwrap();
        for (which, text) in [
            (Which::Snapshot, "retained snapshot"),
            (Which::Legacy, "retained legacy brief"),
        ] {
            assert_eq!(
                original_at(&http, &base, &base, "agent-test", "fixture-run", &which)
                    .await
                    .unwrap()
                    .0,
                text
            );
        }
        let replacement = json!([{"number":1}]);
        let digest = ei::sha256_hex(&ei::value_bytes(&replacement));
        {
            let mut run = run.lock().unwrap();
            run["metadata"]["execution_inputs"]["manifest"] = replacement;
            run["metadata"]["execution_inputs"]["manifest_sha256"] = json!(digest);
        }
        for which in [Which::Snapshot, Which::Legacy, Which::Entry(1)] {
            let error = original_at(&http, &base, &base, "agent-test", "fixture-run", &which)
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains("building expectation"), "{error}");
        }
    }

    #[tokio::test]
    async fn the_selection_reader_verifies_whole_bytes_and_the_admitted_source_claim() {
        use std::sync::{Arc, Mutex};
        let packet = "39d0b528-ff69-4cb8-ba82-408b641da66c";
        let claim = json!({"id":"fixture-step","job_id":packet,"status":"active","assignee_id":"agent-test"});
        let text = serde_json::to_string_pretty(&json!({"version":1,"actor":"agent-test",
            "request_id":uuid::Uuid::new_v4(),"selected":{"job_id":packet,"step_id":"fixture-step"},"claimed_step":claim})).unwrap();
        let http = crate::sor_client::machine_client().unwrap();
        let content = crate::attach::tests::store().await;
        let store = crate::evidence_store::FileStore::new(
            &http,
            &content,
            crate::identity::Signature::As("agent-test".into()),
            packet,
        );
        let reference = boss_core::evidence::externalise_json(&store, &json!(text))
            .await
            .unwrap()
            .to_value();
        let run = Arc::new(Mutex::new(json!({"kind":"agent-run","metadata":{
            "packet":packet,"claim_receipt":claim,"selected_by":{"next":{"receipt_json":reference}}
        }})));
        let copy = run.clone();
        let app = axum::Router::new().route(
            "/api/jobs/fixture-run",
            axum::routing::get(move || {
                let copy = copy.clone();
                async move { axum::Json(copy.lock().unwrap().clone()) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let selector = Which::parse("selection").unwrap();
        let (read, _) = original_at(
            &http,
            &base,
            &content,
            "agent-test",
            "fixture-run",
            &selector,
        )
        .await
        .unwrap();
        assert_eq!(read.as_bytes(), text.as_bytes());
        // Legacy inline receipts use precisely the same binding checks.
        run.lock().unwrap()["metadata"]["selected_by"]["next"]["receipt_json"] = json!(text);
        assert_eq!(
            original_at(
                &http,
                &base,
                &content,
                "agent-test",
                "fixture-run",
                &selector
            )
            .await
            .unwrap()
            .0,
            text
        );
        run.lock().unwrap()["metadata"]["claim_receipt"]["assignee_id"] = json!("other-actor");
        assert!(
            original_at(
                &http,
                &base,
                &content,
                "agent-test",
                "fixture-run",
                &selector
            )
            .await
            .unwrap_err()
            .to_string()
            .contains("source packet or claim")
        );
        run.lock().unwrap()["metadata"]["claim_receipt"] = claim;
        let admitted_claim = run.lock().unwrap()["metadata"]["claim_receipt"].clone();
        run.lock().unwrap()["metadata"]["claim_receipt"] = json!({});
        run.lock().unwrap()["metadata"]["selected_by"]["next"]["receipt_json"] =
            json!(json!({"selected":{"job_id":packet},"claimed_step":{}}).to_string());
        assert!(
            original_at(
                &http,
                &base,
                &content,
                "agent-test",
                "fixture-run",
                &selector
            )
            .await
            .is_err(),
            "two absent claim identities are not an admitted source binding"
        );
        run.lock().unwrap()["metadata"]["claim_receipt"] = admitted_claim;
        run.lock().unwrap()["metadata"]["selected_by"]["next"]["receipt_json"] = reference.clone();
        run.lock().unwrap()["metadata"]["selected_by"]["next"]["receipt_json"]["$evidence"]["sha256"] =
            json!("0".repeat(64));
        assert!(
            original_at(
                &http,
                &base,
                &content,
                "agent-test",
                "fixture-run",
                &selector
            )
            .await
            .is_err()
        );
        run.lock().unwrap()["metadata"]["selected_by"]["next"]["receipt_json"] = reference.clone();
        let file = reference["$evidence"]["file_id"].as_str().unwrap();
        assert!(
            http.delete(format!("{content}/api/files/{file}"))
                .header("x-boss-user", crate::identity::header("agent-test"))
                .send()
                .await
                .unwrap()
                .status()
                .is_success()
        );
        assert!(
            original_at(
                &http,
                &base,
                &content,
                "agent-test",
                "fixture-run",
                &selector
            )
            .await
            .is_err(),
            "missing retained bytes must fail closed; no permanent pin is claimed"
        );
    }

    #[tokio::test]
    async fn an_unreadable_pinned_row_is_legacy_and_said_and_a_malformed_one_refuses() {
        let job = json!({"kind": "backlog-item", "workflow_version": 16});
        let active = json!({"version": 17, "metadata": {}});
        let none = declared_for(&job, Some(&active), |_| async {
            Err(anyhow::anyhow!("unreadable"))
        })
        .await
        .unwrap();
        assert!(none.is_none());
        let pinned = json!({"version": 16, "metadata": {"execution_inputs": {"contract": "x"}}});
        assert!(
            declared_for(&job, Some(&pinned), |_| async { Ok(None) })
                .await
                .is_err()
        );
        let pinned =
            json!({"version": 16, "metadata": {"execution_inputs": {"contract": ei::CONTRACT}}});
        let (d, v) = declared_for(&job, Some(&active), |path| {
            assert_eq!(path, "/api/workflows/backlog-item/versions/16");
            let pinned = pinned.clone();
            async move { Ok(Some(pinned)) }
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!((d.contract.as_str(), v), (ei::CONTRACT, 16));
    }
}
