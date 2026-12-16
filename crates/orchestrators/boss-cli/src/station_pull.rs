//! The shared station selection transport for both executor pull commands.

use anyhow::{Context, Result, bail};
use boss_jobs::station_claim::SelectionReceipt;

#[derive(Debug)]
pub(crate) struct RecordedRefusal {
    original: String,
    request_id: uuid::Uuid,
}
impl std::fmt::Display for RecordedRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "native station claim refused for request {}: {}",
            self.request_id, self.original
        )
    }
}
impl std::error::Error for RecordedRefusal {}

/// A refusal the server ANSWERED (a 4xx) that carries no receipt. It
/// proves only that this send committed nothing; whether an earlier send
/// of the same request, whose answer was lost, committed is a question
/// for the receipt door ([`receipt_at`]), never for the refusal's text —
/// the native read raises "before commit dispatch" ahead of ever reading
/// the store (backlog 614c2bb7). A 5xx is not one: it may be the commit
/// whose outcome is uncertain, so it keeps the request unasked.
#[derive(Debug)]
pub(crate) struct AnsweredRefusal {
    request_id: uuid::Uuid,
    station: String,
    status: reqwest::StatusCode,
    original: String,
}
impl std::fmt::Display for AnsweredRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "station pull request {} at {} -> {}: {}",
            self.request_id, self.station, self.status, self.original
        )
    }
}
impl std::error::Error for AnsweredRefusal {}

/// Whether a receipt's `actor` names this pull: the spelling it signs as,
/// or the id the agents registry ties to that spelling (`registered`,
/// resolved by the caller through `dispatch::resolve_agent`, never typed).
/// The claim door records an agent's REGISTERED id as the claimant, so an
/// agent signing as its alias gets back an original naming its id
/// (backlog 9bd65d7c: `claude@algedonic.dev` pulled, the store said
/// `agent-claude`, and a literal compare refused the pull's own claim).
pub(crate) fn names_puller(found: Option<&str>, actor: &str, registered: Option<&str>) -> bool {
    found.is_some_and(|found| found == actor || Some(found) == registered)
}

/// What the receipt door says the store holds for one request.
#[derive(Debug)]
pub(crate) enum ReceiptRead {
    /// The door's own 404, naming this request: nothing committed under it.
    None,
    /// A stored original for this request and actor: a claim to replay.
    Recorded,
    /// The station's Empty original for this request and actor: the pull
    /// found nothing ready, claimed nothing, and its request is ended
    /// (design ecc45bb1 Q1, item 2ae53ee2). Replaying it claims nothing.
    Empty,
}

/// Ask the server's receipt door what the store holds for `request_id`
/// (`GET /api/stations/claims/{id}`, backlog 614c2bb7). Only the door's
/// own 404 — a JSON body naming this request with no receipt — reads as
/// [`ReceiptRead::None`]. A bare 404 is a server without the door, and a
/// wrong target answers instead of erroring, so it is an error like any
/// other unreadable answer, and the caller keeps its request.
pub(crate) async fn receipt_at(
    http: &crate::machine_http::MachineClient,
    base: &str,
    actor: &str,
    registered: Option<&str>,
    request_id: uuid::Uuid,
) -> Result<ReceiptRead> {
    let (status, bytes) = crate::sor_client::api_response_at_signed_with(
        http,
        base,
        reqwest::Method::GET,
        &format!("/api/stations/claims/{request_id}"),
        None,
        crate::identity::Signature::As(actor.to_owned()),
        &[],
    )
    .await?;
    let body = String::from_utf8_lossy(&bytes);
    let read = SelectionReceipt::from_door(request_id, status.as_u16(), &body);
    let Some(receipt) = read.map_err(anyhow::Error::msg)? else {
        return Ok(ReceiptRead::None);
    };
    if !names_puller(receipt["actor"].as_str(), actor, registered) {
        bail!("the receipt door returned an original for another actor");
    }
    if receipt.is_empty_pull() {
        return Ok(ReceiptRead::Empty);
    }
    Ok(ReceiptRead::Recorded)
}

// No `Debug` outside tests: it would print the original `receipt_json` holds.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(Debug))]
pub(crate) struct Pending {
    base: String,
    actor: String,
    pub station: String,
    pub request_id: uuid::Uuid,
    pub run_id: uuid::Uuid,
    receipt_json: Option<String>,
}

/// A local transport journal, not claim authority. The machine door
/// still authenticates every replay and returns the original receipt.
pub(crate) struct Journal {
    lock: std::fs::File,
    path: std::path::PathBuf,
    base: String,
    actor: String,
    pending: Option<Pending>,
}

/// AN EXPLICIT UNLOCK, NOT A BARE CLOSE (backlog cd70d4b0). A flock
/// belongs to the open file description, and a fork anywhere in the
/// process copies that description into the child until it execs; a
/// close releases the lock only once every copy is gone, an unlock
/// releases it for all of them. Gate-run 4cf59a86 read a test's own
/// dropped journal as "another station pull" because a concurrent test
/// held a forked child in pre_exec.
impl Drop for Journal {
    fn drop(&mut self) {
        let _ = self.lock.unlock();
    }
}

/// Where every journal of this account lives: the local state
/// directory, or a per-process scratch path under test. One function, so
/// the pending view ([`inspect_journal`]) reads the directory the pull
/// writes.
fn journal_root() -> Result<std::path::PathBuf> {
    if cfg!(test) {
        return Ok(crate::own_temp::own_temp_path("boss-station-pull-tests"));
    }
    Ok(dirs::state_dir()
        .context("station pull requires a local state directory")?
        .join("boss/station-pull"))
}

/// One journal per actor per jobs instance: the file name binds both.
fn journal_key(base: &str, actor: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(format!("{base}\0{actor}")))
}

impl Journal {
    pub(crate) fn open(base: &str, actor: &str) -> Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        let key = journal_key(base, actor);
        let root = journal_root()?;
        std::fs::create_dir_all(&root).context("creating the station pull journal directory")?;
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(root.join(format!("{key}.lock")))?;
        lock.try_lock().map_err(|error| {
            anyhow::anyhow!("another station pull may own {actor}'s pending request: {error}")
        })?;
        let path = root.join(format!("{key}.json"));
        let pending: Option<Pending> = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("reading station pull journal {}", path.display()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        if pending
            .as_ref()
            .is_some_and(|pending| pending.base != base || pending.actor != actor)
        {
            bail!("station pull journal belongs to another instance or actor; nothing claimed");
        }
        Ok(Self {
            lock,
            path,
            base: base.into(),
            actor: actor.into(),
            pending,
        })
    }

    pub(crate) fn pending_station(&self) -> Option<&str> {
        self.pending
            .as_ref()
            .map(|pending| pending.station.as_str())
    }

    fn save(&mut self, pending: Option<Pending>) -> Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let temporary = self
            .path
            .with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(&serde_json::to_vec(&pending)?)?;
        file.sync_all()?;
        std::fs::rename(&temporary, &self.path)?;
        let parent = self
            .path
            .parent()
            .context("station pull journal has no parent")?;
        std::fs::File::open(parent)?.sync_all()?;
        self.pending = pending;
        Ok(())
    }

    /// A pull under a minted id, as every caller made before 06d3a8f2;
    /// production goes through [`Journal::request_as`].
    #[cfg(test)]
    pub(crate) fn request(&mut self, station: &str) -> Result<Pending> {
        self.request_as(station, None)
    }

    /// THE CALLER'S REQUEST ID (backlog 06d3a8f2). A caller that
    /// reserved under an id settles only on the outcome recorded for that
    /// exact id (design cccd9440), so `wanted` becomes the new request's
    /// id instead of a minted one. A pending request is the one the
    /// server may already have committed, and only a replay of its own id
    /// can settle it: a caller's other id never replaces it. The nil id
    /// names no request at all.
    pub(crate) fn request_as(
        &mut self,
        station: &str,
        wanted: Option<uuid::Uuid>,
    ) -> Result<Pending> {
        if wanted.is_some_and(|id| id.is_nil()) {
            bail!("the nil uuid names no station pull request; nothing claimed");
        }
        if let Some(pending) = &self.pending {
            if let Some(wanted) = wanted
                && wanted != pending.request_id
            {
                bail!(
                    "pending station pull {} at {} is not the caller's request {wanted}; reconcile \
                     it (a pull without --request replays it) before pulling under another id; \
                     nothing claimed",
                    pending.request_id,
                    pending.station
                );
            }
            if pending.station != station {
                bail!(
                    "pending station pull {} belongs to {}; reconcile it before pulling \
                     {station} (`boss station pending` shows it and what the server holds)",
                    pending.request_id,
                    pending.station
                );
            }
            return Ok(pending.clone());
        }
        let pending = Pending {
            base: self.base.clone(),
            actor: self.actor.clone(),
            station: station.into(),
            request_id: wanted.unwrap_or_else(uuid::Uuid::new_v4),
            run_id: uuid::Uuid::new_v4(),
            receipt_json: None,
        };
        self.save(Some(pending.clone()))?;
        Ok(pending)
    }

    pub(crate) fn remember(&mut self, original: &str) -> Result<()> {
        let mut pending = self
            .pending
            .clone()
            .context("no pending station request for this receipt")?;
        if pending
            .receipt_json
            .as_ref()
            .is_some_and(|previous| previous != original)
        {
            bail!("native replay changed its original selection receipt; pending request retained");
        }
        pending.receipt_json = Some(original.into());
        self.save(Some(pending))
    }

    pub(crate) fn empty(&mut self) -> Result<()> {
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.receipt_json.is_some())
        {
            bail!("native replay answered empty after a recorded claim; pending request retained");
        }
        self.save(None)
    }

    pub(crate) fn refused(&mut self, refusal: &RecordedRefusal) -> Result<()> {
        use sha2::{Digest, Sha256};
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let digest = hex::encode(Sha256::digest(refusal.original.as_bytes()));
        let path = self
            .path
            .with_extension(format!("{}.{digest}.refused.json", refusal.request_id));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(refusal.original.as_bytes())?;
                file.sync_all()?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                if std::fs::read(&path)? != refusal.original.as_bytes() {
                    bail!("retained native refusal differs; pending request retained");
                }
            }
            Err(error) => return Err(error.into()),
        }
        std::fs::File::open(&path)?.sync_all()?;
        std::fs::File::open(path.parent().context("refusal record has no parent")?)?.sync_all()?;
        self.save(None)
    }

    /// End a request the receipt door holds nothing for. One
    /// that already returned a receipt keeps it: the server answering
    /// "none" for it is a contradiction to read, not a claim to forget.
    pub(crate) fn unclaimed(&mut self) -> Result<()> {
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.receipt_json.is_some())
        {
            bail!(
                "the server read no receipt for a request that recorded one; pending request retained"
            );
        }
        self.save(None)
    }

    pub(crate) fn handed(&mut self) -> Result<()> {
        self.save(None)
    }
}

