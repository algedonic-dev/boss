//! Large briefs remain complete attachments, rather than oversized bus events.
use std::io::Write;

use anyhow::{Context, Result, bail};
use boss_core::evidence::{Encoding, EvidenceRef, EvidenceStore};
// The manifest's one definition is boss-jobs', which the pool runner's
// Settle seam reads too (review 16acab45 F1).
use boss_jobs::selection_parts::{SELECTION_PARTS_FORMAT, SelectionPart, SelectionParts};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

// Leave room for the server's admission stamp and Job envelope. The
// outbox still judges the actual event; this never changes its bound.
const INLINE_BODY_BYTES: usize = boss_events::outbox::MAX_STAGED_EVENT_BYTES / 2;

// A deliberate bounded FIRST SLICE, not a claim about the server's limit
// (3d46864a). Larger originals refuse before even the first upload.
const MAX_SELECTION_ORIGINAL_BYTES: usize = 16 * 1024 * 1024;
const SELECTION_PART_FORMAT: &str = "boss-dispatch-selection-part-v1";
const PART_MIME: &str = "application/octet-stream";

#[derive(Serialize)]
struct SelectionPartHeader<'a> {
    format: &'static str,
    original_sha256: &'a str,
    index: u64,
    offset: u64,
    payload_bytes: u64,
}

/// One encoder defines the frame, its maximum overhead, and the bytes a
/// reader must see. Whole-original identity prevents common middle chunks
/// of DIFFERENT originals colliding under the store's attachment policy.
fn selection_part_header(
    sha256: &str,
    index: u64,
    offset: u64,
    payload_bytes: u64,
) -> Result<Vec<u8>> {
    let mut header = serde_json::to_vec(&SelectionPartHeader {
        format: SELECTION_PART_FORMAT,
        original_sha256: sha256,
        index,
        offset,
        payload_bytes,
    })?;
    header.push(b'\n');
    Ok(header)
}

fn selection_part_capacity() -> Result<usize> {
    let sha256 = boss_core::evidence::sha256_hex(&[]);
    let maximum_header = selection_part_header(&sha256, u64::MAX, u64::MAX, u64::MAX)?.len();
    (crate::attach::largest_file() as usize)
        .checked_sub(maximum_header)
        .filter(|capacity| *capacity > 0)
        .context("selection part header leaves no payload inside the existing file bound")
}

async fn read_selection_parts(store: &dyn EvidenceStore, value: Value) -> Result<String> {
    let manifest: SelectionParts = serde_json::from_value(value)
        .context("selection original is not a strict versioned parts manifest")?;
    let capacity = selection_part_capacity()?;
    if manifest.format != SELECTION_PARTS_FORMAT
        || manifest.size_bytes == 0
        || manifest.size_bytes > MAX_SELECTION_ORIGINAL_BYTES as u64
        || manifest.parts.is_empty()
        || manifest.parts.len() > MAX_SELECTION_ORIGINAL_BYTES.div_ceil(capacity)
        || manifest.sha256.len() != boss_core::evidence::sha256_hex(&[]).len()
        || !manifest
            .sha256
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        bail!("selection parts manifest violates its format, digest or deliberate 16 MiB bound");
    }
    // Validate the ENTIRE descriptor before fetching any part. The only
    // possible reads are existing byte references, never nested manifests.
    let mut offset = 0u64;
    let mut planned = Vec::with_capacity(manifest.parts.len());
    for (index, part) in manifest.parts.iter().enumerate() {
        let reference = EvidenceRef::from_value(&part.reference)
            .context("selection part is not an evidence reference")??;
        let header = selection_part_header(
            &manifest.sha256,
            index as u64,
            part.offset,
            part.payload_bytes,
        )?;
        if part.offset != offset
            || part.payload_bytes == 0
            || part.payload_bytes > capacity as u64
            || reference.encoding != Encoding::Bytes
            || reference.mime != PART_MIME
            || reference.size_bytes != header.len() as u64 + part.payload_bytes
            || reference.size_bytes > crate::attach::largest_file()
        {
            bail!("selection part {index} has an invalid offset, count, encoding or frame size");
        }
        offset = offset
            .checked_add(part.payload_bytes)
            .context("selection part counts overflow")?;
        if offset > manifest.size_bytes {
            bail!("selection part counts exceed the complete original");
        }
        planned.push((reference, header));
    }
    if offset != manifest.size_bytes {
        bail!("selection part counts do not cover the complete original");
    }
    let mut bytes = Vec::with_capacity(manifest.size_bytes as usize);
    for (index, (reference, header)) in planned.into_iter().enumerate() {
        let frame = reference.read(store).await?;
        if !frame.starts_with(&header) {
            bail!("selection part {index} header disagrees with its original, order or offset");
        }
        bytes.extend_from_slice(&frame[header.len()..]);
    }
    if bytes.len() as u64 != manifest.size_bytes
        || boss_core::evidence::sha256_hex(&bytes) != manifest.sha256
    {
        bail!("selection original complete byte count or sha256 differs");
    }
    String::from_utf8(bytes).context("complete selection original is not UTF-8")
}