#[cfg(test)]
pub(crate) async fn claim_next_at(
    http: &crate::machine_http::MachineClient,
    base: &str,
    station: &str,
    actor: &str,
    registered: Option<&str>,
    request_id: uuid::Uuid,
) -> Result<Option<SelectionReceipt>> {
    let none = std::collections::BTreeSet::new();
    claim_next_declining_at(http, base, station, actor, registered, request_id, &none).await
}

/// One `claim-next`, passing over the packets in `declined` — the ones
/// this pull's own dispatch door already refused as carried by a car
/// (backlog 96d3dd84). An empty list sends the request every caller sent
/// before the field, so a server without it still answers the first try.
pub(crate) async fn claim_next_declining_at(
    http: &crate::machine_http::MachineClient,
    base: &str,
    station: &str,
    actor: &str,
    registered: Option<&str>,
    request_id: uuid::Uuid,
    declined: &std::collections::BTreeSet<String>,
) -> Result<Option<SelectionReceipt>> {
    let requested_station = station;
    let station = percent_encoding::utf8_percent_encode(station, crate::job::QUERY_VALUE);
    let mut body = serde_json::json!({"request_id": request_id});
    if !declined.is_empty() {
        body["declined"] = serde_json::json!(declined);
    }
    let (status, bytes) = crate::sor_client::api_response_at_signed_with(
        http,
        base,
        reqwest::Method::POST,
        &format!("/api/stations/{station}/claim-next"),
        Some(body),
        crate::identity::Signature::As(actor.to_owned()),
        &[],
    )
    .await
    .map_err(|error| anyhow::anyhow!("station pull request {request_id}: {error:#}"))?;
    if status == reqwest::StatusCode::NO_CONTENT {
        return Ok(None);
    }
    let original = String::from_utf8(bytes).context("selection receipt was not UTF-8")?;
    if status == reqwest::StatusCode::CONFLICT
        && let Ok(receipt) = SelectionReceipt::from_json(original.clone())
        && receipt["version"] == 2
        && receipt["outcome"] == "resource-refused"
        && receipt.get("owner_consumption_hash").is_some()
        && receipt.get("claimed_step").is_none()
        && receipt["selected"]["job_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
        && receipt["selected"]["step_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
        && receipt["refusal"].is_object()
        && receipt["refused_step"]["status"] == "ready"
        && receipt["refused_step"]["id"] == receipt["selected"]["step_id"]
        && receipt["refused_step"]["job_id"] == receipt["selected"]["job_id"]
        && matches_request(&receipt, request_id, requested_station, actor, registered)
    {
        return Err(RecordedRefusal {
            original,
            request_id,
        }
        .into());
    }
    // Computed after the server looked the request up, so nothing ever
    // committed under it: typed on its own, with no receipt to ask for.
    if status == reqwest::StatusCode::CONFLICT
        && let Some(withheld) =
            boss_jobs::urgent_first::WithheldPull::read(&original, request_id, requested_station)
    {
        return Err(withheld.into());
    }
    if status != reqwest::StatusCode::CREATED {
        if status.is_client_error() {
            return Err(AnsweredRefusal {
                request_id,
                station: requested_station.into(),
                status,
                original,
            }
            .into());
        }
        bail!("station pull request {request_id} at {requested_station} -> {status}: {original}");
    }
    let receipt = SelectionReceipt::from_json(original)?;
    if !matches_request(&receipt, request_id, requested_station, actor, registered) {
        // The refusal names what the original said, so the next reader
        // does not have to fetch it from the store to learn which half
        // disagreed (backlog 9bd65d7c took a receipt-door read to learn).
        bail!(
            "station pull request {request_id} at {requested_station} as {actor}{}: the returned \
             original belongs to another request, station or actor (request {}, station {}, \
             actor {}); nothing filed",
            registered.map_or(String::new(), |id| format!(" ({id})")),
            receipt["request_id"],
            receipt["station"]["name"],
            receipt["actor"],
        );
    }
    Ok(Some(receipt))
}

/// Whether an original is this pull's own. `station` is the station the
/// pull ASKED at — the receipt's `station` — and never its
/// `claim_station`: a pull at a group resolves to a queue in its subtree
/// (`station_resolution: deepest-queue`), so the claim station is the
/// server's answer, not the pull's identity (backlog 9bd65d7c).
fn matches_request(
    receipt: &SelectionReceipt,
    request: uuid::Uuid,
    station: &str,
    actor: &str,
    registered: Option<&str>,
) -> bool {
    receipt["request_id"].as_str() == Some(request.to_string().as_str())
        && receipt["station"]["name"].as_str() == Some(station)
        && names_puller(receipt["actor"].as_str(), actor, registered)
}

/// Only fresh server observations can retire a pending transport attempt.
pub(crate) async fn attempt_ended_at(
    http: &crate::machine_http::MachineClient,
    base: &str,
    actor: &str,
    pending: &Pending,
    receipt: &SelectionReceipt,
) -> Result<bool> {
    async fn get(
        http: &crate::machine_http::MachineClient,
        base: &str,
        actor: &str,
        path: &str,
    ) -> Result<Option<serde_json::Value>> {
        crate::sor_client::api_at_signed(
            http,
            base,
            reqwest::Method::GET,
            path,
            None,
            crate::identity::Signature::As(actor.to_owned()),
        )
        .await
    }
    match get(http, base, actor, &format!("/api/jobs/{}", pending.run_id)).await {
        Err(error) if format!("{error:#}").contains("-> 404 Not Found") => {}
        Err(error) => {
            return Err(error.context("reading the planned run during pull reconciliation"));
        }
        Ok(Some(run)) => {
            let run = run.get("data").unwrap_or(&run);
            if run["id"].as_str() != Some(pending.run_id.to_string().as_str())
                || run["kind"] != "agent-run"
            {
                bail!("planned run read returned a different record; pending request retained");
            }
            if run["status"] != "closed" {
                return Ok(false);
            }
        }
        Ok(None) => bail!("planned run read answered no record; pending request retained"),
    }
    let packet = receipt["selected"]["job_id"]
        .as_str()
        .context("original has no selected packet")?;
    let step_id = receipt["selected"]["step_id"]
        .as_str()
        .context("original has no selected step")?;
    let source = get(http, base, actor, &format!("/api/jobs/{packet}"))
        .await?
        .context("source read answered no record")?;
    if crate::envelope::job_id(&source) != Some(packet) {
        bail!("source read returned another packet; pending request retained");
    }
    let step = crate::envelope::steps(&source)
        .into_iter()
        .find(|step| step["id"] == step_id)
        .context("selected source step is unavailable; pending request retained")?;
    Ok(matches!(
        step["status"].as_str(),
        Some("ready" | "completed" | "skipped")
    ))
}

// ---- THE PENDING VIEW (backlog b1b5c0aa, design 73e6ed27) ----
//
// On 2026-11-26 an Engineering pull stopped on "a pending native pull at
// build must be reconciled", and nothing could SHOW the entry it named:
// the triage read the journal file by hand and the receipt door and the
// planned run through raw API calls, and the only verb that touches a
// pending entry is the pull itself, which sends claim-next. This is the
// read-only half the design decided first. It reads; it never ends an
// entry. Retiring one needs a durable server-owned outcome or the
// ordinary lifecycle's completion (design 73e6ed27 Q1/Q2), and neither
// is a read at one moment.

/// What the actor's journal on one jobs instance holds, read for the
/// pending view.
#[cfg_attr(test, derive(Debug))]
pub(crate) enum JournalView {
    /// No journal, or one holding JSON `null`: nothing pending here.
    Clear,
    /// A pending request, with the journal file's own bytes digested, so
    /// a later reader can tell the file this view saw from another.
    Pending {
        pending: Pending,
        path: std::path::PathBuf,
        sha256: String,
        bytes: usize,
    },
}

/// What the view says of a stored original: its digest and the names it
/// carries, never the original itself.
#[derive(Debug, PartialEq)]
pub(crate) struct OriginalView {
    sha256: String,
    /// The actor it was recorded for. The receipt door serves an original
    /// to that actor and refuses everyone else (`boss-jobs`
    /// `station_claim_receipt_read`), so being served it under the pull's
    /// own signature is the server saying the two are one agent.
    actor: String,
    packet: Option<String>,
    step: Option<String>,
}

/// What a stored original says its pull got.
#[derive(Debug, PartialEq)]
pub(crate) enum Standing {
    /// A claimed step, at this station when the original names one.
    Claimed(Option<String>),
    /// No claimed step: the station recorded this outcome instead.
    Unclaimed(String),
    /// The station had nothing ready.
    Empty,
}

/// What the server holds for one pending request, judged from the
/// receipt door and the planned run — the design's four outcomes.
#[derive(Debug, PartialEq)]
pub(crate) enum Evidence {
    /// The receipt door holds this request's original: a pull at the
    /// same station replays it, which is the ordinary lifecycle.
    Stored {
        original: OriginalView,
        standing: Standing,
    },
    /// The planned run exists and agrees with the stored original: the
    /// run's own lifecycle owns the attempt.
    Linked {
        original: OriginalView,
        run_status: String,
        /// False when the run cites its original by a reference that is
        /// not the original's own digest — a parts manifest, or another
        /// original. Telling those apart takes a file read this view does
        /// not make, so only identities were compared.
        original_compared: bool,
    },
    /// The door's own 404 for this request, and a 404 for the planned
    /// run, at the moment of the read. Not a terminal outcome: an original
    /// whose commit is still in flight can land after it.
    NoReceiptObserved,
    /// Anything else, naming why. The entry stays pending.
    Unavailable(String),
}

/// Read the actor's journal on `base` without creating anything: no
/// directory, no lock file, no journal. The lock is taken SHARED, so a
/// pull holding it (exclusively, [`Journal::open`]) refuses this read
/// rather than being read half-written, and this read held for a moment
/// refuses a pull the same way it refuses a second pull.
pub(crate) fn inspect_journal(
    root: &std::path::Path,
    base: &str,
    actor: &str,
) -> Result<JournalView> {
    let key = journal_key(base, actor);
    let path = root.join(format!("{key}.json"));
    let lock = match std::fs::File::open(root.join(format!("{key}.lock"))) {
        Ok(lock) => lock,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // The pull creates the lock before it ever writes the journal,
            // so a journal without one was not written by it: say so.
            if path.try_exists()? {
                bail!(
                    "station pull journal {} has no lock file beside it; nothing read",
                    path.display()
                );
            }
            return Ok(JournalView::Clear);
        }
        Err(error) => {
            return Err(error).context("opening the station pull journal lock");
        }
    };
    match lock.try_lock_shared() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => bail!(
            "a station pull holds {actor}'s journal now; nothing read — inspect again when it ends"
        ),
        Err(std::fs::TryLockError::Error(error)) => {
            return Err(error).context("locking the station pull journal to read it");
        }
    }
    let read = read_journal(&path, base, actor);
    let _ = lock.unlock();
    read
}