async fn retain_selection(store: &dyn EvidenceStore, original: &str) -> Result<EvidenceRef> {
    if original.len() > MAX_SELECTION_ORIGINAL_BYTES {
        bail!(
            "selection original exceeds this slice's deliberate 16 MiB logical limit; no upload attempted"
        );
    }
    let value = Value::String(original.to_string());
    if serde_json::to_vec(&value)?.len() <= crate::attach::largest_file() as usize {
        return Ok(boss_core::evidence::externalise_json(store, &value).await?);
    }
    let capacity = selection_part_capacity()?;
    let sha256 = boss_core::evidence::sha256_hex(original.as_bytes());
    let logical_sha256 = sha256.clone();
    let mut returned_ids = Vec::new();
    let result: Result<EvidenceRef> = async {
        let mut parts = Vec::new();
        let mut offset = 0u64;
        for (index, payload) in original.as_bytes().chunks(capacity).enumerate() {
            let mut frame =
                selection_part_header(&sha256, index as u64, offset, payload.len() as u64)?;
            frame.extend_from_slice(payload);
            let stored = store
                .put(&frame, PART_MIME)
                .await
                .map_err(|why| anyhow::anyhow!("selection part {index} upload: {why:?}"))?;
            returned_ids.push(stored.file_id);
            let reference = EvidenceRef {
                file_id: stored.file_id,
                sha256: boss_core::evidence::sha256_hex(&frame),
                size_bytes: frame.len() as u64,
                mime: PART_MIME.into(),
                encoding: Encoding::Bytes,
            };
            if stored.size_bytes != reference.size_bytes || stored.sha256 != reference.sha256 {
                bail!(
                    "selection part {index}, file {}: store claim differs from the frame sent",
                    stored.file_id
                );
            }
            reference.read(store).await?;
            parts.push(SelectionPart {
                offset,
                payload_bytes: payload.len() as u64,
                reference: reference.to_value(),
            });
            offset += payload.len() as u64;
        }
        let mut manifest = serde_json::to_value(SelectionParts {
            format: SELECTION_PARTS_FORMAT.into(),
            size_bytes: original.len() as u64,
            sha256,
            parts,
        })?;
        // JSON object ordering is a build feature; the transport's stored
        // bytes must not gain a second identity when that feature changes.
        manifest.sort_all_objects();
        let reference = boss_core::evidence::externalise_json(store, &manifest).await?;
        returned_ids.push(reference.file_id);
        let returned = reference.read_json(store).await?;
        let complete = read_selection_parts(store, returned).await?;
        if complete.as_bytes() != original.as_bytes() {
            bail!("selection original read back differs from the complete bytes supplied");
        }
        Ok(reference)
    }
    .await;
    result.with_context(|| format!(
        "retaining complete selection original ({} bytes, sha256 {logical_sha256}); file IDs already returned by uploads: {returned_ids:?}; \
         these may remain attached, and an unacknowledged upload's outcome is not established"
        , original.len()
    ))
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BriefFile {
    kind: String,
    file_id: String,
    sha256: String,
    size_bytes: u64,
    encoding: String,
}

pub(crate) async fn retain_at(
    http: &crate::machine_http::MachineClient,
    content_base: &str,
    actor: &str,
    packet: &str,
    mut body: Value,
) -> Result<Value> {
    if serde_json::to_vec(&body)?.len() <= INLINE_BODY_BYTES {
        return Ok(body);
    }
    // Native selection retains the owner's complete observations, which
    // can outweigh the START itself (backlog 3d46864a). Keep that exact
    // string through the existing evidence door before judging the body
    // again; the native claim's immutable event batch also keeps it.
    let selection = "/metadata/selected_by/next/receipt_json";
    if let Some(original) = body.pointer(selection).and_then(Value::as_str)
        && serde_json::to_vec(original)?.len() > boss_core::evidence::EXTERNALISE_ABOVE_BYTES
    {
        let store = crate::evidence_store::FileStore::new(
            http,
            content_base,
            crate::identity::Signature::As(actor.to_string()),
            packet,
        );
        let reference = retain_selection(&store, original)
            .await
            .context("retaining the entire native selection original before run admission")?;
        eprintln!(
            "boss dispatch: complete selection original ({} logical bytes) retained by verified evidence {} (stored object {} bytes, sha256 {}); read it with boss dispatch <run> --original selection",
            original.len(),
            reference.file_id,
            reference.size_bytes,
            reference.sha256
        );
        *body
            .pointer_mut(selection)
            .context("run lost its selection original")? = reference.to_value();
        if serde_json::to_vec(&body)?.len() <= INLINE_BODY_BYTES {
            return Ok(body);
        }
    }
    let brief = body["metadata"]["brief"]
        .as_str()
        .context("run has no complete inline brief")?
        .to_string();
    let (reference, reused) = retain_text_held_at(http, content_base, actor, packet, &brief)
        .await
        .context("retaining the entire dispatch brief before run admission")?;
    body["metadata"]["brief"] = reference.clone();
    if serde_json::to_vec(&body)?.len() > INLINE_BODY_BYTES {
        bail!("run metadata remains oversized after retaining its full brief; no run admitted");
    }
    // A second dispatch of identical bytes holds the attachment the
    // packet already has, read back and verified (backlog e5490f2e).
    let held = if reused { "already held" } else { "retained" };
    eprintln!(
        "boss dispatch: full brief {held} as attachment {} ({} bytes, sha256 {}); the run records the verified reference, not omitted prose",
        reference["file_id"].as_str().unwrap_or("?"),
        reference["size_bytes"],
        reference["sha256"].as_str().unwrap_or("?")
    );
    Ok(body)
}

/// Retain `text` WHOLE as a verified attachment on `packet` and return the
/// immutable reference [`read_at`] verifies — the one door every original a
/// run records goes through: an oversized brief, and a bounded START's
/// packet snapshot and legacy brief (design e72dc7c9).
pub(crate) async fn retain_text_at(
    http: &crate::machine_http::MachineClient,
    content_base: &str,
    actor: &str,
    packet: &str,
    text: &str,
) -> Result<Value> {
    Ok(retain_text_held_at(http, content_base, actor, packet, text)
        .await?
        .0)
}

/// [`retain_text_at`], also saying whether the file store already held
/// these exact bytes on `packet` (backlog e5490f2e) rather than storing
/// them anew.
async fn retain_text_held_at(
    http: &crate::machine_http::MachineClient,
    content_base: &str,
    actor: &str,
    packet: &str,
    text: &str,
) -> Result<(Value, bool)> {
    let mut file = tempfile::Builder::new()
        .prefix("boss-dispatch-brief-")
        .suffix(".txt")
        .tempfile()?;
    file.write_all(text.as_bytes())?;
    file.flush()?;
    let attached = crate::attach::attach_at(
        http,
        content_base,
        &crate::attach::Target {
            kind: "job",
            id: packet.to_string(),
            label: format!("packet {packet}"),
        },
        file.path(),
        crate::identity::Signature::As(actor.to_string()),
    )
    .await?;
    if attached.size_bytes != text.len() as u64
        || attached.sha256 != hex::encode(Sha256::digest(text.as_bytes()))
    {
        bail!(
            "the file store recorded {} bytes, sha256 {} for an original of {} bytes — not the \
             bytes sent; no run admitted",
            attached.size_bytes,
            attached.sha256,
            text.len()
        );
    }
    let reused = attached.reused;
    let reference = serde_json::to_value(BriefFile {
        kind: "attachment".into(),
        file_id: attached.file_id,
        sha256: attached.sha256,
        size_bytes: attached.size_bytes,
        encoding: "utf-8".into(),
    })?;
    Ok((reference, reused))
}

/// Where a run's metadata carries the originals this module retained, as
/// the pin records them: the oversized brief, the native selection
/// original, and a bounded START's packet snapshot and legacy brief.
const RUN_BRIEF: &str = "brief";
const RUN_SELECTION: &str = "selected_by.next.receipt_json";

/// Every stored original a run's committed `metadata` names by itself,
/// each with the key it sits under, read with no store call; and the
/// selection reference, whose PARTS only a read of it can name. A
/// malformed selection reference is said, never a reason to name nothing
/// (review 2748d351 B1).
fn named_originals(
    metadata: &Value,
) -> (Vec<(String, uuid::Uuid)>, Option<EvidenceRef>, Vec<String>) {
    let attachment = |v: Option<&Value>| {
        v.and_then(|v| serde_json::from_value::<BriefFile>(v.clone()).ok())
            .filter(|b| b.kind == "attachment")
            .and_then(|b| uuid::Uuid::parse_str(&b.file_id).ok())
    };
    let mut out = Vec::new();
    let mut problems = Vec::new();
    if let Some(id) = attachment(metadata.get(RUN_BRIEF)) {
        out.push((RUN_BRIEF.to_string(), id));
    }
    let record = metadata.get(crate::start_inputs::RUN_KEY);
    for part in ["snapshot", "legacy_brief"] {
        if let Some(id) = attachment(record.and_then(|r| r.get(part))) {
            out.push((format!("{}.{part}", crate::start_inputs::RUN_KEY), id));
        }
    }
    let selection = metadata
        .pointer("/selected_by/next/receipt_json")
        .and_then(EvidenceRef::from_value)
        .and_then(|reference| match reference {
            Ok(reference) => {
                out.push((RUN_SELECTION.to_string(), reference.file_id));
                Some(reference)
            }
            Err(e) => {
                problems.push(format!(
                    "the selection reference under key {RUN_SELECTION} is malformed ({e}), so \
                     it and its parts are NOT named and NOT pinned"
                ));
                None
            }
        });
    (out, selection, problems)
}

/// The parts a selection manifest names, each with its key, read off the
/// verified manifest — the manifest alone pinned would leave the bytes
/// it names collectable. A selection held whole has none.
async fn selection_parts(
    store: &dyn EvidenceStore,
    reference: &EvidenceRef,
) -> Result<Vec<(String, uuid::Uuid)>> {
    let held = reference.read_json(store).await?;
    if held.get("format").and_then(Value::as_str) != Some(SELECTION_PARTS_FORMAT) {
        return Ok(Vec::new());
    }
    let manifest: SelectionParts =
        serde_json::from_value(held).context("the run's selection manifest is malformed")?;
    manifest
        .parts
        .iter()
        .enumerate()
        .map(|(index, part)| {
            let part_ref = EvidenceRef::from_value(&part.reference)
                .context("a selection part is not a reference")??;
            Ok((format!("{RUN_SELECTION}.parts[{index}]"), part_ref.file_id))
        })
        .collect()
}

/// Pin every original the ADMITTED run `run` references to that run
/// (design 6ab85352 car 3's door, backlog 4f8783fb). Called once the
/// run's create has answered: a pin is permanent, so it never runs for a
/// run that was refused. Each original is tried; the answer names each
/// pinned file, and an error names every one left unpinned with its key
/// and why, after the rest were tried — the run stands either way.
///
/// Each original the committed metadata names is pinned whatever happens
/// to the read that names a selection's parts (review 2748d351 B1): a
/// transient failure of that one object used to abandon the whole list
/// before any pin, leaving the START originals collectable too. The
/// error names what WAS pinned beside the expansion that failed, and the
/// pin door keeps the first pin, so a retry is safe.
pub(crate) async fn pin_run_originals(
    http: &crate::machine_http::MachineClient,
    content_base: &str,
    actor: &str,
    run: &str,
    metadata: &Value,
) -> Result<Vec<(String, uuid::Uuid)>> {
    let signature = crate::identity::Signature::As(actor.to_string());
    let store = crate::evidence_store::FileStore::new(http, content_base, signature.clone(), run);
    let (mut originals, selection, mut problems) = named_originals(metadata);
    if let Some(reference) = &selection {
        match selection_parts(&store, reference).await {
            Ok(parts) => originals.extend(parts),
            Err(e) => problems.push(format!(
                "the selection original file {} under key {RUN_SELECTION} could not be read, so \
                 its parts are NOT named and NOT pinned ({e:#}); reading that file names them",
                reference.file_id
            )),
        }
    }
    let mut pinned = Vec::new();
    let mut unpinned = Vec::new();
    for (key, file) in &originals {
        match crate::evidence_store::pin_at(http, content_base, signature.clone(), *file, run, key)
            .await
        {
            Ok(_) => pinned.push(format!("{key} file {file}")),
            Err(e) => unpinned.push(format!("file {file} under key {key} ({e:#})")),
        }
    }
    if !unpinned.is_empty() || !problems.is_empty() {
        let mut said = format!(
            "run {run} stands, but not every original it retained is held: {} pinned ({})",
            pinned.len(),
            pinned.join(", ")
        );
        if !unpinned.is_empty() {
            said.push_str(&format!(
                "; {} of its {} retained originals are NOT pinned: {}",
                unpinned.len(),
                originals.len(),
                unpinned.join("; ")
            ));
        }
        for problem in &problems {
            said.push_str(&format!("; {problem}"));
        }
        bail!(
            "{said}; until pinned, a detach or the GC sweep may take those bytes — pin each \
             through POST /api/files/<file>/pin naming packet {run} and its key"
        );
    }
    Ok(originals)
}

/// How long one run's pins may take together. They are a few small
/// requests, and the caller may hold the pull journal's lock.
const PINS_BOUND: std::time::Duration = std::time::Duration::from_secs(30);

/// Retry the pins from a committed run, and name any failure without
/// changing the result of the operation that found the run. A content
/// service that never answers ends at [`PINS_BOUND`] with a warning; the
/// pin door keeps the first pin, so what was cut short is safe to retry.
pub(crate) async fn reconcile_run_originals(
    http: &crate::machine_http::MachineClient,
    base: &str,
    content_base: Option<&str>,
    actor: &str,
    run: &str,
    metadata: &Value,
) -> String {
    let content = match content_base {
        Some(content) => Ok(content.to_owned()),
        None => crate::tenant_publish::service_on_door(base, "content"),
    };
    match content {
        Ok(content) => {
            let pins = pin_run_originals(http, &content, actor, run, metadata);
            match tokio::time::timeout(PINS_BOUND, pins).await {
                Ok(Ok(pinned)) => format!(
                    "{} retained original(s) pinned as evidence of it",
                    pinned.len()
                ),
                Ok(Err(e)) => format!("WARNING: {e:#}"),
                Err(_) => format!(
                    "WARNING: the content service did not finish pinning run {run}'s retained \
                     originals within {} seconds, so which are pinned is NOT known; pin each \
                     through POST /api/files/<file>/pin naming packet {run} and its key",
                    PINS_BOUND.as_secs()
                ),
            }
        }
        Err(e) => {
            format!("WARNING: its retained originals are NOT pinned: no content door ({e:#})")
        }
    }
}

/// A native executor accepts the original string or a verified complete
/// attachment. URLs never ride the reference: the existing service door
/// chooses the target, and the file id cannot select another host/path.
pub(crate) async fn read_at(
    http: &crate::machine_http::MachineClient,
    content_base: &str,
    actor: &str,
    value: &Value,
) -> Result<String> {
    if value.get(boss_core::evidence::EVIDENCE_KEY).is_some() {
        let store = crate::evidence_store::FileStore::new(
            http,
            content_base,
            crate::identity::Signature::As(actor.to_string()),
            "read-only",
        );
        let reference = EvidenceRef::from_value(value)
            .context("registered text evidence is not a reference")??;
        let original = reference.read_json(&store).await?;
        if let Some(text) = original.as_str() {
            return (!text.trim().is_empty())
                .then(|| text.to_string())
                .context("registered text evidence is not a nonempty string");
        }
        return read_selection_parts(&store, original)
            .await
            .with_context(|| {
                format!(
                    "reading complete selection original from manifest {}",
                    reference.file_id
                )
            });
    }
    if let Some(text) = value.as_str() {
        if text.trim().is_empty() {
            bail!("missing or malformed brief");
        }
        return Ok(text.to_string());
    }
    let reference: BriefFile = serde_json::from_value(value.clone())
        .context("registered brief is neither text nor an attachment reference")?;
    if reference.kind != "attachment"
        || reference.encoding != "utf-8"
        || uuid::Uuid::parse_str(&reference.file_id).is_err()
        || reference.sha256.len() != 64
        || !reference
            .sha256
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        || reference.size_bytes == 0
        || reference.size_bytes > crate::attach::largest_file()
    {
        bail!(
            "registered brief attachment has an invalid identity, digest, encoding or byte bound"
        );
    }
    let url = format!(
        "{}/api/files/{}",
        content_base.trim_end_matches('/'),
        reference.file_id
    );
    let mut response = http
        .get(&url)
        .header("x-boss-user", crate::identity::header(actor))
        .send()
        .await
        .context("reading the complete registered brief attachment")?;
    if !response.status().is_success() {
        bail!(
            "registered brief attachment {} is unavailable: GET -> {}; no executor may start",
            reference.file_id,
            response.status()
        );
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .context("reading registered brief bytes")?
    {
        if bytes.len() as u64 + chunk.len() as u64 > reference.size_bytes {
            bail!(
                "registered brief attachment exceeds its declared byte count; no executor may start"
            );
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.len() as u64 != reference.size_bytes
        || hex::encode(Sha256::digest(&bytes)) != reference.sha256
    {
        bail!(
            "registered brief attachment byte count or sha256 disagrees with its immutable reference; no executor may start"
        );
    }
    let text =
        String::from_utf8(bytes).context("registered brief attachment is not complete UTF-8")?;
    if text.trim().is_empty() {
        bail!("missing or malformed brief");
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn body(brief: &str) -> Value {
        json!({"kind":"agent-run","metadata":{"packet":"39d0b528-ff69-4cb8-ba82-408b641da66c","brief":brief,"agent":"agent-test"}})
    }
    fn selection_original(prose: &str) -> String {
        let observed = json!({"version":1,"definitions":{"workflows":[
            {"kind":"fixture","description":prose}
        ]},"open_population":[]});
        serde_json::to_string(&json!({"version":2,"actor":"agent-test",
            "request_id":"094357bb-d7a0-498b-a918-d09b858d5719",
            "selected":{"job_id":"39d0b528-ff69-4cb8-ba82-408b641da66c","step_id":"fixture-build"},
            "claimed_step":{"id":"fixture-build","job_id":"39d0b528-ff69-4cb8-ba82-408b641da66c",
                "status":"active","assignee_id":"agent-test"},
            "owner_consumption_hash":hex::encode(Sha256::digest(boss_core::job::canonical_json_bytes(&observed))),
            "owner_consumption":observed})).unwrap()
    }
    #[derive(Default)]
    struct ReadTripwire(std::sync::atomic::AtomicUsize);
    #[derive(Default)]
    struct FaultStore {
        files: std::sync::Mutex<std::collections::HashMap<uuid::Uuid, Vec<u8>>>,
        puts: std::sync::atomic::AtomicUsize,
        fail_put: usize,
        pause_put: std::sync::atomic::AtomicUsize,
        paused: tokio::sync::Notify,
    }
    #[async_trait::async_trait]
    impl EvidenceStore for FaultStore {
        async fn put(
            &self,
            bytes: &[u8],
            _: &str,
        ) -> std::result::Result<boss_core::evidence::Stored, boss_core::evidence::PutRefusal>
        {
            use std::sync::atomic::Ordering;
            let n = self.puts.fetch_add(1, Ordering::SeqCst) + 1;
            if n == self.pause_put.load(Ordering::SeqCst) {
                self.paused.notify_one();
                std::future::pending::<()>().await;
            }
            if n == self.fail_put {
                return Err(boss_core::evidence::PutRefusal::Refused(
                    "fixture second upload refused".into(),
                ));
            }
            let mut files = self.files.lock().unwrap();
            let file_id = files
                .iter()
                .find(|(_, body)| body.as_slice() == bytes)
                .map(|(id, _)| *id)
                .unwrap_or_else(uuid::Uuid::new_v4);
            files.entry(file_id).or_insert_with(|| bytes.to_vec());
            Ok(boss_core::evidence::Stored {
                file_id,
                sha256: boss_core::evidence::sha256_hex(bytes),
                size_bytes: bytes.len() as u64,
            })
        }
        async fn get(
            &self,
            id: uuid::Uuid,
        ) -> std::result::Result<Vec<u8>, boss_core::evidence::GetRefusal> {
            self.files.lock().unwrap().get(&id).cloned().ok_or_else(|| {
                boss_core::evidence::GetRefusal::Absent("fixture missing part".into())
            })
        }
    }
    #[tokio::test]
    async fn a_late_part_refusal_names_the_original_and_files_already_stored() {
        let original = selection_original(&"x".repeat(selection_part_capacity().unwrap() + 10));
        let store = FaultStore {
            fail_put: 2,
            ..FaultStore::default()
        };
        let error = retain_selection(&store, &original).await.unwrap_err();
        let files = store.files.lock().unwrap();
        assert_eq!(files.len(), 1);
        let id = files.keys().next().unwrap();
        let error = format!("{error:#}");
        assert!(
            error.contains(&id.to_string()) && error.contains("fixture second upload refused"),
            "{error}"
        );
        assert!(
            error.contains(&boss_core::evidence::sha256_hex(original.as_bytes())),
            "{error}"
        );
        assert!(
            error.contains("may remain attached"),
            "no cleanup may be invented: {error}"
        );
    }
    #[tokio::test]
    async fn concurrent_first_writers_hold_one_verified_manifest_and_part_set() {
        let original = selection_original(&"x".repeat(selection_part_capacity().unwrap() + 10));
        let http = crate::sor_client::machine_client().unwrap();
        let base = crate::attach::tests::store().await;
        let packet = "39d0b528-ff69-4cb8-ba82-408b641da66c";
        let store = crate::evidence_store::FileStore::new(
            &http,
            &base,
            crate::identity::Signature::As("agent-test".into()),
            packet,
        );
        let (first, second) = tokio::join!(
            retain_selection(&store, &original),
            retain_selection(&store, &original)
        );
        let (first, second) = (first.unwrap(), second.unwrap());
        assert_eq!(first, second);
        let files: Value = http
            .get(format!(
                "{base}/api/files?target_kind=job&target_id={packet}"
            ))
            .header("x-boss-user", crate::identity::header("agent-test"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            files.as_array().unwrap().len(),
            original.len().div_ceil(selection_part_capacity().unwrap()) + 1
        );
        assert_eq!(
            read_at(&http, &base, "agent-test", &first.to_value())
                .await
                .unwrap(),
            original
        );
    }
    async fn framed_fixture(
        store: &dyn EvidenceStore,
        payload: &[u8],
        declared_sha: &str,
        bad_header: bool,
    ) -> Value {
        let mut frame = selection_part_header(declared_sha, 0, 0, payload.len() as u64).unwrap();
        if bad_header {
            frame[0] ^= 1;
        }
        frame.extend_from_slice(payload);
        let stored = store.put(&frame, PART_MIME).await.unwrap();
        let reference = EvidenceRef {
            file_id: stored.file_id,
            sha256: stored.sha256,
            size_bytes: stored.size_bytes,
            mime: PART_MIME.into(),
            encoding: Encoding::Bytes,
        };
        reference
            .verify(&store.get(reference.file_id).await.unwrap())
            .unwrap();
        serde_json::to_value(SelectionParts {
            format: SELECTION_PARTS_FORMAT.into(),
            size_bytes: payload.len() as u64,
            sha256: declared_sha.into(),
            parts: vec![SelectionPart {
                offset: 0,
                payload_bytes: payload.len() as u64,
                reference: reference.to_value(),
            }],
        })
        .unwrap()
    }
    #[tokio::test]
    async fn valid_part_hashes_cannot_hide_wrong_headers_whole_hash_or_utf8() {
        let store = FaultStore::default();
        let good = framed_fixture(
            &store,
            b"hello",
            &boss_core::evidence::sha256_hex(b"hello"),
            false,
        )
        .await;
        assert_eq!(read_selection_parts(&store, good).await.unwrap(), "hello");
        for (payload, sha, header, expected) in [
            (
                b"hello".as_slice(),
                boss_core::evidence::sha256_hex(b"hello"),
                true,
                "header disagrees",
            ),
            (
                b"hello".as_slice(),
                "0".repeat(64),
                false,
                "complete byte count or sha256 differs",
            ),
            (
                [0xff].as_slice(),
                boss_core::evidence::sha256_hex(&[0xff]),
                false,
                "not UTF-8",
            ),
        ] {
            let value = framed_fixture(&store, payload, &sha, header).await;
            let error = read_selection_parts(&store, value).await.unwrap_err();
            assert!(
                format!("{error:#}").contains(expected),
                "{expected}: {error:#}"
            );
        }
    }
    #[tokio::test]
    async fn missing_corrupt_reordered_or_duplicated_parts_never_return_a_prefix() {
        let original = selection_original(&"x".repeat(selection_part_capacity().unwrap() + 10));
        let http = crate::sor_client::machine_client().unwrap();
        let base = crate::attach::tests::store().await;
        let store = crate::evidence_store::FileStore::new(
            &http,
            &base,
            crate::identity::Signature::As("agent-test".into()),
            "39d0b528-ff69-4cb8-ba82-408b641da66c",
        );
        let reference = retain_selection(&store, &original).await.unwrap();
        let manifest = reference.read_json(&store).await.unwrap();
        assert!(manifest["parts"].as_array().unwrap().len() > 1);
        for case in ["hash", "order", "duplicate"] {
            let mut bad = manifest.clone();
            match case {
                "hash" => {
                    bad["parts"][0]["reference"]["$evidence"]["sha256"] = json!("0".repeat(64))
                }
                "order" => bad["parts"].as_array_mut().unwrap().swap(0, 1),
                "duplicate" => bad["parts"][1] = bad["parts"][0].clone(),
                _ => unreachable!(),
            }
            assert!(read_selection_parts(&store, bad).await.is_err(), "{case}");
        }
        assert_eq!(
            read_selection_parts(&store, manifest.clone())
                .await
                .unwrap(),
            original
        );
        let id = manifest["parts"][0]["reference"]["$evidence"]["file_id"]
            .as_str()
            .unwrap();
        let response = http
            .delete(format!("{base}/api/files/{id}"))
            .header("x-boss-user", crate::identity::header("agent-test"))
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success());
        let error = read_at(&http, &base, "agent-test", &reference.to_value())
            .await
            .unwrap_err();
        let error = format!("{error:#}");
        // A detached file answers 410: absent, not merely unread
        // (backlog 065b9d3c).
        assert!(
            error.contains(id) && error.contains("is absent from the file store"),
            "{error}"
        );
    }
    #[tokio::test]
    async fn a_cancelled_retention_keeps_its_known_part_and_retry_reuses_it() {
        use std::sync::{Arc, atomic::Ordering};
        let original = selection_original(&"x".repeat(selection_part_capacity().unwrap() + 10));
        let store = Arc::new(FaultStore::default());
        store.pause_put.store(2, Ordering::SeqCst);
        let (copy, text) = (store.clone(), original.clone());
        let task = tokio::spawn(async move { retain_selection(copy.as_ref(), &text).await });
        tokio::time::timeout(std::time::Duration::from_secs(10), store.paused.notified())
            .await
            .unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        let first = {
            let files = store.files.lock().unwrap();
            assert_eq!(files.len(), 1);
            *files.keys().next().unwrap()
        };
        store.pause_put.store(0, Ordering::SeqCst);
        let reference = retain_selection(store.as_ref(), &original).await.unwrap();
        let manifest = reference.read_json(store.as_ref()).await.unwrap();
        assert_eq!(
            manifest["parts"][0]["reference"]["$evidence"]["file_id"],
            json!(first)
        );
        assert_eq!(
            store.files.lock().unwrap().len(),
            original.len().div_ceil(selection_part_capacity().unwrap()) + 1
        );
        assert_eq!(
            read_selection_parts(store.as_ref(), manifest)
                .await
                .unwrap(),
            original
        );
    }
    #[test]
    fn selection_part_headers_have_one_canonical_wire_order() {
        let actual = selection_part_header(&"a".repeat(64), 2, 3, 4).unwrap();
        let expected = format!(
            "{{\"format\":\"boss-dispatch-selection-part-v1\",\"original_sha256\":\"{}\",\"index\":2,\"offset\":3,\"payload_bytes\":4}}\n",
            "a".repeat(64)
        );
        assert_eq!(actual, expected.as_bytes());
    }
    #[tokio::test]
    async fn different_originals_with_common_middle_bytes_keep_separate_attachment_ownership() {
        let capacity = selection_part_capacity().unwrap();
        let middle = "m".repeat(capacity * 2);
        let first = selection_original(&format!("a{middle}"));
        let mut other: Value =
            serde_json::from_str(&selection_original(&format!("b{middle}"))).unwrap();
        let other_packet = "9f544166-bf2a-41d3-8c7b-9611ad3f3972";
        other["selected"]["job_id"] = json!(other_packet);
        other["claimed_step"]["job_id"] = json!(other_packet);
        other["request_id"] = json!("1e70b5fa-ea2e-43ea-9742-7a47feb6a799");
        let other = serde_json::to_string(&other).unwrap();
        boss_jobs::station_claim::SelectionReceipt::from_json(first.clone()).unwrap();
        boss_jobs::station_claim::SelectionReceipt::from_json(other.clone()).unwrap();
        assert_eq!(
            &first.as_bytes()[capacity..capacity * 2],
            &other.as_bytes()[capacity..capacity * 2],
            "the real store must encounter the same raw middle bytes on different source packets"
        );
        assert_ne!(
            boss_core::evidence::sha256_hex(first.as_bytes()),
            boss_core::evidence::sha256_hex(other.as_bytes())
        );
        let http = crate::sor_client::machine_client().unwrap();
        let base = crate::attach::tests::store().await;
        let first_store = crate::evidence_store::FileStore::new(
            &http,
            &base,
            crate::identity::Signature::As("agent-test".into()),
            "39d0b528-ff69-4cb8-ba82-408b641da66c",
        );
        let other_store = crate::evidence_store::FileStore::new(
            &http,
            &base,
            crate::identity::Signature::As("agent-test".into()),
            other_packet,
        );
        let a = retain_selection(&first_store, &first).await.unwrap();
        let b = retain_selection(&other_store, &other).await.expect(
            "a different whole original must not collide merely on common raw middle bytes",
        );
        assert_ne!(a, b);
        assert_eq!(
            read_at(&http, &base, "agent-test", &a.to_value())
                .await
                .unwrap(),
            first
        );
        assert_eq!(
            read_at(&http, &base, "agent-test", &b.to_value())
                .await
                .unwrap(),
            other
        );
        let first_manifest = a.read_json(&first_store).await.unwrap();
        let mut foreign_frame = b.read_json(&other_store).await.unwrap();
        foreign_frame["parts"][1]["reference"] = first_manifest["parts"][1]["reference"].clone();
        let error = read_selection_parts(&other_store, foreign_frame)
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("header disagrees"),
            "even identical middle payload must retain this original's frame binding: {error:#}"
        );
        let refused = retain_selection(&other_store, &first).await.unwrap_err();
        assert!(
            format!("{refused:#}").contains("HeldElsewhere"),
            "the SAME whole original still obeys the store's existing cross-target ownership policy: {refused:#}"
        );
    }
    #[async_trait::async_trait]
    impl EvidenceStore for ReadTripwire {
        async fn put(
            &self,
            _: &[u8],
            _: &str,
        ) -> std::result::Result<boss_core::evidence::Stored, boss_core::evidence::PutRefusal>
        {
            Err(boss_core::evidence::PutRefusal::Refused(
                "read-only fixture".into(),
            ))
        }
        async fn get(
            &self,
            _: uuid::Uuid,
        ) -> std::result::Result<Vec<u8>, boss_core::evidence::GetRefusal> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(boss_core::evidence::GetRefusal::Unreadable(
                "fixture part GET reached".into(),
            ))
        }
    }
    #[tokio::test]
    async fn the_reader_checks_its_logical_ceiling_on_otherwise_valid_frames_before_get() {
        // Review 983af374 / 3d46864a: inflating a five-byte descriptor also
        // fails the sum check. Keep every other field and stored frame valid.
        let capacity = selection_part_capacity().unwrap();
        let count = MAX_SELECTION_ORIGINAL_BYTES.div_ceil(capacity);
        let above = count * capacity;
        assert!(above > MAX_SELECTION_ORIGINAL_BYTES);
        let overhead = selection_original("").len();
        for total in [MAX_SELECTION_ORIGINAL_BYTES, above] {
            let original = selection_original(&"z".repeat(total - overhead));
            assert_eq!(original.len(), total);
            boss_jobs::station_claim::SelectionReceipt::from_json(original.clone()).unwrap();
            let sha = boss_core::evidence::sha256_hex(original.as_bytes());
            let store = FaultStore::default();
            let mut parts = Vec::new();
            let mut joined = Vec::new();
            for (index, payload) in original.as_bytes().chunks(capacity).enumerate() {
                let offset = joined.len() as u64;
                let mut frame =
                    selection_part_header(&sha, index as u64, offset, payload.len() as u64)
                        .unwrap();
                frame.extend_from_slice(payload);
                assert!(frame.len() <= crate::attach::largest_file() as usize);
                let stored = store.put(&frame, PART_MIME).await.unwrap();
                let reference = EvidenceRef {
                    file_id: stored.file_id,
                    sha256: stored.sha256,
                    size_bytes: stored.size_bytes,
                    mime: PART_MIME.into(),
                    encoding: Encoding::Bytes,
                };
                let actual = store.get(reference.file_id).await.unwrap();
                reference.verify(&actual).unwrap();
                let newline = actual.iter().position(|b| *b == b'\n').unwrap();
                let header: Value = serde_json::from_slice(&actual[..newline]).unwrap();
                assert_eq!(header["format"], SELECTION_PART_FORMAT);
                assert_eq!(header["original_sha256"], sha);
                assert_eq!(header["index"], json!(index));
                assert_eq!(header["offset"], json!(joined.len()));
                assert_eq!(header["payload_bytes"], json!(payload.len()));
                joined.extend_from_slice(&actual[newline + 1..]);
                parts.push(SelectionPart {
                    offset,
                    payload_bytes: payload.len() as u64,
                    reference: reference.to_value(),
                });
            }
            assert!(
                joined == original.as_bytes(),
                "independent frame reassembly"
            );
            assert_eq!(
                parts.len(),
                count,
                "both descriptors satisfy the part-count bound"
            );
            let manifest = serde_json::to_value(SelectionParts {
                format: SELECTION_PARTS_FORMAT.into(),
                size_bytes: total as u64,
                sha256: sha,
                parts,
            })
            .unwrap();
            if total == MAX_SELECTION_ORIGINAL_BYTES {
                let actual = read_selection_parts(&store, manifest.clone())
                    .await
                    .unwrap();
                assert!(actual == original, "the exact boundary remains readable");
            }
            let tripwire = ReadTripwire::default();
            let error = read_selection_parts(&tripwire, manifest).await.unwrap_err();
            let calls = tripwire.0.load(std::sync::atomic::Ordering::SeqCst);
            if total == MAX_SELECTION_ORIGINAL_BYTES {
                assert_eq!(calls, 1, "the valid boundary reaches GET");
                assert!(format!("{error:#}").contains("fixture part GET reached"));
            } else {
                assert_eq!(
                    calls, 0,
                    "the valid over-ceiling descriptor refuses before GET"
                );
                assert!(format!("{error:#}").contains("16 MiB"), "{error:#}");
            }
        }
    }
    #[tokio::test]
    async fn every_part_descriptor_is_validated_before_any_part_get() {
        let sha256 = boss_core::evidence::sha256_hex(b"hello");
        let header = selection_part_header(&sha256, 0, 0, 5).unwrap();
        let reference = EvidenceRef {
            file_id: uuid::Uuid::nil(),
            sha256: "0".repeat(64),
            size_bytes: header.len() as u64 + 5,
            mime: PART_MIME.into(),
            encoding: Encoding::Bytes,
        };
        let original = serde_json::to_value(SelectionParts {
            format: SELECTION_PARTS_FORMAT.into(),
            size_bytes: 5,
            sha256,
            parts: vec![SelectionPart {
                offset: 0,
                payload_bytes: 5,
                reference: reference.to_value(),
            }],
        })
        .unwrap();
        let capacity = selection_part_capacity().unwrap();
        let count = MAX_SELECTION_ORIGINAL_BYTES.div_ceil(capacity);
        let store = ReadTripwire::default();
        for case in [
            "format",
            "logical-bound",
            "empty",
            "count",
            "digest",
            "offset",
            "zero-part",
            "large-part",
            "encoding",
            "mime",
            "part-digest",
            "url-id",
            "url-field",
            "unknown-manifest",
            "unknown-part",
            "frame-size",
            "sum",
            "nested",
        ] {
            let mut bad = original.clone();
            match case {
                "format" => bad["format"] = json!("future-unsupported"),
                "logical-bound" => bad["size_bytes"] = json!(MAX_SELECTION_ORIGINAL_BYTES + 1),
                "empty" => bad["parts"] = json!([]),
                "count" => bad["parts"] = json!(vec![bad["parts"][0].clone(); count + 1]),
                "digest" => bad["sha256"] = json!("invalid"),
                "offset" => bad["parts"][0]["offset"] = json!(1),
                "zero-part" => bad["parts"][0]["payload_bytes"] = json!(0),
                "large-part" => bad["parts"][0]["payload_bytes"] = json!(capacity + 1),
                "encoding" => {
                    bad["parts"][0]["reference"]["$evidence"]["encoding"] = json!("json-v1")
                }
                "mime" => {
                    bad["parts"][0]["reference"]["$evidence"]["mime"] = json!("application/json")
                }
                "part-digest" => {
                    bad["parts"][0]["reference"]["$evidence"]["sha256"] = json!("invalid")
                }
                "url-id" => {
                    bad["parts"][0]["reference"]["$evidence"]["file_id"] =
                        json!("https://other.invalid/x")
                }
                "url-field" => {
                    bad["parts"][0]["reference"]["$evidence"]["url"] =
                        json!("https://other.invalid/x")
                }
                "unknown-manifest" => bad["unknown"] = json!(true),
                "unknown-part" => bad["parts"][0]["unknown"] = json!(true),
                "frame-size" => bad["parts"][0]["reference"]["$evidence"]["size_bytes"] = json!(1),
                "sum" => bad["size_bytes"] = json!(6),
                "nested" => bad["parts"][0]["reference"] = original.clone(),
                _ => unreachable!(),
            }
            assert!(read_selection_parts(&store, bad).await.is_err(), "{case}");
            assert_eq!(
                store.0.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "{case}: descriptor refused before GET"
            );
        }
        let mut late = original.clone();
        let first_header =
            selection_part_header(late["sha256"].as_str().unwrap(), 0, 0, 3).unwrap();
        let last_header = selection_part_header(late["sha256"].as_str().unwrap(), 1, 3, 2).unwrap();
        late["parts"][0]["payload_bytes"] = json!(3);
        late["parts"][0]["reference"]["$evidence"]["size_bytes"] = json!(first_header.len() + 3);
        let mut last = late["parts"][0].clone();
        last["offset"] = json!(3);
        last["payload_bytes"] = json!(2);
        last["reference"]["$evidence"]["size_bytes"] = json!(last_header.len() + 2);
        last["reference"]["$evidence"]["encoding"] = json!("json-v1");
        late["parts"].as_array_mut().unwrap().push(last);
        assert!(read_selection_parts(&store, late).await.is_err());
        assert_eq!(
            store.0.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "a bad LAST descriptor is judged before even the valid first part is fetched"
        );
        let error = read_selection_parts(&store, original).await.unwrap_err();
        assert!(format!("{error:#}").contains("fixture part GET reached"));
        assert_eq!(
            store.0.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the valid descriptor reaches the same tripwire"
        );
    }
    #[tokio::test]
    async fn a_multipart_selection_original_keeps_every_byte_across_a_utf8_split() {
        let limit = selection_part_capacity().unwrap();
        let first_snow = selection_original("雪").find('雪').unwrap();
        let prose = format!(
            "{}雪{}",
            "x".repeat(limit - first_snow - 1),
            "é quote\" slash\\\r\n".repeat(10_000)
        );
        let original = selection_original(&prose);
        boss_jobs::station_claim::SelectionReceipt::from_json(original.clone()).unwrap();
        assert!(original.len() > limit);
        assert!(
            !original.is_char_boundary(limit),
            "the file boundary cuts a codepoint"
        );
        let mut input = body("ordinary complete START\n");
        input["metadata"]["selected_by"] = json!({"next":{"receipt_json":original}});
        let http = crate::sor_client::machine_client().unwrap();
        let base = crate::attach::tests::store().await;
        let packet = "39d0b528-ff69-4cb8-ba82-408b641da66c";
        let retained = retain_at(&http, &base, "agent-test", packet, input.clone()).await;
        assert!(
            retained.is_ok(),
            "a complete original above one file must fit by bounded parts: {retained:?}"
        );
        let retained = retained.unwrap();
        assert_eq!(retained["metadata"]["brief"], input["metadata"]["brief"]);
        assert!(serde_json::to_vec(&retained).unwrap().len() <= INLINE_BODY_BYTES);
        let reference = &retained["metadata"]["selected_by"]["next"]["receipt_json"];
        assert_eq!(
            read_at(&http, &base, "agent-test", reference)
                .await
                .unwrap()
                .as_bytes(),
            original.as_bytes()
        );
        let (retry, concurrent) = tokio::join!(
            retain_at(&http, &base, "agent-test", packet, input.clone()),
            retain_at(&http, &base, "agent-test", packet, input)
        );
        assert_eq!(retry.unwrap(), retained);
        assert_eq!(concurrent.unwrap(), retained);
        let files: Value = http
            .get(format!(
                "{base}/api/files?target_kind=job&target_id={packet}"
            ))
            .header("x-boss-user", crate::identity::header("agent-test"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            files.as_array().unwrap().len(),
            original.len().div_ceil(limit) + 1,
            "one verified manifest plus the distinct parts, with no retry twins"
        );
    }
    #[tokio::test]
    async fn an_original_above_the_deliberate_sixteen_mib_slice_refuses_before_upload() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let copy = calls.clone();
        let router = axum::Router::new().route(
            "/api/files",
            axum::routing::post(move || {
                let copy = copy.clone();
                async move {
                    copy.fetch_add(1, Ordering::SeqCst);
                    axum::Json(json!({"kind":"unconfigured"}))
                }
            }),
        );
        let base = serve(router).await;
        let original = selection_original(&"x".repeat(16 * 1024 * 1024));
        assert!(original.len() > 16 * 1024 * 1024);
        let mut input = body("complete START");
        input["metadata"]["selected_by"] = json!({"next":{"receipt_json":original}});
        let http = crate::sor_client::machine_client().unwrap();
        let error = retain_at(
            &http,
            &base,
            "agent-test",
            "39d0b528-ff69-4cb8-ba82-408b641da66c",
            input,
        )
        .await
        .unwrap_err();
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(
            format!("{error:#}").contains("16 MiB"),
            "must name this deliberate logical limit: {error:#}"
        );
    }
    #[tokio::test]
    async fn an_original_at_the_sixteen_mib_boundary_round_trips_through_the_real_store() {
        let limit = 16 * 1024 * 1024;
        let overhead = selection_original("").len();
        let original = selection_original(&"x".repeat(limit - overhead));
        assert_eq!(
            original.len(),
            limit,
            "the logical boundary is an explicit contract"
        );
        boss_jobs::station_claim::SelectionReceipt::from_json(original.clone()).unwrap();
        let http = crate::sor_client::machine_client().unwrap();
        let base = crate::attach::tests::store().await;
        let store = crate::evidence_store::FileStore::new(
            &http,
            &base,
            crate::identity::Signature::As("agent-test".into()),
            "39d0b528-ff69-4cb8-ba82-408b641da66c",
        );
        let reference = retain_selection(&store, &original).await.unwrap();
        let manifest = reference.read_json(&store).await.unwrap();
        assert_eq!(
            manifest["parts"].as_array().unwrap().len(),
            limit.div_ceil(selection_part_capacity().unwrap())
        );
        for part in manifest["parts"].as_array().unwrap() {
            let part = EvidenceRef::from_value(&part["reference"])
                .unwrap()
                .unwrap();
            assert!(part.size_bytes <= crate::attach::largest_file());
            assert_eq!(part.encoding, Encoding::Bytes);
        }
        assert_eq!(
            read_at(&http, &base, "agent-test", &reference.to_value())
                .await
                .unwrap()
                .as_bytes(),
            original.as_bytes()
        );
    }
    async fn serve(router: axum::Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        format!("http://{address}")
    }

    // ---- The admitted run's originals are pinned to it (design 6ab85352
    // car 3's door, backlog 4f8783fb), through the real files router. ----

    const SOURCE: &str = "39d0b528-ff69-4cb8-ba82-408b641da66c";
    const RUN: &str = "5e1f0c8a-7b7e-4d55-9f2e-2f3c1c0f7a11";

    async fn listed(http: &crate::machine_http::MachineClient, base: &str) -> Vec<Value> {
        http.get(format!(
            "{base}/api/files?target_kind=job&target_id={SOURCE}"
        ))
        .header("x-boss-user", crate::identity::header("agent-test"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
    }

    /// The four originals a run can carry — an oversized brief, a bounded
    /// START's snapshot and legacy brief, and a selection original big
    /// enough to ride as a manifest of parts — each retained the way
    /// dispatch retains it.
    async fn admitted_metadata(http: &crate::machine_http::MachineClient, base: &str) -> Value {
        let limit = selection_part_capacity().unwrap();
        let mut input = body(&"the complete brief, too large to ride inline\n".repeat(12_000));
        input["metadata"]["selected_by"] =
            json!({"next":{"receipt_json":selection_original(&"x".repeat(limit + 1_000))}});
        let snapshot = retain_text_at(http, base, "agent-test", SOURCE, "the packet snapshot")
            .await
            .unwrap();
        let legacy = retain_text_at(http, base, "agent-test", SOURCE, "the legacy brief")
            .await
            .unwrap();
        input["metadata"][crate::start_inputs::RUN_KEY] =
            json!({"snapshot": snapshot, "legacy_brief": legacy});
        retain_at(http, base, "agent-test", SOURCE, input)
            .await
            .unwrap()["metadata"]
            .clone()
    }

    #[tokio::test]
    async fn every_original_an_admitted_run_references_is_pinned_to_that_run() {
        let http = crate::sor_client::machine_client().unwrap();
        let base = crate::attach::tests::store().await;
        let metadata = admitted_metadata(&http, &base).await;
        assert!(metadata["brief"].is_object(), "the brief was retained");

        let pinned = pin_run_originals(&http, &base, "agent-test", RUN, &metadata)
            .await
            .expect("pinned");
        let keys: Vec<&str> = pinned.iter().map(|(k, _)| k.as_str()).collect();
        let record = crate::start_inputs::RUN_KEY;
        let want = [
            "brief".to_string(),
            format!("{record}.snapshot"),
            format!("{record}.legacy_brief"),
            "selected_by.next.receipt_json".to_string(),
            "selected_by.next.receipt_json.parts[0]".to_string(),
            "selected_by.next.receipt_json.parts[1]".to_string(),
        ];
        assert_eq!(keys, want.iter().map(String::as_str).collect::<Vec<_>>());

        // Every file the dispatch stored is held, each by the run, under
        // the key its reference sits at.
        let rows = listed(&http, &base).await;
        assert_eq!(rows.len(), pinned.len(), "{rows:?}");
        for (key, file) in &pinned {
            let row = rows
                .iter()
                .find(|r| r["id"] == json!(file.to_string()))
                .unwrap_or_else(|| panic!("{key}: file {file} is not listed"));
            assert_eq!(row["pin"]["packet"], json!(RUN), "{key}: {row}");
            assert_eq!(row["pin"]["key"], json!(key), "{key}: {row}");
        }
        // A retry answers the pins already held.
        let again = pin_run_originals(&http, &base, "agent-test", RUN, &metadata)
            .await
            .expect("idempotent");
        assert_eq!(again, pinned);
    }

    /// Review 2748d351 B1: a selection original that cannot be read back
    /// costs the run the pins of its PARTS, which only that read names —
    /// never the pins of the originals its committed metadata already
    /// names. Each of those is pinned while the read is dark, and the
    /// error names the failed expansion beside what was pinned.
    #[tokio::test]
    async fn an_unreadable_selection_still_pins_every_original_the_run_names() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let http = crate::sor_client::machine_client().unwrap();
        let dark = std::sync::Arc::new(AtomicBool::new(false));
        let base = crate::attach::tests::store_with_dark_reads(dark.clone()).await;
        let metadata = admitted_metadata(&http, &base).await;
        let record = crate::start_inputs::RUN_KEY;
        let selection = EvidenceRef::from_value(&metadata["selected_by"]["next"]["receipt_json"])
            .expect("a reference")
            .unwrap()
            .file_id
            .to_string();
        let named = [
            ("brief".to_string(), metadata["brief"]["file_id"].clone()),
            (
                format!("{record}.snapshot"),
                metadata[record]["snapshot"]["file_id"].clone(),
            ),
            (
                format!("{record}.legacy_brief"),
                metadata[record]["legacy_brief"]["file_id"].clone(),
            ),
            (RUN_SELECTION.to_string(), json!(selection)),
        ];

        dark.store(true, Ordering::SeqCst);
        let err = pin_run_originals(&http, &base, "agent-test", RUN, &metadata)
            .await
            .expect_err("the selection's parts cannot be named while its read is dark");
        let said = format!("{err:#}");

        let rows = listed(&http, &base).await;
        for (key, file) in &named {
            let row = rows
                .iter()
                .find(|r| r["id"] == *file)
                .unwrap_or_else(|| panic!("{key}: file {file} is not listed"));
            assert_eq!(row["pin"]["packet"], json!(RUN), "{key}: {row}");
            assert_eq!(row["pin"]["key"], json!(key), "{key}: {row}");
            assert!(
                said.contains(file.as_str().unwrap()),
                "{key}'s pinned file is named: {said}"
            );
        }
        let parts = rows.iter().filter(|r| r["pin"].is_null()).count();
        assert_eq!(parts, 2, "only the unnamed parts stay unpinned: {rows:?}");
        for want in [
            format!("run {RUN} stands"),
            "4 pinned".to_string(),
            selection.clone(),
            "503".to_string(),
            "its parts are NOT named".to_string(),
        ] {
            assert!(said.contains(&want), "{want:?} missing from: {said}");
        }

        // Once the read answers, a retry names and pins the parts too.
        dark.store(false, Ordering::SeqCst);
        let pinned = pin_run_originals(&http, &base, "agent-test", RUN, &metadata)
            .await
            .expect("a retry pins the rest");
        assert_eq!(pinned.len(), 6);
    }

    #[tokio::test]
    async fn a_run_that_retained_nothing_pins_nothing_and_touches_no_store() {
        let http = crate::sor_client::machine_client().unwrap();
        let metadata = body("an ordinary inline brief")["metadata"].clone();
        let pinned = pin_run_originals(&http, "http://127.0.0.1:9", "agent-test", RUN, &metadata)
            .await
            .expect("nothing to pin");
        assert!(pinned.is_empty());
    }

    /// A CONTENT SERVICE THAT NEVER ANSWERS HOLDS NO PULL (backlog
    /// b1b5c0aa, review a166660f F2). The pins are retried under the pull's
    /// journal lock, so a service that takes the connection and says
    /// nothing held every later pull of this actor too. The clock is
    /// paused: the ten minutes pass as soon as nothing else can happen.
    #[tokio::test(start_paused = true)]
    async fn a_content_service_that_never_answers_ends_the_pins_with_a_warning() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let content = format!("http://{}", listener.local_addr().unwrap());
        let silent = tokio::spawn(async move {
            let mut held = Vec::new();
            loop {
                held.push(listener.accept().await.unwrap());
            }
        });
        let http = crate::sor_client::machine_client().unwrap();
        let metadata = json!({"brief": {
            "kind": "attachment", "file_id": uuid::Uuid::new_v4(), "sha256": "0".repeat(64),
            "size_bytes": 5, "encoding": "utf-8",
        }});
        let said = tokio::time::timeout(
            std::time::Duration::from_secs(600),
            reconcile_run_originals(
                &http,
                "http://jobs",
                Some(&content),
                "agent-test",
                RUN,
                &metadata,
            ),
        )
        .await
        .expect("the pins end by their own bound");
        silent.abort();
        assert!(said.starts_with("WARNING: "), "{said}");
        assert!(
            said.contains("did not finish") && said.contains(RUN),
            "{said}"
        );
    }

    /// A refused pin cannot unsay the run: every original is tried, and
    /// the error names each left unpinned, by file and key.
    #[tokio::test]
    async fn a_refused_pin_names_every_original_left_unpinned_and_the_run_that_stands() {
        let http = crate::sor_client::machine_client().unwrap();
        let base = crate::attach::tests::store_refusing_pins().await;
        let snapshot = retain_text_at(&http, &base, "agent-test", SOURCE, "the packet snapshot")
            .await
            .unwrap();
        let legacy = retain_text_at(&http, &base, "agent-test", SOURCE, "the legacy brief")
            .await
            .unwrap();
        let mut metadata = json!({});
        metadata[crate::start_inputs::RUN_KEY] =
            json!({"snapshot": snapshot.clone(), "legacy_brief": legacy.clone()});
        let err = pin_run_originals(&http, &base, "agent-test", RUN, &metadata)
            .await
            .expect_err("the pin door is dark");
        let said = format!("{err:#}");
        for want in [
            format!("run {RUN} stands"),
            "2 of its 2 retained originals are NOT pinned".to_string(),
            snapshot["file_id"].as_str().unwrap().to_string(),
            legacy["file_id"].as_str().unwrap().to_string(),
            "503".to_string(),
        ] {
            assert!(said.contains(&want), "{want:?} missing from: {said}");
        }
    }
    #[tokio::test]
    async fn small_inline_dispatch_and_legacy_read_have_no_storage_dependency() {
        let original = body("full ordinary brief\n");
        let http = crate::sor_client::machine_client().unwrap();
        assert_eq!(
            retain_at(
                &http,
                "http://127.0.0.1:9",
                "agent-test",
                "packet",
                original.clone()
            )
            .await
            .unwrap(),
            original
        );
        assert_eq!(
            read_at(
                &http,
                "http://127.0.0.1:9",
                "agent-test",
                &original["metadata"]["brief"]
            )
            .await
            .unwrap(),
            "full ordinary brief\n"
        );
        for bad in [json!(null), json!(""), json!(" \n"), json!({})] {
            assert!(
                read_at(&http, "http://127.0.0.1:9", "agent-test", &bad)
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn the_existing_full_body_half_bound_still_has_both_sides() {
        let http = crate::sor_client::machine_client().unwrap();
        let overhead = serde_json::to_vec(&body("")).unwrap().len();
        let at_bound = body(&"x".repeat(INLINE_BODY_BYTES - overhead));
        assert_eq!(
            serde_json::to_vec(&at_bound).unwrap().len(),
            INLINE_BODY_BYTES
        );
        assert_eq!(
            retain_at(
                &http,
                "http://127.0.0.1:9",
                "agent-test",
                "fixture",
                at_bound.clone()
            )
            .await
            .unwrap(),
            at_bound
        );
        let above = body(&"x".repeat(INLINE_BODY_BYTES - overhead + 1));
        assert!(
            retain_at(&http, "http://127.0.0.1:9", "agent-test", "fixture", above)
                .await
                .is_err()
        );
    }
    #[tokio::test]
    async fn a_native_selection_original_cannot_make_an_ordinary_brief_unadmittable() {
        // The native producer copies complete observations, not only the
        // selected packet. Keep this string whole, including JSON escapes.
        let mut receipt = json!({
            "version": 2,
            "request_id": uuid::Uuid::new_v4(),
            "actor": "agent-test",
            "selected": {"job_id":"39d0b528-ff69-4cb8-ba82-408b641da66c","step_id":"fixture-build"},
            "claimed_step": {"id":"fixture-build","spec_slug":"build","status":"active","assignee_id":"agent-test"},
            "owner_consumption": {"version":1,"definitions": {"workflows": (0..77).map(|i|
                json!({"kind":format!("fixture-{i}"),"description":"complete observed registry prose é\r\n".repeat(240)})
            ).collect::<Vec<_>>()}, "open_population": []}
        });
        receipt["owner_consumption_hash"] = json!(hex::encode(Sha256::digest(
            boss_core::job::canonical_json_bytes(&receipt["owner_consumption"])
        )));
        let original = serde_json::to_string_pretty(&receipt).unwrap();
        boss_jobs::station_claim::SelectionReceipt::from_json(original.clone()).unwrap();
        let mut input = body("ordinary complete START\n");
        input["metadata"]["selected_by"] = json!({"next":{"station":"fixture","method":"native claim-next","receipt_json":original}});
        eprintln!(
            "admission specimen: body={} brief={} selected_by={} receipt={}",
            serde_json::to_vec(&input).unwrap().len(),
            serde_json::to_vec(&input["metadata"]["brief"])
                .unwrap()
                .len(),
            serde_json::to_vec(&input["metadata"]["selected_by"])
                .unwrap()
                .len(),
            original.len()
        );
        assert!(serde_json::to_vec(&input).unwrap().len() > INLINE_BODY_BYTES);
        let http = crate::sor_client::machine_client().unwrap();
        let base = crate::attach::tests::store().await;
        let first_input = input.clone();
        let retained = retain_at(
            &http,
            &base,
            "agent-test",
            "39d0b528-ff69-4cb8-ba82-408b641da66c",
            input,
        )
        .await;
        assert!(
            retained.is_ok(),
            "the complete selection original must fit by verified reference: {retained:?}"
        );
        let retained = retained.unwrap();
        assert!(serde_json::to_vec(&retained).unwrap().len() <= INLINE_BODY_BYTES);
        assert_eq!(retained["metadata"]["brief"], "ordinary complete START\n");
        let reference = &retained["metadata"]["selected_by"]["next"]["receipt_json"];
        assert!(reference.get("$evidence").is_some());
        assert_eq!(
            read_at(&http, &base, "agent-test", reference)
                .await
                .unwrap(),
            original
        );
        let mut corrupt = reference.clone();
        corrupt["$evidence"]["sha256"] = json!("0".repeat(64));
        assert!(read_at(&http, &base, "agent-test", &corrupt).await.is_err());
        let (retry, concurrent) = tokio::join!(
            retain_at(
                &http,
                &base,
                "agent-test",
                "39d0b528-ff69-4cb8-ba82-408b641da66c",
                first_input.clone()
            ),
            retain_at(
                &http,
                &base,
                "agent-test",
                "39d0b528-ff69-4cb8-ba82-408b641da66c",
                first_input
            )
        );
        assert_eq!(retry.unwrap(), retained);
        assert_eq!(concurrent.unwrap(), retained);
        let files: Value = http
            .get(format!(
                "{base}/api/files?target_kind=job&target_id=39d0b528-ff69-4cb8-ba82-408b641da66c"
            ))
            .header("x-boss-user", crate::identity::header("agent-test"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            files.as_array().unwrap().len(),
            1,
            "retry and concurrent retention leave one attached original, and no brief twin"
        );
    }
    #[tokio::test]
    async fn full_unicode_escaped_evidence_round_trips_through_the_real_store() {
        let brief = "{\"diagnostic\":\"é — original\"}\r\n".repeat(25_000);
        let http = crate::sor_client::machine_client().unwrap();
        let base = crate::attach::tests::store().await;
        let held = retain_at(
            &http,
            &base,
            "agent-test",
            "39d0b528-ff69-4cb8-ba82-408b641da66c",
            body(&brief),
        )
        .await
        .unwrap();
        assert!(held["metadata"]["brief"].is_object());
        assert_eq!(
            read_at(&http, &base, "agent-test", &held["metadata"]["brief"])
                .await
                .unwrap(),
            brief
        );
        let mut changed = held["metadata"]["brief"].clone();
        changed["sha256"] = json!("0".repeat(64));
        assert!(read_at(&http, &base, "agent-test", &changed).await.is_err());
        changed = held["metadata"]["brief"].clone();
        changed["size_bytes"] = json!(1);
        assert!(read_at(&http, &base, "agent-test", &changed).await.is_err());
        let id = held["metadata"]["brief"]["file_id"].as_str().unwrap();
        assert!(
            http.delete(format!("{base}/api/files/{id}"))
                .header("x-boss-user", crate::identity::header("agent-test"))
                .send()
                .await
                .unwrap()
                .status()
                .is_success()
        );
        assert!(
            read_at(&http, &base, "agent-test", &held["metadata"]["brief"])
                .await
                .is_err()
        );
    }
    /// Backlog e5490f2e, the measured case: a second dispatch of the
    /// same packet renders byte-identical brief bytes, and its retention
    /// was refused `POST /api/files -> 409 <digest>` BEFORE run admission.
    /// Through the real store it now holds the one verified attachment,
    /// and each body still carries its own complete reference.
    #[tokio::test]
    async fn a_second_dispatch_of_identical_brief_bytes_holds_the_one_verified_attachment() {
        let brief = "the same complete brief, rendered twice\n".repeat(30_000);
        let http = crate::sor_client::machine_client().unwrap();
        let base = crate::attach::tests::store().await;
        let packet = "39d0b528-ff69-4cb8-ba82-408b641da66c";
        let first = retain_at(&http, &base, "agent-test", packet, body(&brief))
            .await
            .unwrap();
        let second = retain_at(&http, &base, "agent-test", packet, body(&brief))
            .await
            .expect("the identical retention is a verified reuse, not a 409");
        assert_eq!(first["metadata"]["brief"], second["metadata"]["brief"]);
        for held in [&first, &second] {
            assert_eq!(
                read_at(&http, &base, "agent-test", &held["metadata"]["brief"])
                    .await
                    .unwrap(),
                brief
            );
        }
    }
    #[tokio::test]
    async fn an_unconfigured_store_and_its_existing_file_limit_refuse_without_reduction() {
        let router = axum::Router::new().route(
            "/api/files",
            axum::routing::post(|_: axum::body::Bytes| async {
                axum::Json(json!({"kind":"unconfigured"}))
            }),
        );
        let base = serve(router).await;
        let http = crate::sor_client::machine_client().unwrap();
        let large = "full evidence\n".repeat(50_000);
        let err = retain_at(
            &http,
            &base,
            "agent-test",
            "39d0b528-ff69-4cb8-ba82-408b641da66c",
            body(&large),
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("not switched on"));
        let too_large = "x".repeat(crate::attach::largest_file() as usize + 1);
        let err = retain_at(
            &http,
            "http://127.0.0.1:9",
            "agent-test",
            "39d0b528-ff69-4cb8-ba82-408b641da66c",
            body(&too_large),
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("Nothing was sent"));
    }
    #[tokio::test]
    async fn a_reference_cannot_choose_a_url_or_enlarge_the_read_bound() {
        let reference = json!({"kind":"attachment","file_id":"39d0b528-ff69-4cb8-ba82-408b641da66c","sha256":"0".repeat(64),"size_bytes":10,"encoding":"utf-8"});
        let http = crate::sor_client::machine_client().unwrap();
        for (key, value) in [
            ("file_id", json!("https://other.invalid/secret")),
            ("size_bytes", json!(crate::attach::largest_file() + 1)),
            ("encoding", json!("unknown")),
            ("url", json!("https://other.invalid/secret")),
            ("sha256", json!("bad")),
        ] {
            let mut bad = reference.clone();
            bad[key] = value;
            let err = read_at(&http, "http://127.0.0.1:9", "agent-test", &bad)
                .await
                .unwrap_err();
            assert!(
                !format!("{err:#}").contains("Connection refused"),
                "invalid reference must refuse before socket: {err:#}"
            );
        }
    }
}