fn read_journal(path: &std::path::Path, base: &str, actor: &str) -> Result<JournalView> {
    use sha2::{Digest, Sha256};
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(JournalView::Clear);
        }
        Err(error) => {
            return Err(error).with_context(|| format!("reading {}", path.display()));
        }
    };
    // Where it broke, never serde's own text: that can quote the value it
    // stopped on, and this file can hold an original.
    let pending: Option<Pending> = serde_json::from_slice(&bytes).map_err(|error| {
        anyhow::anyhow!(
            "station pull journal {} ({} bytes, sha256 {}) is not a pending entry (line {} \
             column {}); nothing read from the server",
            path.display(),
            bytes.len(),
            hex::encode(Sha256::digest(&bytes)),
            error.line(),
            error.column()
        )
    })?;
    let Some(pending) = pending else {
        return Ok(JournalView::Clear);
    };
    if pending.base != base || pending.actor != actor {
        bail!(
            "station pull journal {} belongs to another instance or actor; nothing read",
            path.display()
        );
    }
    Ok(JournalView::Pending {
        pending,
        path: path.to_owned(),
        sha256: hex::encode(Sha256::digest(&bytes)),
        bytes: bytes.len(),
    })
}

/// What a door answered, without its body: a door answering in the wrong
/// shape can still answer with an original (a 404 naming one, the 201 or
/// 409 a claim answers), and raw receipts stay at the receipt door's own
/// scope (design 73e6ed27).
fn unquoted(door: &str, (status, body): (u16, &[u8])) -> String {
    format!(
        "{door} answered {status} ({} bytes, sha256 {}; not quoted)",
        body.len(),
        boss_core::evidence::sha256_hex(body)
    )
}

/// A name a record carries, for a message: a string as it is, anything
/// else never printed.
fn named(value: &serde_json::Value) -> &str {
    value.as_str().unwrap_or("(no name)")
}

/// Judge the two answers — the receipt door's `(status, body)` and the
/// planned run's — into one of the four outcomes. Pure, so every shape
/// the design names is tested without a server. Only the door's own 404
/// reads as "none held" ([`SelectionReceipt::from_door`]); the run's 404
/// is read only beside it, because the door answering in its own shape on
/// the same connection is the control read that says this is the right
/// instance.
pub(crate) fn judge(pending: &Pending, receipt: (u16, &[u8]), run: (u16, &[u8])) -> Evidence {
    use boss_core::evidence::EvidenceRef;
    let unavailable = |why: &str| Evidence::Unavailable(why.into());
    let original = std::str::from_utf8(receipt.1)
        .ok()
        .and_then(|body| SelectionReceipt::from_door(pending.request_id, receipt.0, body).ok());
    let Some(original) = original else {
        return Evidence::Unavailable(format!(
            "{}, which is neither this request's original nor the door's own \"none held\"",
            unquoted("the receipt door", receipt)
        ));
    };
    let run: Option<serde_json::Value> = match run.0 {
        404 => None,
        200 => match serde_json::from_slice(run.1) {
            Ok(run) => Some(run),
            Err(_) => {
                return Evidence::Unavailable(format!(
                    "{}, which is not JSON",
                    unquoted("the planned run read", run)
                ));
            }
        },
        _ => return Evidence::Unavailable(unquoted("the planned run read", run)),
    };
    let Some(original) = original else {
        if pending.receipt_json.is_some() {
            return unavailable(
                "the journal recorded an original for this request and the receipt door holds none",
            );
        }
        if run.is_some() {
            return unavailable(
                "the planned run exists and the receipt door holds no original for its request",
            );
        }
        return Evidence::NoReceiptObserved;
    };
    if original["station"]["name"].as_str() != Some(pending.station.as_str()) {
        return Evidence::Unavailable(format!(
            "the stored original was asked at {}, not at {}",
            named(&original["station"]["name"]),
            pending.station
        ));
    }
    let Some(actor) = original["actor"].as_str() else {
        return unavailable("the stored original names no actor");
    };
    if pending
        .receipt_json
        .as_deref()
        .is_some_and(|recorded| recorded != original.json())
    {
        return unavailable(
            "the stored original differs from the bytes this journal recorded for it",
        );
    }
    let text = |value: &serde_json::Value| value.as_str().map(str::to_owned);
    let view = OriginalView {
        sha256: boss_core::evidence::sha256_hex(original.json().as_bytes()),
        actor: actor.to_owned(),
        packet: text(&original["selected"]["job_id"]),
        step: text(&original["selected"]["step_id"]),
    };
    let standing = if original.is_empty_pull() {
        Standing::Empty
    } else if original["claimed_step"].is_object() {
        let claim = &original["claim_station"];
        Standing::Claimed(text(&claim["name"]).or_else(|| text(&claim["id"])))
    } else {
        Standing::Unclaimed(named(&original["outcome"]).to_owned())
    };
    let Some(run) = run else {
        return Evidence::Stored {
            original: view,
            standing,
        };
    };
    let run = run
        .get("data")
        .filter(|data| data.is_object())
        .unwrap_or(&run);
    let planned = pending.run_id.to_string();
    if run["kind"] != "agent-run" || run["id"].as_str() != Some(planned.as_str()) {
        return Evidence::Unavailable(format!(
            "the planned run read returned another record (kind {}, id {})",
            named(&run["kind"]),
            named(&run["id"])
        ));
    }
    if !matches!(standing, Standing::Claimed(_)) {
        return unavailable("a planned run exists for a pull its original records as no claim");
    }
    let metadata = &run["metadata"];
    if metadata["agent"]
        .as_str()
        .is_some_and(|agent| agent != pending.actor && agent != actor)
    {
        return Evidence::Unavailable(format!(
            "the planned run runs as {}, the pull was made by {} and recorded for {actor}",
            named(&metadata["agent"]),
            pending.actor
        ));
    }
    let next = &metadata["selected_by"]["next"];
    if next
        .get("run_id")
        .is_some_and(|id| id.as_str() != Some(planned.as_str()))
    {
        return unavailable("the planned run's selection names another planned run");
    }
    let cited = &next["receipt_json"];
    let original_compared = match (cited.as_str(), EvidenceRef::from_value(cited)) {
        (Some(text), _) if text == original.json() => true,
        (Some(_), _) => {
            return unavailable("the planned run's selection original differs from the stored one");
        }
        // A `json-v1` reference digests the original as a JSON string.
        (None, Some(Ok(reference))) => {
            serde_json::to_vec(original.json()).is_ok_and(|bytes| reference.verify(&bytes).is_ok())
        }
        (None, Some(Err(_))) => {
            return unavailable("the planned run's reference to its original is malformed");
        }
        (None, None) => {
            return unavailable("the planned run records no native selection original");
        }
    };
    if text(&metadata["packet"]) != view.packet {
        return Evidence::Unavailable(format!(
            "the planned run names source packet {}, the original {}",
            named(&metadata["packet"]),
            named(&original["selected"]["job_id"])
        ));
    }
    if metadata["claim_receipt"]
        .get("id")
        .is_some_and(|id| text(id) != view.step)
    {
        return unavailable("the planned run claims another step than the original");
    }
    Evidence::Linked {
        original: view,
        run_status: text(&run["status"]).unwrap_or_else(|| "unknown".into()),
        original_compared,
    }
}

/// Read the receipt door and the planned run, by GET, once each, and
/// judge them. Nothing else is sent: no claim-next, no run filed, no
/// release. A read that cannot be made is Unavailable, never absence.
pub(crate) async fn inspect_at(
    http: &crate::machine_http::MachineClient,
    base: &str,
    pending: &Pending,
) -> Evidence {
    let read = |path: String| async move {
        crate::sor_client::api_response_at_signed_with(
            http,
            base,
            reqwest::Method::GET,
            &path,
            None,
            crate::identity::Signature::As(pending.actor.clone()),
            &[],
        )
        .await
        .map(|(status, bytes)| (status.as_u16(), bytes))
    };
    let receipt = read(format!("/api/stations/claims/{}", pending.request_id)).await;
    let run = read(format!("/api/jobs/{}", pending.run_id)).await;
    match (receipt, run) {
        (Ok(receipt), Ok(run)) => judge(pending, (receipt.0, &receipt.1), (run.0, &run.1)),
        (Err(error), _) => Evidence::Unavailable(format!("reading the receipt door: {error:#}")),
        (_, Err(error)) => Evidence::Unavailable(format!("reading the planned run: {error:#}")),
    }
}

/// The view as printed: what the journal holds, what the server holds,
/// and that nothing was changed. The original itself is never printed —
/// its digest, the actor it was recorded for and the packet and step it
/// names are — so the view adds no reader of a receipt beyond the door's
/// own scope.
pub(crate) fn render(
    (path, journal_sha, bytes): (&std::path::Path, &str, usize),
    pending: &Pending,
    evidence: &Evidence,
    at: &str,
) -> String {
    let recorded = pending
        .receipt_json
        .as_deref()
        .map_or("none".into(), |original| {
            format!(
                "sha256 {}",
                boss_core::evidence::sha256_hex(original.as_bytes())
            )
        });
    let station = &pending.station;
    let described = |original: &OriginalView| {
        format!(
            "sha256 {}, recorded for {}; packet {}, step {}",
            original.sha256,
            original.actor,
            original.packet.as_deref().unwrap_or("-"),
            original.step.as_deref().unwrap_or("-"),
        )
    };
    let outcome = match evidence {
        Evidence::Stored { original, standing } => {
            let original = described(original);
            match standing {
                Standing::Empty => format!(
                    "stored-original ({original}) — the station recorded this request as finding \
                     nothing; a pull at {station} replays that and ends the request"
                ),
                Standing::Claimed(at) => format!(
                    "stored-original ({original}) — claimed at {}, and the planned run read \
                     answered 404; the ordinary lifecycle owns it: a pull at {station} replays it",
                    at.as_deref().unwrap_or("a station it does not name"),
                ),
                Standing::Unclaimed(outcome) => format!(
                    "stored-original ({original}) — it records no claimed step (outcome \
                     {outcome}); a pull at {station} replays it"
                ),
            }
        }
        Evidence::Linked {
            original,
            run_status,
            original_compared,
        } => format!(
            "linked-run ({}) — planned run {} is {run_status} and agrees with the stored \
             original{}; the run's own lifecycle owns the attempt",
            described(original),
            pending.run_id,
            if *original_compared {
                ""
            } else {
                " by name: it cites its original by a reference this view does not open, so only \
                 identities were compared"
            },
        ),
        Evidence::NoReceiptObserved => format!(
            "no-receipt-observed — at {at} the receipt door held no original for this request, \
             and the planned run read answered 404 (no such run, or one outside this actor's read \
             scope: the door answers both alike). A read at one moment, not an outcome: an \
             original still in flight can commit after it"
        ),
        Evidence::Unavailable(why) => format!("unavailable or contradictory — {why}"),
    };
    format!(
        "pending station pull — {} on {}\n\
         \x20 journal     {} ({bytes} bytes, sha256 {journal_sha})\n\
         \x20 station     {station} (where the pull asked)\n\
         \x20 request     {}\n\
         \x20 planned run {}\n\
         \x20 recorded    {recorded}\n\
         \x20 read at     {at}\n\
         evidence: {outcome}\n\
         nothing was claimed, filed, released or written: the entry stays pending, and only \
         the ordinary lifecycle or a durable server-owned outcome may end it (design 73e6ed27)\n",
        pending.actor,
        pending.base,
        path.display(),
        pending.request_id,
        pending.run_id,
    )
}

/// The pending view as text, and why the server's evidence could not be
/// read as one of the outcomes, when it could not.
#[derive(Debug)]
pub(crate) struct PendingView {
    pub(crate) text: String,
    pub(crate) unavailable: Option<String>,
}

/// Everything `boss station pending` reads, in one place: the journal
/// under `root`, then the two doors. The verb adds only the instance, the
/// signature, the client and the clock, so a test over the wire sees every
/// request the verb sends (backlog b1b5c0aa: the count was first pinned
/// below this, and a third read made above it went unseen).
pub(crate) async fn view_at(
    http: &crate::machine_http::MachineClient,
    base: &str,
    actor: &str,
    root: &std::path::Path,
    clock: impl Fn() -> chrono::DateTime<chrono::Utc>,
) -> Result<PendingView> {
    let JournalView::Pending {
        pending,
        path,
        sha256,
        bytes,
    } = inspect_journal(root, base, actor)?
    else {
        return Ok(PendingView {
            text: format!(
                "no pending station pull for {actor} on {base}; nothing read from the server\n"
            ),
            unavailable: None,
        });
    };
    let evidence = inspect_at(http, base, &pending).await;
    let at = clock().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    Ok(PendingView {
        text: render((&path, &sha256, bytes), &pending, &evidence, &at),
        unavailable: match evidence {
            Evidence::Unavailable(why) => Some(format!(
                "pending station pull {}: evidence unavailable or contradictory ({why}); the \
                 entry stays pending",
                pending.request_id
            )),
            _ => None,
        },
    })
}

/// `boss station pending`: the pending view for the actor a pull signs
/// as, on the instance a pull reads. Exits nonzero only when the server's
/// evidence is unavailable or contradictory, after printing the view.
/// `clock` stamps the read time once both reads are answered; the CLI
/// boundary hands in the wall clock (infra/lint/no-wallclock.sh).
pub(crate) async fn show_pending(clock: impl Fn() -> chrono::DateTime<chrono::Utc>) -> Result<()> {
    let base = crate::sor_client::resolve_jobs_base(None)?;
    // The journal is keyed by the actor the pull signs its writes as, so
    // the view reads that key, not the one a bare read would sign as.
    let actor = crate::identity::sign(&reqwest::Method::POST, "/api/jobs")?;
    let http = crate::sor_client::machine_client()?;
    let view = view_at(&http, &base, &actor, &journal_root()?, clock).await?;
    print!("{}", view.text);
    match view.unavailable {
        Some(why) => bail!("{why}"),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGINAL: &str = "{\n  \"version\": 1, \"actor\": \"agent-codex\", \"request_id\": \"f679ad30-8400-4440-8675-21e3863c97ea\",\n  \"station\": {\"name\": \"company\", \"id\": \"tree-root\"},\n  \"selected\": {\"job_id\": \"packet\", \"step_id\": \"step\"},\n  \"claimed_step\": {\"id\": \"step\", \"job_id\": \"packet\", \"spec_slug\": \"build\", \"status\": \"active\", \"assignee_id\": \"agent-codex\"}\n}";

    fn request_id() -> uuid::Uuid {
        uuid::Uuid::parse_str("f679ad30-8400-4440-8675-21e3863c97ea").unwrap()
    }

    /// A dropped journal frees its actor's lock even while a copy of the
    /// lock's descriptor lives on. A flock belongs to the open file
    /// description, and every fork in this test binary copies every open
    /// descriptor into the child until it execs — the exec-handshake tests
    /// in train/carried_verdict.rs hold children in pre_exec on purpose,
    /// for up to thirty seconds. A journal released by a bare close stayed
    /// locked while such a copy lived, and the dispatch wire test
    /// a_completed_native_run_clears_its_pending_transport_journal, which
    /// drops a journal and opens it again, read "another station pull may
    /// own" its own request (gate-run 4cf59a86, backlog cd70d4b0) — the
    /// same mechanism as a9ae095b in train/entry.rs and 6ff2ab2d in
    /// train/gate_watch.rs. The copy is planted here, so the release is
    /// judged with it alive.
    #[test]
    fn a_dropped_journal_frees_its_lock_while_a_forked_copy_lives() {
        let base = format!("http://journal-release-{}.invalid", uuid::Uuid::new_v4());
        let journal = Journal::open(&base, "agent-codex").unwrap();
        let inherited = journal.lock.try_clone().unwrap();
        drop(journal);
        let reopened = Journal::open(&base, "agent-codex");
        drop(inherited);
        assert!(
            reopened.is_ok(),
            "a dropped journal must not stay locked through a forked copy: {:#}",
            reopened.err().unwrap()
        );
    }

    /// THE CALLER'S REQUEST ID IS THE PULL'S (backlog 06d3a8f2). The
    /// build-runner reserves under an id and settles only on the outcome
    /// for that exact id (design cccd9440), so the journal records the
    /// id it is handed, keeps it across a reopen, and replays it when
    /// asked for it again; without one it still mints its own.
    #[test]
    fn a_callers_request_id_is_the_pulls_request_id() {
        let base = format!("http://journal-caller-{}.invalid", uuid::Uuid::new_v4());
        let wanted = uuid::Uuid::new_v4();
        let mut journal = Journal::open(&base, "agent-codex").unwrap();
        assert_eq!(
            journal
                .request_as("build", Some(wanted))
                .unwrap()
                .request_id,
            wanted,
            "the pull carries the caller's id"
        );
        drop(journal);
        let mut reopened = Journal::open(&base, "agent-codex").unwrap();
        assert_eq!(
            reopened
                .request_as("build", Some(wanted))
                .unwrap()
                .request_id,
            wanted,
            "the same id asked again replays its pending request"
        );
        reopened.handed().unwrap();
        let minted = reopened.request_as("build", None).unwrap().request_id;
        assert!(
            minted != wanted && !minted.is_nil(),
            "without a caller's id the journal mints its own, as before"
        );
    }

    /// A pending request is the one the server may already have
    /// committed; a caller's other id never replaces it, and the nil id
    /// names no request at all.
    #[test]
    fn a_callers_request_id_never_replaces_a_pending_other_and_nil_is_refused() {
        let base = format!(
            "http://journal-caller-other-{}.invalid",
            uuid::Uuid::new_v4()
        );
        let mut journal = Journal::open(&base, "agent-codex").unwrap();
        let refused = journal
            .request_as("build", Some(uuid::Uuid::nil()))
            .map(|pending| pending.request_id);
        assert!(refused.is_err(), "the nil id is refused: {refused:?}");
        assert!(
            journal.pending_station().is_none(),
            "and nothing is journaled"
        );
        let pending = journal.request("build").unwrap().request_id;
        let other = uuid::Uuid::new_v4();
        let error = journal
            .request_as("build", Some(other))
            .map(|pending| pending.request_id)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(&pending.to_string()) && error.contains(&other.to_string()),
            "the refusal names both requests: {error}"
        );
        assert_eq!(
            journal.request("build").unwrap().request_id,
            pending,
            "the pending request is kept"
        );
    }

    /// A request that already returned a receipt cannot be absent from the
    /// server; a no-receipt answer for it is a contradiction, never a
    /// reason to forget the claim it recorded (backlog 614c2bb7).
    #[test]
    fn a_no_receipt_answer_never_ends_a_request_that_recorded_one() {
        let base = format!("http://journal-unclaimed-{}.invalid", uuid::Uuid::new_v4());
        let mut journal = Journal::open(&base, "agent-codex").unwrap();
        let pending = journal.request("company").unwrap();
        journal.remember(ORIGINAL).unwrap();
        assert!(journal.unclaimed().is_err());
        drop(journal);
        let mut reopened = Journal::open(&base, "agent-codex").unwrap();
        assert_eq!(
            reopened.request("company").unwrap().request_id,
            pending.request_id,
            "the recorded claim's request is retained"
        );
    }

    /// An answered 4xx is its own typed refusal, so the pull can ask the
    /// receipt door about it; a 5xx (the uncertain commit) is not.
    #[tokio::test]
    async fn station_pull_types_an_answered_refusal_and_not_a_server_error() {
        let http = crate::sor_client::machine_client().unwrap();
        let (base, served) = crate::sor_client::stub::one_response(
            "409 Conflict",
            "station selection refused: selection ingress deadline expired before commit dispatch",
        )
        .await;
        let error = claim_next_at(&http, &base, "company", "agent-codex", None, request_id())
            .await
            .unwrap_err();
        assert!(served.await.unwrap().is_some());
        let refusal = error
            .downcast_ref::<AnsweredRefusal>()
            .expect("an answered 4xx is typed for the receipt door");
        assert!(refusal.to_string().contains("before commit dispatch"));
        let (base, served) = crate::sor_client::stub::one_response(
            "500 Internal Server Error",
            "native selection commit outcome uncertain; retry original request",
        )
        .await;
        let error = claim_next_at(&http, &base, "company", "agent-codex", None, request_id())
            .await
            .unwrap_err();
        assert!(served.await.unwrap().is_some());
        assert!(
            error.downcast_ref::<AnsweredRefusal>().is_none(),
            "an uncertain commit is never asked about, only replayed"
        );
    }

    /// The receipt door's own 404 names the request; a bare 404 is a server
    /// without the door and is never "no receipt" (backlog 614c2bb7).
    #[tokio::test]
    async fn the_receipt_door_is_believed_only_in_its_own_words() {
        let http = crate::sor_client::machine_client().unwrap();
        let own: &'static str = Box::leak(
            serde_json::json!({"request_id": request_id(), "receipt": null})
                .to_string()
                .into_boxed_str(),
        );
        let (base, served) = crate::sor_client::stub::one_response("404 Not Found", own).await;
        let read = receipt_at(&http, &base, "agent-codex", None, request_id()).await;
        let request = served.await.unwrap().unwrap();
        assert!(matches!(read, Ok(ReceiptRead::None)), "{read:?}");
        assert!(request.starts_with(&format!("GET /api/stations/claims/{} ", request_id())));
        for (status, body) in [
            ("404 Not Found", ""),
            // Review a5cd0260: the right id, but no explicit receipt member.
            (
                "404 Not Found",
                "{\"request_id\":\"f679ad30-8400-4440-8675-21e3863c97ea\",\"error\":\"receipt route unavailable\"}",
            ),
            (
                "404 Not Found",
                "{\"request_id\":\"00000000-0000-0000-0000-000000000000\",\"receipt\":null}",
            ),
            (
                "500 Internal Server Error",
                "reading the selection receipt failed",
            ),
            (
                "403 Forbidden",
                "selection receipt belongs to another actor",
            ),
        ] {
            let (base, served) = crate::sor_client::stub::one_response(status, body).await;
            let read = receipt_at(&http, &base, "agent-codex", None, request_id()).await;
            assert!(served.await.unwrap().is_some());
            assert!(
                read.is_err(),
                "{status} {body:?} must keep the request: {read:?}"
            );
        }
        let (base, served) = crate::sor_client::stub::one_response("200 OK", ORIGINAL).await;
        let read = receipt_at(&http, &base, "agent-codex", None, request_id()).await;
        assert!(served.await.unwrap().is_some());
        assert!(matches!(read, Ok(ReceiptRead::Recorded)), "{read:?}");
    }

    #[tokio::test]
    async fn station_pull_keeps_the_original_receipt_bytes_and_its_own_actor() {
        let (base, served) = crate::sor_client::stub::one_response("201 Created", ORIGINAL).await;
        let http = crate::sor_client::machine_client().unwrap();
        let receipt = claim_next_at(&http, &base, "company", "agent-codex", None, request_id())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            receipt.json(),
            ORIGINAL,
            "the server artifact must be copied, not reserialized"
        );
        let request = served.await.unwrap().unwrap();
        assert!(request.starts_with("POST /api/stations/company/claim-next "));
        let user = request
            .lines()
            .find_map(|line| {
                line.split_once(':')
                    .filter(|(key, _)| key.eq_ignore_ascii_case("x-boss-user"))
                    .map(|(_, value)| {
                        serde_json::from_str::<serde_json::Value>(value.trim()).unwrap()
                    })
            })
            .unwrap();
        assert_eq!(user["id"], "agent-codex");
        assert!(
            !request
                .to_ascii_lowercase()
                .contains(boss_jobs::runner_credential::HEADER)
        );
        let body: serde_json::Value =
            serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(body["request_id"], request_id().to_string());
    }

    #[tokio::test]
    async fn station_pull_distinguishes_empty_from_a_native_refusal() {
        let http = crate::sor_client::machine_client().unwrap();
        let (base, served) = crate::sor_client::stub::one_response("204 No Content", "").await;
        assert!(
            claim_next_at(&http, &base, "company", "agent-codex", None, request_id())
                .await
                .unwrap()
                .is_none()
        );
        assert!(served.await.unwrap().is_some());
        let (base, served) =
            crate::sor_client::stub::one_response("409 Conflict", "native owner unavailable").await;
        let error = claim_next_at(&http, &base, "company", "agent-codex", None, request_id())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("native owner unavailable"));
        assert!(served.await.unwrap().is_some());
    }

    #[tokio::test]
    async fn station_pull_refuses_an_original_for_another_request_station_or_actor() {
        let http = crate::sor_client::machine_client().unwrap();
        for (station, actor, request) in [
            ("company", "agent-codex", uuid::Uuid::nil()),
            ("another-station", "agent-codex", request_id()),
            ("company", "agent-other", request_id()),
        ] {
            let (base, served) =
                crate::sor_client::stub::one_response("201 Created", ORIGINAL).await;
            let answer = claim_next_at(&http, &base, station, actor, None, request).await;
            assert!(
                answer.is_err(),
                "a different selection identity is not this request's claim"
            );
            assert!(served.await.unwrap().is_some());
        }
    }

    /// The original of request 2702eadb as the store holds it (backlog
    /// 9bd65d7c), trimmed to the identity it carries: the registered id,
    /// the group station pulled, and the deepest queue it resolved to.
    const ALIAS_ORIGINAL: &str = "{\"version\": 2, \"actor\": \"agent-claude\", \"request_id\": \"f679ad30-8400-4440-8675-21e3863c97ea\", \"station\": {\"name\": \"algedonic\", \"id\": \"algedonic-row\", \"kind\": \"group\"}, \"claim_station\": {\"name\": \"build\", \"id\": \"build-row\"}, \"station_resolution\": \"deepest-queue\", \"selected\": {\"job_id\": \"packet\", \"step_id\": \"step\"}, \"claimed_step\": {\"id\": \"step\", \"job_id\": \"packet\", \"spec_slug\": \"build\", \"status\": \"active\", \"assignee_id\": \"agent-claude\"}}";

    /// An alias's original names its registered id and the station it
    /// pulled, with the queue it resolved to beside it: that is this
    /// pull's claim. A different request, a different station pulled, or
    /// an id the registry does not tie to the alias is still not.
    #[tokio::test]
    async fn station_pull_takes_its_registered_id_and_a_deepest_queue_original() {
        let http = crate::sor_client::machine_client().unwrap();
        let alias = "claude@algedonic.dev";
        let (base, served) =
            crate::sor_client::stub::one_response("201 Created", ALIAS_ORIGINAL).await;
        let receipt = claim_next_at(
            &http,
            &base,
            "algedonic",
            alias,
            Some("agent-claude"),
            request_id(),
        )
        .await;
        assert!(served.await.unwrap().is_some());
        assert_eq!(
            receipt.unwrap().unwrap().json(),
            ALIAS_ORIGINAL,
            "its own original, resolved to a queue under the pulled station"
        );
        for (station, registered, request) in [
            ("algedonic", Some("agent-claude"), uuid::Uuid::nil()),
            ("build", Some("agent-claude"), request_id()),
            ("algedonic", Some("agent-codex"), request_id()),
            ("algedonic", None, request_id()),
        ] {
            let (base, served) =
                crate::sor_client::stub::one_response("201 Created", ALIAS_ORIGINAL).await;
            let answer = claim_next_at(&http, &base, station, alias, registered, request).await;
            assert!(served.await.unwrap().is_some());
            let said = format!("{:#}", answer.unwrap_err());
            assert!(
                said.contains("\"agent-claude\"") && said.contains("\"algedonic\""),
                "the refusal names what the original said: {said}"
            );
        }
        let (base, served) = crate::sor_client::stub::one_response("200 OK", ALIAS_ORIGINAL).await;
        let read = receipt_at(&http, &base, alias, Some("agent-claude"), request_id()).await;
        assert!(served.await.unwrap().is_some());
        assert!(matches!(read, Ok(ReceiptRead::Recorded)), "{read:?}");
        let (base, served) = crate::sor_client::stub::one_response("200 OK", ALIAS_ORIGINAL).await;
        let read = receipt_at(&http, &base, alias, None, request_id()).await;
        assert!(served.await.unwrap().is_some());
        assert!(read.is_err(), "an unregistered alias owns no other id");
    }

    /// AN EMPTY ORIGINAL ENDS THE REQUEST, IT IS NOT REPLAYED AS A CLAIM
    /// (design ecc45bb1 Q1, item 2ae53ee2). The station will store a pull
    /// that found nothing ready as an Empty original naming no packet. Read
    /// as Recorded, the pull kept the request to replay a claim that never
    /// was. Its own actor and request are still required of it.
    #[tokio::test]
    async fn the_receipt_door_reads_an_empty_original_as_empty() {
        let http = crate::sor_client::machine_client().unwrap();
        let empty = |actor: &str| {
            let original: &'static str = Box::leak(
                serde_json::json!({
                    "version": 2,
                    "event_id": "0b9d2a61-6f0e-4c39-9d8e-2a52a0c2d0b1",
                    "request_id": request_id(),
                    "actor": actor,
                    "station": {"name": "build"},
                    "outcome": "empty",
                    "check_at": "2026-12-14T02:00:00Z",
                })
                .to_string()
                .into_boxed_str(),
            );
            original
        };
        let (base, served) =
            crate::sor_client::stub::one_response("200 OK", empty("agent-codex")).await;
        let read = receipt_at(&http, &base, "agent-codex", None, request_id()).await;
        assert!(served.await.unwrap().is_some());
        assert!(matches!(read, Ok(ReceiptRead::Empty)), "{read:?}");
        let (base, served) =
            crate::sor_client::stub::one_response("200 OK", empty("agent-other")).await;
        let read = receipt_at(&http, &base, "agent-codex", None, request_id()).await;
        assert!(served.await.unwrap().is_some());
        assert!(read.is_err(), "another actor's Empty original: {read:?}");
    }

    // ---- THE PENDING VIEW (backlog b1b5c0aa, design 73e6ed27) ----

    /// A pending entry as the journal records it, at `station`.
    fn journaled(station: &str) -> Pending {
        Pending {
            base: "http://pending-view.invalid".into(),
            actor: "agent-codex".into(),
            station: station.into(),
            request_id: uuid::Uuid::new_v4(),
            run_id: uuid::Uuid::new_v4(),
            receipt_json: None,
        }
    }

    /// The original the receipt door serves for `pending`: asked at
    /// `asked`, resolved to the `build` queue, claimed by `actor`.
    fn original_for(pending: &Pending, asked: &str, actor: &str) -> String {
        serde_json::json!({
            "version": 2, "actor": actor, "request_id": pending.request_id,
            "station": {"name": asked, "id": "st-asked"},
            "claim_station": {"name": "build", "id": "st-build"},
            "selected": {"job_id": "packet-1", "step_id": "step-1"},
            "claimed_step": {"id": "step-1", "job_id": "packet-1", "spec_slug": "build",
                             "status": "active", "assignee_id": actor},
        })
        .to_string()
    }

    /// The receipt door's own 404: this request, an explicit null receipt.
    fn none_held(pending: &Pending) -> String {
        serde_json::json!({"request_id": pending.request_id, "receipt": null}).to_string()
    }

    /// The planned run, filed from `original`.
    fn run_for(pending: &Pending, original: serde_json::Value) -> String {
        serde_json::json!({
            "id": pending.run_id, "kind": "agent-run", "status": "open",
            "metadata": {"packet": "packet-1", "claim_receipt": {"id": "step-1"},
                         "selected_by": {"next": {"run_id": pending.run_id,
                                                  "receipt_json": original}}},
        })
        .to_string()
    }

    /// The packet door's one 404 body (`boss-jobs` `packet_not_found`).
    const NOT_FOUND: &[u8] = b"job not found";

    fn sha(bytes: &str) -> String {
        use sha2::{Digest, Sha256};
        hex::encode(Sha256::digest(bytes.as_bytes()))
    }

    /// The four outcomes the design names are told apart, and each is
    /// read off the two answers alone (design 73e6ed27, "Read-only
    /// inspection"). The incident's own shape — the door's 404 and no
    /// planned run — is NO RECEIPT OBSERVED, never an ended request.
    #[test]
    fn the_pending_view_tells_its_four_outcomes_apart() {
        let pending = journaled("build");
        let none = none_held(&pending);
        assert_eq!(
            judge(&pending, (404, none.as_bytes()), (404, NOT_FOUND)),
            Evidence::NoReceiptObserved,
            "the incident's shape: nothing observed at the read, nothing ended"
        );
        let original = original_for(&pending, "build", "agent-codex");
        assert_eq!(
            judge(&pending, (200, original.as_bytes()), (404, NOT_FOUND)),
            Evidence::Stored {
                original: OriginalView {
                    sha256: sha(&original),
                    actor: "agent-codex".into(),
                    packet: Some("packet-1".into()),
                    step: Some("step-1".into()),
                },
                standing: Standing::Claimed(Some("build".into())),
            },
        );
        let run = run_for(&pending, serde_json::json!(original));
        assert_eq!(
            judge(&pending, (200, original.as_bytes()), (200, run.as_bytes())),
            Evidence::Linked {
                original: OriginalView {
                    sha256: sha(&original),
                    actor: "agent-codex".into(),
                    packet: Some("packet-1".into()),
                    step: Some("step-1".into()),
                },
                run_status: "open".into(),
                original_compared: true,
            },
        );
    }

    /// A GROUP pull asks at one station and claims at a queue in its
    /// subtree: the original is the pull's own when the station it ASKED
    /// at is the journal's, whatever the claim station (backlog 9bd65d7c).
    #[test]
    fn the_pending_view_reads_a_group_pull_as_the_pulls_own() {
        let pending = journaled("engineering");
        let original = original_for(&pending, "engineering", "agent-codex");
        assert!(matches!(
            judge(&pending, (200, original.as_bytes()), (404, NOT_FOUND)),
            Evidence::Stored { standing: Standing::Claimed(Some(ref at)), .. } if at == "build"
        ));
    }

    /// Every answer that is not one of the four is UNAVAILABLE, naming
    /// why, and never read as absence: a wrong target answers instead of
    /// erroring (design 73e6ed27: a wrong kind, unrelated run, changed
    /// original bytes, authorization failure, malformed answer, storage
    /// failure or unresolvable identity keeps the journal pending).
    #[test]
    fn the_pending_view_refuses_to_read_anything_else_as_an_outcome() {
        let pending = journaled("build");
        let none = none_held(&pending);
        let original = original_for(&pending, "build", "agent-codex");
        let mut recorded = pending.clone();
        recorded.receipt_json = Some(original.replace("packet-1", "packet-0"));
        let other_kind =
            run_for(&pending, serde_json::json!(original)).replace("agent-run", "backlog-item");
        // The same JSON in other bytes: an original is its bytes.
        let other_bytes = run_for(&pending, serde_json::json!(original.replacen('{', "{ ", 1)));
        let other_packet = run_for(&pending, serde_json::json!(original))
            .replace("\"packet\":\"packet-1\"", "\"packet\":\"packet-9\"");
        let unrelated = run_for(&pending, serde_json::json!(original)).replace(
            &pending.run_id.to_string(),
            &uuid::Uuid::new_v4().to_string(),
        );
        let elsewhere = journaled_like(&pending, "finance");
        let cases: Vec<(&str, &Pending, (u16, Vec<u8>), (u16, Vec<u8>))> = vec![
            (
                "bare 404: no door here",
                &pending,
                (404, b"not found".to_vec()),
                (404, NOT_FOUND.to_vec()),
            ),
            (
                "denied",
                &pending,
                (403, b"{}".to_vec()),
                (404, NOT_FOUND.to_vec()),
            ),
            (
                "storage failure",
                &pending,
                (500, b"{}".to_vec()),
                (404, NOT_FOUND.to_vec()),
            ),
            (
                "malformed original",
                &pending,
                (200, b"{not json".to_vec()),
                (404, NOT_FOUND.to_vec()),
            ),
            (
                "another actor's original: the door's own refusal",
                &pending,
                (403, b"selection receipt belongs to another actor".to_vec()),
                (404, NOT_FOUND.to_vec()),
            ),
            (
                "an original naming no actor",
                &pending,
                (
                    200,
                    original
                        .replace("\"actor\":\"agent-codex\"", "\"actor\":null")
                        .into_bytes(),
                ),
                (404, NOT_FOUND.to_vec()),
            ),
            (
                "another station's original",
                &elsewhere,
                (200, original.clone().into_bytes()),
                (404, NOT_FOUND.to_vec()),
            ),
            (
                "changed original bytes",
                &recorded,
                (200, original.clone().into_bytes()),
                (404, NOT_FOUND.to_vec()),
            ),
            (
                "a recorded original the door no longer holds",
                &recorded,
                (404, none.clone().into_bytes()),
                (404, NOT_FOUND.to_vec()),
            ),
            (
                "a run without an original",
                &pending,
                (404, none.clone().into_bytes()),
                (
                    200,
                    run_for(&pending, serde_json::json!(original)).into_bytes(),
                ),
            ),
            (
                "a run read denied",
                &pending,
                (200, original.clone().into_bytes()),
                (403, b"{}".to_vec()),
            ),
            (
                "a run read not JSON",
                &pending,
                (200, original.clone().into_bytes()),
                (200, b"<html>".to_vec()),
            ),
            (
                "a wrong kind",
                &pending,
                (200, original.clone().into_bytes()),
                (200, other_kind.into_bytes()),
            ),
            (
                "an unrelated run",
                &pending,
                (200, original.clone().into_bytes()),
                (200, unrelated.into_bytes()),
            ),
            (
                "a run's other original",
                &pending,
                (200, original.clone().into_bytes()),
                (200, other_bytes.into_bytes()),
            ),
            (
                "a run's other packet",
                &pending,
                (200, original.clone().into_bytes()),
                (200, other_packet.into_bytes()),
            ),
        ];
        for (case, pending, receipt, run) in cases {
            let judged = judge(pending, (receipt.0, &receipt.1), (run.0, &run.1));
            assert!(
                matches!(judged, Evidence::Unavailable(ref why) if !why.is_empty()),
                "{case}: {judged:?}"
            );
        }
    }

    /// The printed view names the entry, its outcome and that nothing
    /// changed, and never prints the original itself — only its digest
    /// and the packet and step it names (design 73e6ed27: raw receipt
    /// visibility stays with the receipt door's own scope).
    #[test]
    fn the_pending_view_prints_the_entry_and_its_outcome_but_never_the_original() {
        let mut pending = journaled("build");
        let original = original_for(&pending, "build", "agent-codex");
        pending.receipt_json = Some(original.clone());
        let stored = judge(&pending, (200, original.as_bytes()), (404, NOT_FOUND));
        let view = render(
            (std::path::Path::new("/state/j.json"), "abc", 3),
            &pending,
            &stored,
            "2026-12-15T18:00:00Z",
        );
        for wanted in [
            pending.request_id.to_string(),
            pending.run_id.to_string(),
            "evidence: stored-original".into(),
            sha(&original),
            "nothing was claimed, filed, released or written".into(),
        ] {
            assert!(view.contains(&wanted), "the view lacks {wanted}:\n{view}");
        }
        assert!(
            !view.contains("claimed_step") && !view.contains("assignee_id"),
            "the view printed the original:\n{view}"
        );
        let none = render(
            (std::path::Path::new("/state/j.json"), "abc", 3),
            &journaled("build"),
            &Evidence::NoReceiptObserved,
            "2026-12-15T18:00:00Z",
        );
        assert!(
            none.contains("no-receipt-observed — at 2026-12-15T18:00:00Z")
                && none.contains("not an outcome"),
            "{none}"
        );
    }

    fn journaled_like(pending: &Pending, station: &str) -> Pending {
        Pending {
            station: station.into(),
            ..pending.clone()
        }
    }

    /// THE VIEW CREATES NOTHING AND WAITS FOR NO WRITER. An actor with
    /// no journal reads Clear and leaves no file behind; a journal a pull
    /// holds is refused, not read half-written; a released one is read
    /// with its own bytes digested; a `null` one is Clear.
    #[test]
    fn the_pending_view_reads_the_journal_under_its_lock_and_creates_nothing() {
        let root = journal_root().unwrap();
        let base = format!("http://pending-view-{}.invalid", uuid::Uuid::new_v4());
        let key = journal_key(&base, "agent-codex");
        assert!(matches!(
            inspect_journal(&root, &base, "agent-codex").unwrap(),
            JournalView::Clear
        ));
        assert!(
            !root.join(format!("{key}.lock")).exists()
                && !root.join(format!("{key}.json")).exists(),
            "inspecting an absent journal created a file"
        );
        let mut journal = Journal::open(&base, "agent-codex").unwrap();
        let pending = journal.request("build").unwrap();
        let held = inspect_journal(&root, &base, "agent-codex");
        assert!(
            held.is_err(),
            "a journal a pull holds is not read: {held:?}"
        );
        drop(journal);
        let bytes = std::fs::read(root.join(format!("{key}.json"))).unwrap();
        match inspect_journal(&root, &base, "agent-codex").unwrap() {
            JournalView::Pending {
                pending: read,
                sha256,
                bytes: size,
                ..
            } => {
                assert_eq!(read.request_id, pending.request_id);
                assert_eq!(read.run_id, pending.run_id);
                assert_eq!(read.station, "build");
                assert_eq!(sha256, sha(std::str::from_utf8(&bytes).unwrap()));
                assert_eq!(size, bytes.len());
            }
            JournalView::Clear => panic!("a pending journal read as clear"),
        }
        assert_eq!(
            std::fs::read(root.join(format!("{key}.json"))).unwrap(),
            bytes,
            "the view rewrote the journal"
        );
        let other = inspect_journal(&root, &base, "agent-claude");
        assert!(
            matches!(other, Ok(JournalView::Clear)),
            "another actor's key is another journal: {other:?}"
        );
        Journal::open(&base, "agent-codex")
            .unwrap()
            .handed()
            .unwrap();
        assert!(matches!(
            inspect_journal(&root, &base, "agent-codex").unwrap(),
            JournalView::Clear
        ));
    }

    /// What the two doors answer for one pending entry.
    type Answers = ((u16, String), (u16, String));

    /// The WHOLE view over the wire: `actor` journals a pull at `build`,
    /// the doors answer what `answers` says of it, and back come the view
    /// and every request it sent. Asserted on every call: the two doors
    /// asked once each by GET and nothing else — no claim-next, no run
    /// filed, no release, no third read (design 73e6ed27, "Proof before
    /// delivery") — and the journal's own files left as they were.
    async fn viewed(actor: &str, answers: impl Fn(&Pending) -> Answers) -> PendingView {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let mut journal = Journal::open(&base, actor).unwrap();
        let pending = journal.request("build").unwrap();
        drop(journal);
        let (receipt, run) = answers(&pending);
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let log = seen.clone();
        let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
            let line = format!("{} {}", request.method(), request.uri());
            let (status, body) = if line.contains("/api/stations/claims/") {
                receipt.clone()
            } else if line.contains("/api/jobs/") {
                run.clone()
            } else {
                (404, "no such door".into())
            };
            log.lock().unwrap().push(line);
            async move { (axum::http::StatusCode::from_u16(status).unwrap(), body) }
        });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let root = journal_root().unwrap();
        let before = files_of(&root, &journal_key(&base, actor));
        assert_eq!(before.len(), 2, "the journal and its lock: {before:?}");
        let http = crate::sor_client::machine_client().unwrap();
        let view = view_at(&http, &base, actor, &root, || {
            "2026-12-15T18:00:00Z".parse().unwrap()
        })
        .await
        .unwrap();
        assert_eq!(
            files_of(&root, &journal_key(&base, actor)),
            before,
            "the view changed the journal's files"
        );
        let mut seen = seen.lock().unwrap().clone();
        seen.sort();
        assert_eq!(
            seen,
            vec![
                format!("GET /api/jobs/{}", pending.run_id),
                format!("GET /api/stations/claims/{}", pending.request_id),
            ],
            "the view sent something besides its two reads"
        );
        view
    }

    /// One actor's files under the journal root: name, bytes, and when
    /// each was last written.
    fn files_of(
        root: &std::path::Path,
        key: &str,
    ) -> std::collections::BTreeMap<String, (Vec<u8>, std::time::SystemTime)> {
        std::fs::read_dir(root)
            .unwrap()
            .map(|entry| entry.unwrap())
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(key))
            .map(|entry| {
                let written = entry.metadata().unwrap().modified().unwrap();
                let name = entry.file_name().to_string_lossy().into_owned();
                (name, (std::fs::read(entry.path()).unwrap(), written))
            })
            .collect()
    }

    /// OVER THE WIRE THE VIEW ONLY READS, and only its two doors, for an
    /// agent signing as an alias of the id its original names: the receipt
    /// door serves an original to the actor it records and to nobody else,
    /// so no registry read is needed to say whose it is.
    #[tokio::test]
    async fn the_pending_view_sends_two_reads_and_nothing_else() {
        let none = viewed("codex@algedonic.dev", |pending| {
            (
                (404, none_held(pending)),
                (404, String::from_utf8(NOT_FOUND.to_vec()).unwrap()),
            )
        })
        .await;
        assert!(none.unavailable.is_none(), "{none:?}");
        assert!(none.text.contains("no-receipt-observed"), "{}", none.text);
        let stored = viewed("codex@algedonic.dev", |pending| {
            (
                (200, original_for(pending, "build", "agent-codex")),
                (404, String::from_utf8(NOT_FOUND.to_vec()).unwrap()),
            )
        })
        .await;
        assert!(stored.unavailable.is_none(), "{stored:?}");
        assert!(
            stored.text.contains("evidence: stored-original")
                && stored.text.contains("recorded for agent-codex"),
            "{}",
            stored.text
        );
    }

    /// A MISSING RECEIPT IS NOT AN ENDED REQUEST, AND A 404 IS NOT AN
    /// ABSENT RUN: the packet door answers one 404 for a run that does not
    /// exist and for one outside the caller's scope
    /// (`boss-jobs` `packet_not_found`), so the view says which read
    /// answered and never which of the two it was.
    #[tokio::test]
    async fn the_pending_view_never_calls_a_missing_receipt_an_ended_request() {
        let view = viewed("agent-codex", |pending| {
            (
                (404, none_held(pending)),
                (404, String::from_utf8(NOT_FOUND.to_vec()).unwrap()),
            )
        })
        .await;
        let text = &view.text;
        assert!(
            text.contains("no-receipt-observed — at 2026-12-15T18:00:00Z")
                && text.contains("the entry stays pending")
                && text.contains("outside this actor's read scope"),
            "{text}"
        );
        for claim in ["ended", "planned run is absent", "ends the request"] {
            assert!(!text.contains(claim), "the view claims `{claim}`:\n{text}");
        }
    }

    /// NO ANSWER IS QUOTED. A door that answers in the wrong shape can
    /// still answer with the original — a 404 naming a receipt, the 201 or
    /// 409 a claim answers — and the refusal text must not print it
    /// (design 73e6ed27 keeps raw receipt visibility at the receipt door).
    #[tokio::test]
    async fn the_pending_view_quotes_no_body_a_door_answered() {
        const CAPTURED: &str = "captured-evidence-of-the-original";
        let evidence = |pending: &Pending| {
            let mut original: serde_json::Value =
                serde_json::from_str(&original_for(pending, "build", "agent-codex")).unwrap();
            original["evidence"] = serde_json::json!(CAPTURED);
            original
        };
        for status in [200, 201, 404, 409, 500] {
            for wrapped in [false, true] {
                let view = viewed("agent-codex", |pending| {
                    let original = evidence(pending);
                    let body = if wrapped {
                        serde_json::json!({"request_id": pending.request_id, "receipt": original})
                    } else {
                        original
                    };
                    ((status, body.to_string()), (404, CAPTURED.into()))
                })
                .await;
                let said = format!("{}{:?}", view.text, view.unavailable);
                assert!(!said.contains(CAPTURED), "{status} {wrapped}:\n{said}");
            }
        }
        for status in [201, 403, 500] {
            let view = viewed("agent-codex", |pending| {
                (
                    (200, evidence(pending).to_string()),
                    (status, evidence(pending).to_string()),
                )
            })
            .await;
            assert!(view.unavailable.is_some(), "a run read {status}: {view:?}");
            let said = format!("{}{:?}", view.text, view.unavailable);
            assert!(!said.contains(CAPTURED), "run {status}:\n{said}");
            assert!(
                said.contains(&status.to_string()),
                "the status is named:\n{said}"
            );
        }
    }

    /// An original that records a REFUSAL claimed nothing: the view says
    /// so rather than naming where it was "claimed".
    #[tokio::test]
    async fn the_pending_view_does_not_call_a_refused_original_a_claim() {
        let view = viewed("agent-codex", |pending| {
            let mut refused: serde_json::Value =
                serde_json::from_str(&original_for(pending, "build", "agent-codex")).unwrap();
            refused.as_object_mut().unwrap().remove("claimed_step");
            refused["outcome"] = serde_json::json!("resource-refused");
            (
                (200, refused.to_string()),
                (404, String::from_utf8(NOT_FOUND.to_vec()).unwrap()),
            )
        })
        .await;
        assert!(view.unavailable.is_none(), "{view:?}");
        assert!(
            view.text.contains("resource-refused") && !view.text.contains("claimed at"),
            "{}",
            view.text
        );
    }

    /// A run above the inline bound cites its original by a reference that
    /// carries the original's own digest, as every recent native run does:
    /// that is compared, with no file read. A reference that is another's,
    /// or a parts manifest's, says only identities were.
    #[tokio::test]
    async fn the_pending_view_compares_a_run_citing_its_original_by_reference() {
        let cited = |pending: &Pending, of: &str| {
            let bytes = serde_json::to_vec(&serde_json::json!(of)).unwrap();
            run_for(
                pending,
                serde_json::json!({"$evidence": {
                    "file_id": uuid::Uuid::new_v4(), "mime": "application/json",
                    "sha256": boss_core::evidence::sha256_hex(&bytes),
                    "encoding": "json-v1", "size_bytes": bytes.len(),
                }}),
            )
        };
        let compared = viewed("agent-codex", |pending| {
            let original = original_for(pending, "build", "agent-codex");
            let run = cited(pending, &original);
            ((200, original), (200, run))
        })
        .await;
        assert!(
            compared.text.contains("evidence: linked-run")
                && !compared.text.contains("only identities were compared"),
            "{}",
            compared.text
        );
        let another = viewed("agent-codex", |pending| {
            let run = cited(pending, "another original");
            (
                (200, original_for(pending, "build", "agent-codex")),
                (200, run),
            )
        })
        .await;
        assert!(
            another.text.contains("only identities were compared"),
            "{}",
            another.text
        );
        let broken = viewed("agent-codex", |pending| {
            let run = run_for(
                pending,
                serde_json::json!({"$evidence": {"sha256": "none"}}),
            );
            (
                (200, original_for(pending, "build", "agent-codex")),
                (200, run),
            )
        })
        .await;
        assert!(broken.unavailable.is_some(), "{broken:?}");
    }

    /// The run is the pull's own only when it runs as the actor that
    /// pulled, under the spelling it signed or the id the original records.
    #[tokio::test]
    async fn the_pending_view_refuses_a_run_held_by_another_agent() {
        let held_by = |agent: &'static str| {
            viewed("codex@algedonic.dev", move |pending| {
                let original = original_for(pending, "build", "agent-codex");
                let mut run: serde_json::Value =
                    serde_json::from_str(&run_for(pending, serde_json::json!(original))).unwrap();
                run["metadata"]["agent"] = serde_json::json!(agent);
                ((200, original), (200, run.to_string()))
            })
        };
        for own in ["codex@algedonic.dev", "agent-codex"] {
            let view = held_by(own).await;
            assert!(
                view.text.contains("evidence: linked-run"),
                "{own}: {}",
                view.text
            );
        }
        let other = held_by("claude@algedonic.dev").await;
        assert!(other.unavailable.is_some(), "{other:?}");
    }

    /// A journal that is no pending entry is refused by where it broke,
    /// and nothing it holds is quoted: serde's own text quotes the value
    /// it stopped on, and a journal can hold an original.
    #[test]
    fn the_pending_view_quotes_nothing_from_a_journal_it_cannot_read() {
        const CAPTURED: &str = "captured-evidence-of-the-original";
        let root = boss_testing::scratch_dir("pending-view-unreadable-journal");
        let key = journal_key("http://pending-view.invalid", "agent-codex");
        std::fs::write(root.join(format!("{key}.lock")), "").unwrap();
        std::fs::write(
            root.join(format!("{key}.json")),
            serde_json::json!(CAPTURED).to_string(),
        )
        .unwrap();
        let refused = inspect_journal(&root, "http://pending-view.invalid", "agent-codex")
            .expect_err("a string is no pending entry");
        let said = format!("{refused:#} {refused:?}");
        assert!(
            said.contains("is not a pending entry") && !said.contains(CAPTURED),
            "{said}"
        );
    }

    /// An account that never pulled has no journal directory at all, and
    /// the view makes none.
    #[tokio::test]
    async fn the_pending_view_makes_no_state_directory() {
        let parent = boss_testing::scratch_dir("pending-view-no-state");
        let root = parent.join("boss/station-pull");
        let http = crate::sor_client::machine_client().unwrap();
        let view = view_at(&http, "http://127.0.0.1:1", "agent-codex", &root, || {
            panic!("nothing was read, so no read time is taken")
        })
        .await
        .unwrap();
        assert!(view.text.starts_with("no pending station pull"), "{view:?}");
        assert!(view.unavailable.is_none());
        assert_eq!(
            std::fs::read_dir(&parent).unwrap().count(),
            0,
            "the view created something under {}",
            parent.display()
        );
    }
}
