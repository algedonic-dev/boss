//! The shared station selection transport for both executor pull commands.

use anyhow::{Context, Result, bail};
use boss_jobs::station_claim::SelectionReceipt;

/// The packet door's one 404 body (`boss-jobs` `packet_not_found`).
const NOT_FOUND: &[u8] = b"job not found";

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

impl AnsweredRefusal {
    /// The packet the station chose no longer headed its queue at the claim.
    pub(crate) fn head_moved(&self) -> bool {
        self.status == reqwest::StatusCode::CONFLICT
            && self.original.contains(boss_jobs::station_claim::HEAD_MOVED)
    }
}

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
// No `Debug` outside tests: `Recorded` would print the original.
#[cfg_attr(test, derive(Debug))]
pub(crate) enum ReceiptRead {
    /// The door's own 404, naming this request: nothing committed under it.
    None,
    /// A stored original for this request, station and actor: a claim to
    /// replay.
    /// It is handed back, exactly as the door served it, so a settled
    /// attempt can be judged from it (backlog b1b5c0aa).
    Recorded(SelectionReceipt),
    /// The station's Empty original for this request, asked at this
    /// station by this actor: the pull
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
///
/// `station` is where the request asked. The original is matched whole
/// ([`matches_request`]) BEFORE it is reduced to an outcome, so no arm can
/// drop a field it disagreed on: the Empty arm used to carry no original,
/// and one asked at another station ended this request (review dd77d980 F2
/// of car 2d14cf3a).
pub(crate) async fn receipt_at(
    http: &crate::machine_http::MachineClient,
    base: &str,
    station: &str,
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
    let body = std::str::from_utf8(&bytes).context("selection receipt was not UTF-8")?;
    let read = SelectionReceipt::from_door(request_id, status.as_u16(), body);
    let Some(receipt) = read.map_err(anyhow::Error::msg)? else {
        return Ok(ReceiptRead::None);
    };
    if !matches_request(&receipt, request_id, station, actor, registered) {
        bail!(
            "the stored original belongs to another request, station or actor (request {}, \
             station {}, actor {}), not to {request_id} at {station} as {actor}",
            receipt["request_id"],
            receipt["station"]["name"],
            receipt["actor"],
        );
    }
    if receipt.is_empty_pull() {
        return Ok(ReceiptRead::Empty);
    }
    Ok(ReceiptRead::Recorded(receipt))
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
pub(crate) fn journal_root() -> Result<std::path::PathBuf> {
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
        Self::open_at(&journal_root()?, base, actor)
    }

    fn open_at(root: &std::path::Path, base: &str, actor: &str) -> Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        let key = journal_key(base, actor);
        std::fs::create_dir_all(root).context("creating the station pull journal directory")?;
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(root.join(format!("{key}.lock")))?;
        // Review note 5524ff59 F3: the pending view takes this lock
        // SHARED for its read, so a pull it blocks is told so, not only
        // that another pull may own the request.
        lock.try_lock().map_err(|error| {
            anyhow::anyhow!(
                "another station pull, or a `boss station pending` read, holds {actor}'s pull \
                 journal now ({error}); nothing claimed — pull again when it ends"
            )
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
        self.land(&self.path, &serde_json::to_vec(&pending)?)?;
        self.pending = pending;
        Ok(())
    }

    /// `bytes`, whole and synced, in a file of their own beside the
    /// journal. Nothing reads that name, so a kill here leaves no record
    /// half written under the name a later pull looks for.
    fn stage(&self, bytes: &[u8]) -> Result<std::path::PathBuf> {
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
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(temporary)
    }

    /// Put `bytes` at `path`, beside the journal: a reader finds them
    /// whole or does not find them, whenever this process is killed.
    fn land(&self, path: &std::path::Path, bytes: &[u8]) -> Result<()> {
        std::fs::rename(self.stage(bytes)?, path)?;
        Self::sync_parent(path)
    }

    fn sync_parent(path: &std::path::Path) -> Result<()> {
        let parent = path
            .parent()
            .context("station pull journal has no parent")?;
        std::fs::File::open(parent)?.sync_all()?;
        Ok(())
    }

    /// Keep `bytes` as the evidence `path` names by their digest. The same
    /// bytes kept twice are one file. A CUT-SHORT COPY IS WRITTEN AGAIN
    /// WHOLE (review 4977f03e F4): before 2026-12-17 the file was created
    /// under its final name and then written, so a kill between the two
    /// left only the beginning of these bytes there, and every later pull
    /// was refused over it. One may still stand from an older build. Any
    /// other bytes are refused and left as they are.
    fn keep(&self, path: &std::path::Path, bytes: &[u8], differs: &str) -> Result<()> {
        match std::fs::read(path) {
            Ok(kept) if kept == bytes => {
                std::fs::File::open(path)?.sync_all()?;
                Self::sync_parent(path)
            }
            Ok(kept) if !bytes.starts_with(&kept) => bail!("{differs}; pending request retained"),
            Ok(_) => self.land(path, bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => self.land(path, bytes),
            Err(error) => Err(error.into()),
        }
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
    /// can settle it: a caller's other id never replaces it — the pull
    /// first asks [`Journal::retire_settled_at`], which lets go only of a
    /// request the server shows settled. The nil id names no request at
    /// all.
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
                     {station} (`boss station pending` shows it and what the server holds, and \
                     `--reconcile` retires it once settled)",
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
        self.keep_refusal(refusal.request_id, &refusal.original)?;
        self.save(None)
    }

    fn keep_refusal(&self, request: uuid::Uuid, original: &str) -> Result<()> {
        use sha2::{Digest, Sha256};
        let original = original.as_bytes();
        let digest = hex::encode(Sha256::digest(original));
        let path = self
            .path
            .with_extension(format!("{request}.{digest}.refused.json"));
        self.keep(&path, original, "retained native refusal differs")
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

    /// A SETTLED REQUEST LETS GO OF THE JOURNAL (backlog b1b5c0aa;
    /// review 2c95c371 F3 of car 09a6b7e5). A caller asking under its own
    /// id met a pending request it did not make — a killed robot's, whose
    /// claim has since been handed back — and [`Journal::request_as`]
    /// refused it, so the pool runner resent every tick and started
    /// nothing. Before that refusal the server is READ about the pending
    /// request, never asked again: a claim-next under the old id with no
    /// receipt behind it would make a fresh selection under that id.
    ///
    /// Retired only when the receipt door holds the request's own
    /// original and the attempt is observed ended — the Empty original
    /// of a pull that claimed nothing or a recorded resource refusal, each
    /// with no planned run, or a claimed one the ordinary
    /// lifecycle's reads ([`attempt_ended_at`]) call ended: its planned
    /// run absent, or closed and holding this same original
    /// ([`ComparedRun`]), its selected step no longer held by this
    /// request's claim. A missing run is trusted only because of who could
    /// file it. The run id is minted here when the request opens, never
    /// the caller's and never the server's; no claim-next carries it; and
    /// the run create sends it only from `dispatch_to` under this
    /// journal's lock — which this method holds across the reads and the
    /// retirement, so no live pull can file it in between.
    ///
    /// The door's own "none held" returns `Ok(None)` with the entry
    /// untouched, and the caller's request is refused exactly as before:
    /// an original still in flight can commit after one read (design
    /// 73e6ed27). Anything else that is not a settled attempt keeps the
    /// entry and says why. A retired entry's bytes are kept first, beside
    /// the journal, and their path is the answer.
    pub(crate) async fn retire_settled_at(
        &mut self,
        http: &crate::machine_http::MachineClient,
        registered: Option<&str>,
        wanted: uuid::Uuid,
    ) -> Result<Option<std::path::PathBuf>> {
        self.retire_settled_with_content(http, registered, wanted, None)
            .await
    }

    async fn retire_settled_with_content(
        &mut self,
        http: &crate::machine_http::MachineClient,
        registered: Option<&str>,
        wanted: uuid::Uuid,
        content_base: Option<&str>,
    ) -> Result<Option<std::path::PathBuf>> {
        if self
            .pending
            .as_ref()
            .is_none_or(|pending| pending.request_id == wanted)
        {
            return Ok(None);
        }
        let refusal = format!("is not the caller's request {wanted}, and");
        self.retire_settled(http, registered, &refusal, content_base)
            .await
    }

    /// The one judgement every retirement shares: a caller's other request
    /// above, and the explicit [`reconcile_at`]. `refusal` only words, in
    /// a refusal, what the pending request was kept from.
    async fn retire_settled(
        &mut self,
        http: &crate::machine_http::MachineClient,
        registered: Option<&str>,
        refusal: &str,
        content_base: Option<&str>,
    ) -> Result<Option<std::path::PathBuf>> {
        let Some(pending) = self.pending.clone() else {
            return Ok(None);
        };
        let kept = |why: String| {
            anyhow::anyhow!(
                "pending station pull {} at {} {refusal} {why}; it is kept, and nothing claimed",
                pending.request_id,
                pending.station
            )
        };
        let read = receipt_at(
            http,
            &self.base,
            &pending.station,
            &self.actor,
            registered,
            pending.request_id,
        )
        .await
        .map_err(|door| {
            kept(format!(
                "the receipt door could not say whether it settled: {door:#}"
            ))
        })?;
        let settled = match read {
            ReceiptRead::None => return Ok(None),
            ReceiptRead::Empty if pending.receipt_json.is_some() => {
                return Err(kept(
                    "the server holds an empty original for a request that recorded a claim".into(),
                ));
            }
            ReceiptRead::Empty => {
                planned_run_absent(http, &self.base, &self.actor, &pending)
                    .await
                    .map_err(|error| kept(format!("{error:#}")))?;
                Settled::Unclaimed
            }
            ReceiptRead::Recorded(original) => {
                if pending
                    .receipt_json
                    .as_deref()
                    .is_some_and(|recorded| recorded != original.json())
                {
                    return Err(kept(
                        "the stored original differs from the bytes this journal recorded".into(),
                    ));
                }
                if original.get("outcome").is_some()
                    || original.get("refused_step").is_some()
                    || !original["claimed_step"].is_object()
                {
                    self.keep_settled_refusal(http, &pending, &original)
                        .await
                        .map_err(|error| kept(format!("{error:#}")))?;
                    Settled::Unclaimed
                } else {
                    let end = read_attempt_end(
                        http,
                        &self.base,
                        content_base,
                        &self.actor,
                        &pending,
                        &original,
                    )
                    .await
                    .map_err(|error| {
                        kept(format!(
                            "whether its attempt ended could not be read: {error:#}"
                        ))
                    })?;
                    end.ok_or_else(|| {
                        kept(
                            "its claim or its planned run is still live; their own lifecycle \
                             ends it"
                                .into(),
                        )
                    })?
                }
            }
        };
        let evidence = self.keep_bytes(pending.request_id)?;
        if let Settled::RunClosed(run) = &settled {
            // This retirement skips the ordinary dispatch retry. Recover
            // the same pins from the closed run we found under this lock
            // before clearing the journal (review 4977f03e F5).
            let metadata = run.metadata();
            let run = pending.run_id.to_string();
            let pins = crate::dispatch_brief::reconcile_run_originals(
                http,
                &self.base,
                content_base,
                &self.actor,
                &run,
                metadata,
            )
            .await;
            if pins.starts_with("WARNING") {
                self.land(&pins_missed(&evidence), format!("{pins}\n").as_bytes())?;
            }
            eprintln!("boss station pull: closed planned run {run} ({pins})");
        }
        self.save(None)?;
        Ok(Some(evidence))
    }

    async fn keep_settled_refusal(
        &self,
        http: &crate::machine_http::MachineClient,
        pending: &Pending,
        original: &SelectionReceipt,
    ) -> Result<()> {
        if !is_recorded_resource_refusal(original) {
            bail!("the stored original does not establish a recorded resource refusal");
        }
        planned_run_absent(http, &self.base, &self.actor, pending).await?;
        // The immutable refusal won the request. A later claim on its
        // selected step cannot change that decision (backlog b1b5c0aa).
        self.keep_refusal(pending.request_id, original.json())
    }

    /// Copy the journal file's own bytes, as they stand under the lock,
    /// beside it before the entry is cleared, named for the request and
    /// the bytes' digest. The same bytes kept twice are one file; other
    /// bytes under the same name are refused, and the entry stays.
    fn keep_bytes(&self, request: uuid::Uuid) -> Result<std::path::PathBuf> {
        use sha2::{Digest, Sha256};
        let bytes = std::fs::read(&self.path)
            .with_context(|| format!("reading {} to keep it", self.path.display()))?;
        let digest = hex::encode(Sha256::digest(&bytes));
        let path = self
            .path
            .with_extension(format!("{request}.{digest}.retired.json"));
        self.keep(&path, &bytes, "a kept journal entry differs")?;
        Ok(path)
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
        && is_recorded_resource_refusal(&receipt)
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

/// Both the original conflict response and the receipt door can serve the
/// same refusal. The caller separately checks the request, station and actor.
fn is_recorded_resource_refusal(receipt: &SelectionReceipt) -> bool {
    receipt["version"] == 2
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

/// The planned run as the packet door serves it, or `None` on the door's
/// own 404. Any other answer establishes neither: a bare 404 is another
/// server's, and a wrong target answers instead of erroring.
async fn read_planned_run(
    http: &crate::machine_http::MachineClient,
    base: &str,
    actor: &str,
    pending: &Pending,
) -> Result<Option<serde_json::Value>> {
    let (status, body) = crate::sor_client::api_response_at_signed_with(
        http,
        base,
        reqwest::Method::GET,
        &format!("/api/jobs/{}", pending.run_id),
        None,
        crate::identity::Signature::As(actor.to_owned()),
        &[],
    )
    .await
    .context("reading the planned run during pull reconciliation")?;
    if status == reqwest::StatusCode::NOT_FOUND && body.as_slice() == NOT_FOUND {
        return Ok(None);
    }
    let run = (status == reqwest::StatusCode::OK)
        .then(|| serde_json::from_slice::<serde_json::Value>(&body).ok())
        .flatten()
        .with_context(|| {
            format!("the planned run read did not establish the run or its absence (HTTP {status})")
        })?;
    let run = match run.get("data") {
        Some(data) => data.clone(),
        None => run,
    };
    if run["id"].as_str() != Some(pending.run_id.to_string().as_str()) || run["kind"] != "agent-run"
    {
        bail!("planned run read returned a different record; pending request retained");
    }
    Ok(Some(run))
}

/// A request that claimed nothing filed no run. The receipt read controls
/// for the instance, so a run that exists contradicts the original.
async fn planned_run_absent(
    http: &crate::machine_http::MachineClient,
    base: &str,
    actor: &str,
    pending: &Pending,
) -> Result<()> {
    if read_planned_run(http, base, actor, pending)
        .await?
        .is_some()
    {
        bail!("a planned run exists for a pull its original records as no claim");
    }
    Ok(())
}

/// WHY A PENDING REQUEST MAY BE LET GO, each reason read off the server.
/// A closed planned run can be given only as a [`ComparedRun`], so no path
/// ends a request on a run whose original it did not compare (review
/// 3f21de99 F3 of car 2d14cf3a).
enum Settled {
    /// The original records no claim, and no run was filed for it.
    Unclaimed,
    /// It claimed a step the claim no longer holds, and filed no run.
    NoRun,
    /// Its run is closed and holds the served original.
    RunClosed(ComparedRun),
}

use compared::ComparedRun;
mod compared {
    use super::{Pending, SelectionReceipt};
    use anyhow::{Context, Result, bail};
    use serde_json::Value;

    /// The journal's lock is held for this read, so a store that never
    /// answers must not hold it for ever.
    const ORIGINAL_READ: std::time::Duration =
        std::time::Duration::from_secs(if cfg!(test) { 10 } else { 60 });

    /// A planned run read back whole and found to hold THIS request's
    /// served original. The field is private to this module, so
    /// [`ComparedRun::read`] is the only way to have one.
    pub(super) struct ComparedRun {
        metadata: Value,
    }

    impl ComparedRun {
        /// Design 73e6ed27 Q2 asks for completion "for that same receipt,
        /// run, and source step". The pending view passes over a name the
        /// run does not carry and a reference it does not open; here each
        /// name must be present and equal, and a reference is read through
        /// the verified evidence reader, parts and all, and its bytes
        /// compared with the served ones.
        pub(super) async fn read(
            http: &crate::machine_http::MachineClient,
            base: &str,
            content_base: Option<&str>,
            pending: &Pending,
            original: &SelectionReceipt,
            run: &Value,
        ) -> Result<Self> {
            let metadata = &run["metadata"];
            let next = &metadata["selected_by"]["next"];
            let named = |what: &str, found: &Value, wanted: &[Option<&str>]| {
                if found.is_string() && wanted.contains(&found.as_str()) {
                    return Ok(());
                }
                bail!("the closed planned run does not name this pull's {what}")
            };
            let planned = pending.run_id.to_string();
            let selected = &original["selected"];
            let puller = [Some(pending.actor.as_str()), original["actor"].as_str()];
            let (packet, step) = (selected["job_id"].as_str(), selected["step_id"].as_str());
            named("agent", &metadata["agent"], &puller)?;
            named("source packet", &metadata["packet"], &[packet])?;
            named("claimed step", &metadata["claim_receipt"]["id"], &[step])?;
            named("planned run id", &next["run_id"], &[Some(&planned)])?;
            let cited = &next["receipt_json"];
            let retained = if let Some(text) = cited.as_str() {
                text.to_owned()
            } else if cited.get(boss_core::evidence::EVIDENCE_KEY).is_some() {
                let content = match content_base {
                    Some(content) => content.to_owned(),
                    None => crate::tenant_publish::service_on_door(base, "content")?,
                };
                let file = cited[boss_core::evidence::EVIDENCE_KEY]["file_id"]
                    .as_str()
                    .unwrap_or("(none named)");
                tokio::time::timeout(
                    ORIGINAL_READ,
                    crate::dispatch_brief::read_at(http, &content, &pending.actor, cited),
                )
                .await
                .context("the content service did not answer in time")
                .and_then(|read| read)
                .with_context(|| {
                    format!(
                        "the closed planned run's original, file {file}, could not be read and \
                         verified"
                    )
                })?
            } else {
                bail!("the closed planned run records no native selection original");
            };
            if retained != original.json() {
                bail!("the closed planned run's retained original differs from the served one");
            }
            Ok(Self {
                metadata: metadata.clone(),
            })
        }

        pub(super) fn metadata(&self) -> &Value {
            &self.metadata
        }
    }
}

/// Only fresh server observations can retire a pending transport attempt.
pub(crate) async fn attempt_ended_at(
    http: &crate::machine_http::MachineClient,
    base: &str,
    actor: &str,
    pending: &Pending,
    receipt: &SelectionReceipt,
) -> Result<bool> {
    let end = read_attempt_end(http, base, None, actor, pending, receipt).await?;
    Ok(end.is_some())
}

/// How a claimed attempt ended, or `None` while its run or its claim is
/// live. A closed run is compared last, with the snapshot this judged, so
/// the content service is asked only about an attempt that has ended.
async fn read_attempt_end(
    http: &crate::machine_http::MachineClient,
    base: &str,
    content_base: Option<&str>,
    actor: &str,
    pending: &Pending,
    receipt: &SelectionReceipt,
) -> Result<Option<Settled>> {
    let run = read_planned_run(http, base, actor, pending).await?;
    if run.as_ref().is_some_and(|run| run["status"] != "closed") {
        return Ok(None);
    }
    let packet = receipt["selected"]["job_id"]
        .as_str()
        .context("original has no selected packet")?;
    let step_id = receipt["selected"]["step_id"]
        .as_str()
        .context("original has no selected step")?;
    let source = crate::sor_client::api_at_signed(
        http,
        base,
        reqwest::Method::GET,
        &format!("/api/jobs/{packet}"),
        None,
        crate::identity::Signature::As(actor.to_owned()),
    )
    .await?
    .context("source read answered no record")?;
    if crate::envelope::job_id(&source) != Some(packet) {
        bail!("source read returned another packet; pending request retained");
    }
    let step = crate::envelope::steps(&source)
        .into_iter()
        .find(|step| step["id"] == step_id)
        .context("selected source step is unavailable; pending request retained")?;
    let over = match step["status"].as_str() {
        Some("ready" | "completed" | "skipped") => true,
        Some("active") => taken_by_another(pending, receipt, step)?,
        _ => false,
    };
    if !over {
        return Ok(None);
    }
    let Some(run) = run else {
        // The door answers one 404 for no run and for one outside this
        // actor's read scope. The id reaches the server only when the run
        // is filed, so a source step carrying it, as its tie or in a
        // release's record, says there is one this actor could not read.
        if step["metadata"]
            .to_string()
            .contains(&pending.run_id.to_string())
        {
            bail!(
                "the source step names the planned run {}, which the run read answered as absent",
                pending.run_id
            );
        }
        return Ok(Some(Settled::NoRun));
    };
    ComparedRun::read(http, base, content_base, pending, receipt, &run)
        .await
        .map(|run| Some(Settled::RunClosed(run)))
}

/// An active step can be held by another request or a named claim
/// (review 4977f03e F1). The journal has no full run search, so an absent
/// current stamp alone does not show who took the step.
fn taken_by_another(
    pending: &Pending,
    original: &SelectionReceipt,
    step: &serde_json::Value,
) -> Result<bool> {
    use boss_jobs::agent_runs::claim_request::{
        ClaimRequestMatch, ClaimRequestReadError, another_named_claim, judge_claim_request,
    };
    let claimed = &original["claimed_step"];
    match judge_claim_request(pending.request_id, claimed, step) {
        Ok(ClaimRequestMatch::ThisRequest | ClaimRequestMatch::OriginalUnstamped) => Ok(false),
        Ok(ClaimRequestMatch::AnotherRequest) => Ok(true),
        Ok(ClaimRequestMatch::Unstamped) => Ok(another_named_claim(pending.run_id, claimed, step)),
        Err(ClaimRequestReadError::MissingMetadata) => {
            bail!("selected source step serves no metadata; pending request retained")
        }
        Err(ClaimRequestReadError::InvalidRequest) => {
            bail!("selected source step names an invalid claim request; request retained")
        }
    }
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
// is a read at one moment. [`reconcile_at`] is the other half.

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
         nothing was claimed, filed, released or written: the entry stays pending until \
         the ordinary lifecycle ends it, or `boss station pending --reconcile` retires it once \
         the server shows it settled (design 73e6ed27)\n",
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

// ---- THE EXPLICIT RECONCILIATION (backlog b1b5c0aa, design 73e6ed27) ----

/// The receipt door's "none held", which is a read at one moment.
const UNHELD: &str =
    "the server holds no receipt for it, and an original still in flight could commit";

/// What the pending view's evidence leaves unknown, unread or partial, in
/// words, when that alone keeps the marker. EVERY VARIANT AND EVERY FIELD
/// IS NAMED HERE, with no `..` and no wildcard, so one added to the view
/// does not compile until its author says whether it keeps the marker: car
/// 2d14cf3a came back three times for a shape nobody had asked about.
/// `None` clears nothing by itself. The entry goes only on a [`Settled`],
/// which reads and compares again what the view did not.
fn unestablished(evidence: &Evidence) -> Option<String> {
    let names = |original: &OriginalView| {
        let OriginalView {
            // Digests and names the served original in the view's text.
            sha256: _,
            // Compared with the signer and its registered id by `receipt_at`.
            actor: _,
            packet,
            step,
        } = original;
        match (packet, step) {
            (None, _) => Some("the stored original names no selected packet".to_owned()),
            (_, None) => Some("the stored original names no selected step".to_owned()),
            (Some(_), Some(_)) => None,
        }
    };
    match evidence {
        Evidence::Stored { original, standing } => match standing {
            // It selected nothing, so it names no packet or step.
            Standing::Empty => None,
            Standing::Claimed(Some(_)) => names(original),
            Standing::Claimed(None) => names(original)
                .or_else(|| Some("the stored original names no claim station".to_owned())),
            // Its whole shape is judged by `is_recorded_resource_refusal`.
            Standing::Unclaimed(outcome) if outcome == "resource-refused" => names(original),
            Standing::Unclaimed(outcome) => names(original).or_else(|| {
                Some(format!(
                    "the stored original's outcome {outcome} is not one that ends a request"
                ))
            }),
        },
        Evidence::Linked {
            original,
            run_status,
            // Never trusted, true or false: a closed run's original is read
            // and compared by `ComparedRun::read`, or the entry stays.
            original_compared: _,
        } => names(original).or_else(|| {
            (run_status != "closed").then(|| {
                format!("its planned run is {run_status}, not closed, so it reads as still live")
            })
        }),
        Evidence::NoReceiptObserved => Some(UNHELD.to_owned()),
        Evidence::Unavailable(why) => Some(format!(
            "the server's evidence is unavailable or contradictory ({why})"
        )),
    }
}

/// RECONCILING IS AN ACT OF ITS OWN (design 73e6ed27: "Permit only an
/// explicit operation on the currently locked pending tuple", with "no
/// path to candidate selection, claim-next, run creation, release"). Under
/// the journal's lock it reads the evidence twice over: the pending view's
/// own judgement ([`inspect_at`]), so what `boss station pending` calls
/// contradictory is never retired beside it, then the ordinary lifecycle's
/// ([`Journal::retire_settled`]), which also reads the original a closed
/// run retains and compares it with the served one. An entry both show
/// settled is kept beside the journal and cleared; anything else leaves it
/// as it stood and says why. Only GETs reach the jobs API and no request
/// opens, so the pull that was blocked is a separate command; a closed
/// run's retained originals are pinned first, as the ordinary retry pins
/// them. (Until review dd77d980 F1 of car 2d14cf3a, a pull naming another
/// station did both at once.)
pub(crate) async fn reconcile_at(
    http: &crate::machine_http::MachineClient,
    base: &str,
    actor: &str,
    root: &std::path::Path,
) -> Result<String> {
    reconcile_with_content(http, base, actor, root, None).await
}

async fn reconcile_with_content(
    http: &crate::machine_http::MachineClient,
    base: &str,
    actor: &str,
    root: &std::path::Path,
    content_base: Option<&str>,
) -> Result<String> {
    let mut journal = Journal::open_at(root, base, actor)?;
    let Some(pending) = journal.pending.clone() else {
        return Ok(format!(
            "no pending station pull for {actor} on {base}; nothing read from the server\n"
        ));
    };
    let (request, station) = (pending.request_id, &pending.station);
    let kept = |why: String| {
        anyhow::anyhow!(
            "pending station pull {request} at {station} is not reconciled: {why}; it is kept, \
             and nothing claimed"
        )
    };
    let evidence = inspect_at(http, base, &pending).await;
    unestablished(&evidence).map_or(Ok(()), |why| Err(kept(why)))?;
    let agents = crate::dispatch_launch::agents_at(http, base, actor)
        .await
        .map_err(|error| {
            kept(format!(
                "the agents registry, which says whose original it is, could not be read: \
                 {error:#}"
            ))
        })?;
    let registered = crate::dispatch::resolve_agent(&agents, actor);
    let evidence = journal
        .retire_settled(
            http,
            registered.as_deref(),
            "is not reconciled:",
            content_base,
        )
        .await?
        .ok_or_else(|| kept(UNHELD.into()))?;
    Ok(format!(
        "reconciled station pull {request} at {station}: the server shows it settled, so the \
         journal let it go; its entry is kept at {}\n\
         nothing was claimed or pulled: a pull is a separate command\n",
        evidence.display()
    ))
}

/// `boss station pending --reconcile`: [`reconcile_at`] for the actor a
/// pull signs as, on the instance a pull reads. Exits nonzero, keeping the
/// entry, on anything short of a settled one.
pub(crate) async fn reconcile_pending() -> Result<()> {
    let base = crate::sor_client::resolve_jobs_base(None)?;
    let actor = crate::identity::sign(&reqwest::Method::POST, "/api/jobs")?;
    let http = crate::sor_client::machine_client()?;
    print!(
        "{}",
        reconcile_at(&http, &base, &actor, &journal_root()?).await?
    );
    Ok(())
}

/// Where a retirement records the originals it could not pin: beside the
/// retired entry's archive, under that archive's own name.
fn pins_missed(archive: &std::path::Path) -> std::path::PathBuf {
    let mut name = archive.as_os_str().to_owned();
    name.push(".pins-missed.txt");
    name.into()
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
        let read = receipt_at(&http, &base, "company", "agent-codex", None, request_id()).await;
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
            let read = receipt_at(&http, &base, "company", "agent-codex", None, request_id()).await;
            assert!(served.await.unwrap().is_some());
            assert!(
                read.is_err(),
                "{status} {body:?} must keep the request: {read:?}"
            );
        }
        let (base, served) = crate::sor_client::stub::one_response("200 OK", ORIGINAL).await;
        let read = receipt_at(&http, &base, "company", "agent-codex", None, request_id()).await;
        assert!(served.await.unwrap().is_some());
        assert!(matches!(read, Ok(ReceiptRead::Recorded(_))), "{read:?}");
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
        let read = receipt_at(
            &http,
            &base,
            "algedonic",
            alias,
            Some("agent-claude"),
            request_id(),
        )
        .await;
        assert!(served.await.unwrap().is_some());
        assert!(matches!(read, Ok(ReceiptRead::Recorded(_))), "{read:?}");
        let (base, served) = crate::sor_client::stub::one_response("200 OK", ALIAS_ORIGINAL).await;
        let read = receipt_at(&http, &base, "algedonic", alias, None, request_id()).await;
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
        let read = receipt_at(&http, &base, "build", "agent-codex", None, request_id()).await;
        assert!(served.await.unwrap().is_some());
        assert!(matches!(read, Ok(ReceiptRead::Empty)), "{read:?}");
        let (base, served) =
            crate::sor_client::stub::one_response("200 OK", empty("agent-other")).await;
        let read = receipt_at(&http, &base, "build", "agent-codex", None, request_id()).await;
        assert!(served.await.unwrap().is_some());
        assert!(read.is_err(), "another actor's Empty original: {read:?}");
        // Review dd77d980 F2: nor one asked at another station, whichever
        // outcome it is reduced to.
        for original in [empty("agent-codex"), ORIGINAL] {
            let (base, served) = crate::sor_client::stub::one_response("200 OK", original).await;
            let read = receipt_at(&http, &base, "scoping", "agent-codex", None, request_id()).await;
            assert!(served.await.unwrap().is_some());
            let said = format!("{:#}", read.unwrap_err());
            assert!(
                said.contains("another request, station or actor") && said.contains("scoping"),
                "{said}"
            );
        }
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
            "metadata": {"agent": pending.actor,
                         "packet": "packet-1", "claim_receipt": {"id": "step-1"},
                         "selected_by": {"next": {"run_id": pending.run_id,
                                                  "receipt_json": original}}},
        })
        .to_string()
    }

    /// [`run_for`], closed: a finished run still naming its original.
    fn closed_run(pending: &Pending, original: serde_json::Value) -> serde_json::Value {
        let mut run: serde_json::Value = serde_json::from_str(&run_for(pending, original)).unwrap();
        run["status"] = serde_json::json!("closed");
        run
    }

    /// [`closed_run`], holding `brief` among its originals.
    fn closed_run_with_brief(pending: &Pending, brief: &serde_json::Value) -> serde_json::Value {
        let original = original_for(pending, "build", "agent-codex");
        let mut run = closed_run(pending, serde_json::json!(original));
        run["metadata"]["brief"] = brief.clone();
        run
    }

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
        view_from_listener(listener, actor, answers).await
    }

    fn fixture_journal_root() -> std::path::PathBuf {
        // The OS can reuse a loopback port for a different fixture. Its
        // previous journal's key can then match even after its server exits.
        boss_testing::scratch_dir("boss-station-pull-fixture")
    }

    async fn view_from_listener(
        listener: tokio::net::TcpListener,
        actor: &str,
        answers: impl Fn(&Pending) -> Answers,
    ) -> PendingView {
        let base = format!("http://{}", listener.local_addr().unwrap());
        let root = fixture_journal_root();
        let mut journal = Journal::open_at(&root, &base, actor).unwrap();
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

    #[tokio::test]
    async fn the_pending_view_fixture_has_its_own_journal_directory() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let actor = "agent-codex";
        let key = journal_key(&base, actor);
        let earlier_root = fixture_journal_root();
        // Gate 43776814 saw a retirement archive left by a different
        // fixture that used this same actor and loopback address.
        let mut earlier = Journal::open_at(&earlier_root, &base, actor).unwrap();
        let request = earlier.request("build").unwrap().request_id;
        let archive = earlier.keep_bytes(request).unwrap();
        earlier.handed().unwrap();
        drop(earlier);
        assert!(archive.is_file());
        let before = files_of(&earlier_root, &key);

        view_from_listener(listener, actor, |pending| {
            (
                (404, none_held(pending)),
                (404, String::from_utf8(NOT_FOUND.to_vec()).unwrap()),
            )
        })
        .await;

        assert_eq!(files_of(&earlier_root, &key), before);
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

    // ---- A SETTLED REQUEST LETS GO (backlog b1b5c0aa, review 2c95c371 F3) ----

    #[tokio::test]
    async fn retiring_a_settled_pull_pins_its_closed_runs_originals() {
        use serde_json::{Value, json};

        for status in ["open", "closed"] {
            let content = crate::attach::tests::store().await;
            let http = crate::sor_client::machine_client().unwrap();
            let packet = uuid::Uuid::new_v4().to_string();
            let brief = crate::dispatch_brief::retain_text_at(
                &http,
                &content,
                "agent-codex",
                &packet,
                "brief",
            )
            .await
            .unwrap();
            let file_id = brief["file_id"].as_str().unwrap().to_owned();
            let (retired, _, pending, _, journal) =
                settling_with_content(true, Some(&content), move |pending, method, path| {
                    if method == "GET" && path == format!("/api/jobs/{}", pending.run_id) {
                        let mut run = closed_run_with_brief(pending, &brief);
                        run["status"] = json!(status);
                        return Some((200, run.to_string()));
                    }
                    handed_back(pending, method, path)
                })
                .await;
            let rows: Vec<Value> = http
                .get(format!(
                    "{content}/api/files?target_kind=job&target_id={packet}"
                ))
                .header("x-boss-user", crate::identity::header("agent-codex"))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            let original = rows.iter().find(|row| row["id"] == file_id).unwrap();
            if status == "closed" {
                assert!(retired.unwrap().is_some());
                assert!(journal.pending_station().is_none());
                assert_eq!(original["pin"]["packet"], json!(pending.run_id));
                assert_eq!(original["pin"]["key"], "brief");
            } else {
                assert!(retired.is_err());
                assert_eq!(journal.pending_station(), Some("build"));
                assert!(original["pin"].is_null());
            }
        }
    }

    /// Every request a stub was sent, as `METHOD path`.
    type Seen = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

    #[tokio::test]
    async fn a_pin_policy_refusal_keeps_the_settled_pulls_archive() {
        use serde_json::json;

        let file = uuid::Uuid::new_v4();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let content = format!("http://{}", listener.local_addr().unwrap());
        let pin_calls = serve_on(listener, move |method, path| {
            if method == "POST" && path == format!("/api/files/{file}/pin") {
                (403, "test policy denied this pin".into())
            } else {
                (418, format!("unexpected {method} {path}"))
            }
        });
        let (retired, reads, _, before, journal) =
            settling_with_content(true, Some(&content), move |pending, method, path| {
                if method == "GET" && path == format!("/api/jobs/{}", pending.run_id) {
                    let brief = json!({
                        "kind": "attachment", "file_id": file, "sha256": sha("brief"),
                        "size_bytes": 5, "encoding": "utf-8"
                    });
                    return Some((200, closed_run_with_brief(pending, &brief).to_string()));
                }
                handed_back(pending, method, path)
            })
            .await;
        let archive = retired.unwrap().expect("the settled request retires");
        // What was left unpinned is on file beside the entry it was for,
        // not only on a terminal (review a166660f F1).
        let missed = std::fs::read_to_string(pins_missed(&archive)).unwrap();
        assert!(missed.contains(&file.to_string()), "{missed}");
        assert!(missed.contains("test policy denied this pin"), "{missed}");
        assert_eq!(std::fs::read(archive).unwrap(), before);
        assert!(journal.pending_station().is_none());
        assert!(reads.iter().all(|call| call.starts_with("GET ")));
        assert_eq!(
            *pin_calls.lock().unwrap(),
            [format!("POST /api/files/{file}/pin")]
        );
    }

    /// A jobs API on `listener` answering `route(method, path)`, logging
    /// every request it is sent.
    fn serve_on(
        listener: tokio::net::TcpListener,
        route: impl Fn(&str, &str) -> (u16, String) + Clone + Send + Sync + 'static,
    ) -> Seen {
        let seen = Seen::default();
        let log = seen.clone();
        let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
            let line = format!("{} {}", request.method(), request.uri().path());
            let (status, body) = route(request.method().as_str(), request.uri().path());
            log.lock().unwrap().push(line);
            async move { (axum::http::StatusCode::from_u16(status).unwrap(), body) }
        });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        seen
    }

    /// The source packet the original selected, its step at `status`.
    fn source_at(status: &str) -> String {
        serde_json::json!({"id": "packet-1", "kind": "backlog-item",
                           "steps": [{"id": "step-1", "status": status}]})
        .to_string()
    }

    /// The journal's files beside its own two, under one actor's key.
    fn kept_beside(journal: &Journal) -> Vec<String> {
        let key = journal_key(&journal.base, &journal.actor);
        files_of(journal.path.parent().unwrap(), &key)
            .into_keys()
            .filter(|name| *name != format!("{key}.json") && *name != format!("{key}.lock"))
            .collect()
    }

    /// One pending pull at `build` for `agent-codex`, the doors answering
    /// `answers` of it, and a caller's other request id: what the
    /// retirement did, what was sent, the journal's bytes before, and the
    /// journal still held.
    type Settlement = (
        Result<Option<std::path::PathBuf>>,
        Vec<String>,
        Pending,
        Vec<u8>,
        Journal,
    );

    async fn settling(
        recorded: bool,
        answers: impl Fn(&Pending, &str, &str) -> Option<(u16, String)> + Send + Sync + 'static,
    ) -> Settlement {
        settling_with_content(recorded, None, answers).await
    }

    async fn settling_with_content(
        recorded: bool,
        content_base: Option<&str>,
        answers: impl Fn(&Pending, &str, &str) -> Option<(u16, String)> + Send + Sync + 'static,
    ) -> Settlement {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        settling_from_listener(listener, recorded, content_base, answers).await
    }

    async fn settling_from_listener(
        listener: tokio::net::TcpListener,
        recorded: bool,
        content_base: Option<&str>,
        answers: impl Fn(&Pending, &str, &str) -> Option<(u16, String)> + Send + Sync + 'static,
    ) -> Settlement {
        let base = format!("http://{}", listener.local_addr().unwrap());
        let root = fixture_journal_root();
        let mut journal = Journal::open_at(&root, &base, "agent-codex").unwrap();
        let pending = journal.request("build").unwrap();
        if recorded {
            journal
                .remember(&original_for(&pending, "build", "agent-codex"))
                .unwrap();
        }
        let before = std::fs::read(&journal.path).unwrap();
        let answers = std::sync::Arc::new(answers);
        let (route_pending, route_base) = (pending.clone(), base.clone());
        let seen = serve_on(listener, move |method, path| {
            // THE LOCK IS HELD WHILE THE SERVER IS READ: no second pull
            // can open this journal, so none can create the planned run
            // between the read that found it absent and the retirement.
            if path == format!("/api/jobs/{}", route_pending.run_id)
                && Journal::open_at(&root, &route_base, "agent-codex").is_ok()
            {
                return (
                    500,
                    "the planned run was read with the journal's lock free".into(),
                );
            }
            answers(&route_pending, method, path)
                .unwrap_or_else(|| (418, format!("unstubbed {method} {path}")))
        });
        let http = crate::sor_client::machine_client().unwrap();
        let retired = journal
            .retire_settled_with_content(&http, None, uuid::Uuid::new_v4(), content_base)
            .await;
        let sent = seen.lock().unwrap().clone();
        (retired, sent, pending, before, journal)
    }

    /// The doors of a pull whose claim was handed back: its original
    /// stored, its planned run never filed, its step ready again.
    fn handed_back(pending: &Pending, method: &str, path: &str) -> Option<(u16, String)> {
        (method == "GET").then_some(())?;
        if path == format!("/api/stations/claims/{}", pending.request_id) {
            return Some((200, original_for(pending, "build", "agent-codex")));
        }
        if path == format!("/api/jobs/{}", pending.run_id) {
            return Some((404, String::from_utf8(NOT_FOUND.to_vec()).unwrap()));
        }
        (path == "/api/jobs/packet-1").then(|| (200, source_at("ready")))
    }

    /// The request another pull holds the step under, and the run tied to
    /// it.
    const OTHER_REQUEST: &str = "5f0c8f0e-9a53-4f0a-8f5e-0d1c7f5f9a11";
    const OTHER_RUN: &str = "c2b7d0de-3a0b-4c86-9d1e-7a52c1b0e922";

    /// The source packet, its step active for `holder` with `metadata`.
    fn held_by(holder: &str, metadata: serde_json::Value) -> String {
        serde_json::json!({"id": "packet-1", "kind": "backlog-item",
                           "steps": [{"id": "step-1", "status": "active",
                                      "assignee_id": holder, "metadata": metadata}]})
        .to_string()
    }

    /// The doors of a claim the server stamped with its request (design
    /// 928cb553 D1), its planned run never filed, its packet now `source`.
    fn stamped(
        pending: &Pending,
        method: &str,
        path: &str,
        source: String,
    ) -> Option<(u16, String)> {
        if path == format!("/api/stations/claims/{}", pending.request_id) {
            let mut original: serde_json::Value =
                serde_json::from_str(&original_for(pending, "build", "agent-codex")).unwrap();
            original["claimed_step"]["metadata"] =
                serde_json::json!({"claim_request": pending.request_id});
            return Some((200, original.to_string()));
        }
        (path == "/api/jobs/packet-1")
            .then_some((200, source))
            .or_else(|| handed_back(pending, method, path))
    }

    fn recorded_refusal(pending: &Pending) -> serde_json::Value {
        use serde_json::{Value, json};
        let mut original: Value =
            serde_json::from_str(&original_for(pending, "build", "agent-codex")).unwrap();
        let mut step = original
            .as_object_mut()
            .unwrap()
            .remove("claimed_step")
            .unwrap();
        step["status"] = json!("ready");
        step.as_object_mut().unwrap().remove("assignee_id");
        original["refused_step"] = step;
        original["outcome"] = json!("resource-refused");
        original["refusal"] = json!({"pool": "builder", "reason": "slot-kept"});
        original["owner_consumption"] = json!({"version": 1});
        original["owner_consumption_hash"] = json!(boss_core::evidence::sha256_hex(
            &boss_core::job::canonical_json_bytes(&original["owner_consumption"])
        ));
        original
    }

    #[tokio::test]
    async fn a_recorded_refusal_retires_after_the_lost_reply_even_if_the_step_is_active() {
        let (retired, sent, pending, before, journal) = settling(false, |pending, method, path| {
            if path == format!("/api/stations/claims/{}", pending.request_id) {
                return Some((200, recorded_refusal(pending).to_string()));
            }
            if path == "/api/jobs/packet-1" {
                return Some((
                    200,
                    held_by(
                        "agent-other",
                        serde_json::json!({"claim_request": OTHER_REQUEST}),
                    ),
                ));
            }
            handed_back(pending, method, path)
        })
        .await;
        let kept = retired.unwrap().expect("the recorded refusal retires");
        assert_eq!(std::fs::read(kept).unwrap(), before);
        assert!(journal.pending_station().is_none());
        let original = recorded_refusal(&pending).to_string();
        let digest = sha(&original);
        let refusal = journal
            .path
            .with_extension(format!("{}.{digest}.refused.json", pending.request_id));
        assert_eq!(std::fs::read(refusal).unwrap(), original.as_bytes());
        assert_eq!(
            sent,
            [
                format!("GET /api/stations/claims/{}", pending.request_id),
                format!("GET /api/jobs/{}", pending.run_id)
            ]
        );
    }

    #[tokio::test]
    async fn a_recorded_refusal_needs_unambiguous_no_claim_evidence() {
        use serde_json::json;

        for case in [
            "legacy",
            "wrong step",
            "missing refusal",
            "with claim",
            "unread run",
            "bare run 404",
            "open run",
            "closed run",
            "different local bytes",
        ] {
            let (retired, sent, _, before, journal) =
                settling(case == "different local bytes", move |pending, method, path| {
                    if path == format!("/api/stations/claims/{}", pending.request_id) {
                        let mut original = recorded_refusal(pending);
                        match case {
                            "legacy" => original["version"] = json!(1),
                            "wrong step" => original["refused_step"]["id"] = json!("different"),
                            "missing refusal" => original["refusal"] = json!(null),
                            "with claim" => original["claimed_step"] = json!(null),
                            _ => {}
                        }
                        return Some((200, original.to_string()));
                    }
                    if path == format!("/api/jobs/{}", pending.run_id) {
                        match case {
                            "unread run" => return Some((503, "unavailable".into())),
                            "bare run 404" => return Some((404, String::new())),
                            "open run" | "closed run" => {
                                let status = if case == "open run" { "open" } else { "closed" };
                                return Some((
                                    200,
                                    json!({"id": pending.run_id, "kind": "agent-run", "status": status})
                                        .to_string(),
                                ));
                            }
                            _ => {}
                        }
                    }
                    handed_back(pending, method, path)
                })
                .await;
            assert!(retired.is_err(), "{case}");
            assert!(sent.iter().all(|line| line.starts_with("GET ")), "{case}");
            assert_eq!(std::fs::read(&journal.path).unwrap(), before, "{case}");
            assert!(kept_beside(&journal).is_empty(), "{case}");
        }
    }

    /// A CLAIM HANDED BACK AND TAKEN BY SOMEONE ELSE IS SETTLED FOR THIS
    /// REQUEST (review 4977f03e F1). The step is active again, but for
    /// another claim, and the pull used to call it still live, so the pool
    /// runner, which reads the same record as given back, was refused every
    /// tick until the other attempt ended. The other claim is a pull under
    /// its own request, or one made by name, which carries no request and
    /// is told by its holder or by the run tied to it.
    #[tokio::test]
    async fn a_returned_claim_someone_else_has_taken_lets_go() {
        type Held = fn() -> String;
        let cases: [(&str, Held); 4] = [
            ("another seat's pull", || {
                held_by(
                    "agent-claude-b",
                    serde_json::json!({"claim_request": OTHER_REQUEST}),
                )
            }),
            ("this seat's later pull", || {
                held_by(
                    "agent-codex",
                    serde_json::json!({"claim_request": OTHER_REQUEST}),
                )
            }),
            ("another seat's claim by name", || {
                held_by("agent-claude-b", serde_json::json!({}))
            }),
            ("this seat's claim by name, its run tied", || {
                held_by("agent-codex", serde_json::json!({"agent_run": OTHER_RUN}))
            }),
        ];
        for (case, source) in cases {
            let (retired, sent, _, before, journal) =
                settling(false, move |pending, method, path| {
                    stamped(pending, method, path, source())
                })
                .await;
            let kept = retired
                .unwrap_or_else(|error| panic!("{case}: {error:#}"))
                .unwrap_or_else(|| panic!("{case}: the request is retired"));
            assert_eq!(std::fs::read(kept).unwrap(), before, "{case}");
            assert!(journal.pending_station().is_none(), "{case}");
            assert!(
                sent.iter().all(|line| line.starts_with("GET ")),
                "{case}: the other claim is only read: {sent:?}"
            );
        }
    }

    /// The caller's own request, sent again, is a replay and not another
    /// request (review 4977f03e F3): the pool runner sends a claim still
    /// held under its saved id, so nothing is read or judged about it.
    #[tokio::test]
    async fn the_callers_own_pending_request_is_not_judged() {
        let base = format!("http://journal-own-{}.invalid", uuid::Uuid::new_v4());
        let mut journal = Journal::open(&base, "agent-codex").unwrap();
        let pending = journal.request("build").unwrap();
        let http = crate::sor_client::machine_client().unwrap();
        let retired = journal
            .retire_settled_at(&http, None, pending.request_id)
            .await;
        assert!(
            matches!(retired, Ok(None)),
            "no door is asked, so an address that answers nothing is no error: {retired:?}"
        );
        let replayed = journal
            .request_as("build", Some(pending.request_id))
            .unwrap();
        assert_eq!(replayed.run_id, pending.run_id, "the same request goes on");
        journal.handed().unwrap();
    }

    /// The doors of a request the station recorded as an empty pull.
    fn recorded_empty(pending: &Pending, _: &str, path: &str) -> Option<(u16, String)> {
        empty_asked_at("build", pending, path)
    }

    /// The same door, its Empty original asked at `station`.
    fn empty_asked_at(station: &str, pending: &Pending, path: &str) -> Option<(u16, String)> {
        (path == format!("/api/stations/claims/{}", pending.request_id)).then(|| {
            let original = serde_json::json!({
                "version": 2, "event_id": "0b9d2a61-6f0e-4c39-9d8e-2a52a0c2d0b1",
                "request_id": pending.request_id, "actor": "agent-codex",
                "station": {"name": station}, "outcome": "empty",
                "check_at": "2026-12-14T02:00:00Z",
            });
            (200, original.to_string())
        })
    }

    /// An empty original for a request that recorded a claim contradicts
    /// it, and a contradiction is kept to be read (review 4977f03e F3).
    #[tokio::test]
    async fn an_empty_original_against_a_recorded_claim_is_kept() {
        let (retired, _, _, before, mut journal) = settling(true, recorded_empty).await;
        let said = format!("{:#}", retired.unwrap_err());
        assert!(
            said.contains("empty original for a request that recorded a claim"),
            "{said}"
        );
        assert_eq!(std::fs::read(&journal.path).unwrap(), before);
        assert!(kept_beside(&journal).is_empty());
        journal.handed().unwrap();
    }

    /// Where a journal's present bytes are kept when its request settles.
    fn evidence_of(journal: &Journal, request: uuid::Uuid) -> std::path::PathBuf {
        let digest = boss_core::evidence::sha256_hex(&std::fs::read(&journal.path).unwrap());
        journal
            .path
            .with_extension(format!("{request}.{digest}.retired.json"))
    }

    /// A journal at `build` whose server says its request settled.
    async fn settled_at_the_server() -> (crate::machine_http::MachineClient, Journal, Pending) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let mut journal = Journal::open_at(&fixture_journal_root(), &base, "agent-codex").unwrap();
        let pending = journal.request("build").unwrap();
        let of = pending.clone();
        serve_on(listener, move |method, path| {
            handed_back(&of, method, path)
                .unwrap_or_else(|| (418, format!("unstubbed {method} {path}")))
        });
        (
            crate::sor_client::machine_client().unwrap(),
            journal,
            pending,
        )
    }

    /// A SHORT EVIDENCE FILE DOES NOT BLOCK EVERY LATER PULL (review
    /// 4977f03e F4). The evidence was created under its final name and
    /// then written, so a kill between the two left it empty or cut short,
    /// and each later pull read that as other evidence and was refused
    /// until a person removed the file. A cut-short copy holds nothing the
    /// whole bytes lack, so it is written again whole.
    #[tokio::test]
    async fn an_evidence_file_cut_short_by_a_kill_is_written_whole() {
        for kept_bytes in [0, 10] {
            let (http, mut journal, pending) = settled_at_the_server().await;
            let before = std::fs::read(&journal.path).unwrap();
            let evidence = evidence_of(&journal, pending.request_id);
            std::fs::write(&evidence, &before[..kept_bytes]).unwrap();
            let retired = journal
                .retire_settled_at(&http, None, uuid::Uuid::new_v4())
                .await;
            assert_eq!(
                retired.unwrap_or_else(|error| panic!("{kept_bytes} bytes: {error:#}")),
                Some(evidence.clone())
            );
            assert_eq!(std::fs::read(&evidence).unwrap(), before);
            assert!(journal.pending_station().is_none());
        }
    }

    /// A kill after the evidence and before the clear leaves the same
    /// bytes, which the next pull finds and keeps; OTHER bytes under that
    /// name are not this entry's and are never written over (review
    /// 4977f03e F3).
    #[tokio::test]
    async fn kept_evidence_is_reused_when_the_same_and_refused_when_it_differs() {
        let (http, mut journal, pending) = settled_at_the_server().await;
        let before = std::fs::read(&journal.path).unwrap();
        let evidence = evidence_of(&journal, pending.request_id);
        std::fs::write(&evidence, "other evidence").unwrap();
        let refused = journal
            .retire_settled_at(&http, None, uuid::Uuid::new_v4())
            .await;
        let said = format!("{:#}", refused.unwrap_err());
        assert!(said.contains("differs"), "{said}");
        assert_eq!(std::fs::read(&evidence).unwrap(), b"other evidence");
        assert_eq!(std::fs::read(&journal.path).unwrap(), before);

        std::fs::write(&evidence, &before).unwrap();
        let retired = journal
            .retire_settled_at(&http, None, uuid::Uuid::new_v4())
            .await;
        assert_eq!(retired.unwrap(), Some(evidence.clone()));
        assert_eq!(std::fs::read(&evidence).unwrap(), before);
    }

    /// A kill while the evidence is being written leaves nothing under the
    /// name a later pull looks for (review 4977f03e F4): the bytes go to a
    /// file of their own first, and the next pull goes on past it.
    #[tokio::test]
    async fn a_kill_while_evidence_is_written_leaves_no_short_file() {
        let (http, mut journal, pending) = settled_at_the_server().await;
        let before = std::fs::read(&journal.path).unwrap();
        let evidence = evidence_of(&journal, pending.request_id);
        let staged = journal.stage(&before).unwrap();
        assert!(staged != evidence && !evidence.exists(), "killed here");
        assert_eq!(
            staged.parent(),
            evidence.parent(),
            "one directory, so the rename is one act"
        );
        let retired = journal
            .retire_settled_at(&http, None, uuid::Uuid::new_v4())
            .await;
        assert_eq!(retired.unwrap(), Some(evidence.clone()));
        assert_eq!(std::fs::read(&evidence).unwrap(), before);
    }

    /// The refusal record is kept the same way, with the same repair.
    #[test]
    fn a_refusal_record_cut_short_by_a_kill_is_written_whole() {
        let base = format!("http://journal-refused-{}.invalid", uuid::Uuid::new_v4());
        let mut journal = Journal::open(&base, "agent-codex").unwrap();
        let refusal = RecordedRefusal {
            original: r#"{"outcome":"resource-refused"}"#.into(),
            request_id: journal.request("build").unwrap().request_id,
        };
        let digest = boss_core::evidence::sha256_hex(refusal.original.as_bytes());
        let record = journal
            .path
            .with_extension(format!("{}.{digest}.refused.json", refusal.request_id));
        std::fs::write(&record, "other evidence").unwrap();
        let said = format!("{:#}", journal.refused(&refusal).unwrap_err());
        assert!(said.contains("differs"), "{said}");
        assert_eq!(journal.pending_station(), Some("build"));

        std::fs::write(&record, "").unwrap();
        journal.refused(&refusal).unwrap();
        assert_eq!(std::fs::read(&record).unwrap(), refusal.original.as_bytes());
        assert!(journal.pending_station().is_none());
    }

    /// A SETTLED REQUEST LETS GO OF THE JOURNAL, AND ITS BYTES ARE KEPT
    /// (backlog b1b5c0aa; review 2c95c371 F3 of car 09a6b7e5). A killed
    /// robot's claim settles as returned; the pool runner asks again under
    /// a fresh request id, and the journal used to refuse it for ever
    /// because the old request was pending. The receipt door holds the old
    /// request's original, the ordinary lifecycle's reads say the attempt
    /// ended, so the entry is retired and the caller's request goes on.
    /// Only GETs are sent: the old id is never replayed through
    /// claim-next, which on a request with no receipt would select afresh.
    #[tokio::test]
    async fn a_settled_request_lets_go_of_the_journal_and_keeps_its_bytes() {
        for recorded in [false, true] {
            let (retired, sent, pending, before, mut journal) =
                settling(recorded, handed_back).await;
            let kept = retired.unwrap().expect("a settled request is retired");
            assert_eq!(
                std::fs::read(&kept).unwrap(),
                before,
                "the journal's own bytes are kept as evidence (recorded {recorded})"
            );
            assert!(
                kept.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .contains(&pending.request_id.to_string()),
                "the evidence names the request it retired: {}",
                kept.display()
            );
            assert!(journal.pending_station().is_none(), "the entry is retired");
            assert_eq!(
                sent,
                vec![
                    format!("GET /api/stations/claims/{}", pending.request_id),
                    format!("GET /api/jobs/{}", pending.run_id),
                    "GET /api/jobs/packet-1".to_string(),
                ],
                "the retirement only reads, and never replays the old id"
            );
            let wanted = uuid::Uuid::new_v4();
            assert_eq!(
                journal
                    .request_as("build", Some(wanted))
                    .unwrap()
                    .request_id,
                wanted,
                "the caller's request goes on"
            );
            journal.handed().unwrap();
        }
    }

    /// A closed planned run is the run's own lifecycle ended: retired too.
    #[tokio::test]
    async fn a_settled_request_whose_planned_run_closed_lets_go() {
        let (retired, _, _, _, journal) = settling(true, |pending, method, path| {
            if path == format!("/api/jobs/{}", pending.run_id) {
                let original = original_for(pending, "build", "agent-codex");
                let run = closed_run(pending, serde_json::json!(original));
                return Some((200, run.to_string()));
            }
            (path == "/api/jobs/packet-1")
                .then(|| (200, source_at("completed")))
                .or_else(|| handed_back(pending, method, path))
        })
        .await;
        assert!(retired.unwrap().is_some());
        assert!(journal.pending_station().is_none());
    }

    /// The station recorded the old request as an empty pull: nothing was
    /// claimed, and the request ended as a 204 would have ended it.
    #[tokio::test]
    async fn a_request_the_station_recorded_empty_lets_go() {
        let (retired, sent, pending, before, journal) = settling(false, empty_without_a_run).await;
        let kept = retired
            .unwrap()
            .expect("an empty original ends its request");
        assert_eq!(std::fs::read(kept).unwrap(), before);
        assert!(journal.pending_station().is_none());
        assert_eq!(
            sent,
            vec![
                format!("GET /api/stations/claims/{}", pending.request_id),
                format!("GET /api/jobs/{}", pending.run_id),
            ]
        );
    }

    /// NO RECEIPT IS STILL A REFUSAL, EXACTLY AS BEFORE. The door's own
    /// 404 says nothing committed under the old request at the moment of
    /// the read, and an original still in flight can commit after it
    /// (design 73e6ed27): the entry stays, its bytes untouched, nothing is
    /// kept beside it, and the caller's other id is refused in the words
    /// it always was.
    #[tokio::test]
    async fn a_request_the_server_holds_no_receipt_for_is_still_refused() {
        let (retired, sent, pending, before, mut journal) = settling(false, |pending, _, path| {
            (path == format!("/api/stations/claims/{}", pending.request_id))
                .then(|| (404, none_held(pending)))
        })
        .await;
        assert!(matches!(retired, Ok(None)), "{retired:?}");
        assert_eq!(
            sent,
            vec![format!("GET /api/stations/claims/{}", pending.request_id)],
            "one read of the receipt door, and nothing else"
        );
        assert_eq!(std::fs::read(&journal.path).unwrap(), before);
        assert!(kept_beside(&journal).is_empty());
        let wanted = uuid::Uuid::new_v4();
        let refused = format!(
            "{:#}",
            journal.request_as("build", Some(wanted)).unwrap_err()
        );
        assert!(
            refused.contains(&format!(
                "pending station pull {} at build is not the caller's request {wanted}",
                pending.request_id
            )),
            "{refused}"
        );
        journal.handed().unwrap();
    }

    /// Anything short of a settled attempt keeps the entry, its bytes and
    /// nothing beside it, and says why: a claim still held, a planned run
    /// still open, a door that cannot be read in its own words, an original
    /// from another station, or one differing from the bytes recorded.
    #[tokio::test]
    async fn a_request_not_shown_settled_is_kept() {
        type Doors = fn(&Pending, &str, &str) -> Option<(u16, String)>;
        let cases: [(&str, bool, Doors, &str); 15] = [
            (
                "its claim is still held",
                false,
                |pending, method, path| {
                    (path == "/api/jobs/packet-1")
                        .then(|| (200, source_at("active")))
                        .or_else(|| handed_back(pending, method, path))
                },
                "still live",
            ),
            (
                "its planned run is open",
                true,
                |pending, method, path| {
                    (path == format!("/api/jobs/{}", pending.run_id))
                        .then(|| (200, run_for(pending, serde_json::json!(null))))
                        .or_else(|| handed_back(pending, method, path))
                },
                "still live",
            ),
            (
                "the door answers a bare 404",
                false,
                |pending, method, path| {
                    (path.starts_with("/api/stations/claims/"))
                        .then(|| (404, String::new()))
                        .or_else(|| handed_back(pending, method, path))
                },
                "could not say",
            ),
            (
                "the original was asked at another station",
                false,
                |pending, method, path| {
                    (path.starts_with("/api/stations/claims/"))
                        .then(|| (200, original_for(pending, "engineering", "agent-codex")))
                        .or_else(|| handed_back(pending, method, path))
                },
                "another request, station or actor",
            ),
            // Review dd77d980 F2: an Empty original was reduced to its
            // outcome before its station was compared.
            (
                "the empty original was asked at another station",
                false,
                |pending, _, path| empty_asked_at("engineering", pending, path),
                "another request, station or actor",
            ),
            (
                "the original differs from the bytes recorded",
                true,
                |pending, method, path| {
                    (path.starts_with("/api/stations/claims/"))
                        .then(|| {
                            let mut original: serde_json::Value = serde_json::from_str(
                                &original_for(pending, "build", "agent-codex"),
                            )
                            .unwrap();
                            original["check_at"] = serde_json::json!("2026-12-16T00:00:00Z");
                            (200, original.to_string())
                        })
                        .or_else(|| handed_back(pending, method, path))
                },
                "differs from the bytes",
            ),
            // A read that failed is not an ended attempt (review 4977f03e
            // F2): each of the two reads, and an answer without the step.
            (
                "the planned run could not be read",
                false,
                |pending, method, path| {
                    (path == format!("/api/jobs/{}", pending.run_id))
                        .then(|| (500, "storage error".into()))
                        .or_else(|| handed_back(pending, method, path))
                },
                "could not be read",
            ),
            (
                "the source packet could not be read",
                false,
                |pending, method, path| {
                    (path == "/api/jobs/packet-1")
                        .then(|| (500, "storage error".into()))
                        .or_else(|| handed_back(pending, method, path))
                },
                "could not be read",
            ),
            (
                "the source packet serves no such step",
                false,
                |pending, method, path| {
                    let other = serde_json::json!({"id": "packet-1", "kind": "backlog-item",
                                                   "steps": [{"id": "step-2", "status": "ready"}]});
                    (path == "/api/jobs/packet-1")
                        .then(|| (200, other.to_string()))
                        .or_else(|| handed_back(pending, method, path))
                },
                "could not be read",
            ),
            // Who holds the step is judged only on what the two records
            // say outright (F1): the same request, an original that never
            // named one, a step that names nobody else, and a claim
            // request that is none all keep the entry.
            (
                "the step is still held under this request",
                false,
                |pending, method, path| {
                    let own = serde_json::json!({"claim_request": pending.request_id,
                                                 "agent_run": OTHER_RUN});
                    stamped(pending, method, path, held_by("agent-claude-b", own))
                },
                "still live",
            ),
            (
                "the original was never stamped with its request",
                false,
                |pending, method, path| {
                    let other = serde_json::json!({"claim_request": OTHER_REQUEST});
                    (path == "/api/jobs/packet-1")
                        .then(|| (200, held_by("agent-claude-b", other)))
                        .or_else(|| handed_back(pending, method, path))
                },
                "still live",
            ),
            (
                "the step names no request and nobody but this pull's holder and runs",
                false,
                |pending, method, path| {
                    let own = serde_json::json!({"agent_run": pending.run_id});
                    stamped(pending, method, path, held_by("agent-codex", own))
                },
                "still live",
            ),
            (
                "the step names no request and the same holder with an unreadable run edge",
                false,
                |pending, method, path| {
                    let unread = serde_json::json!({"agent_run": "not a run id"});
                    stamped(pending, method, path, held_by("agent-codex", unread))
                },
                "still live",
            ),
            (
                "the step names a claim request that is none",
                false,
                |pending, method, path| {
                    let nil = serde_json::json!({"claim_request": uuid::Uuid::nil(),
                                                 "agent_run": OTHER_RUN});
                    stamped(pending, method, path, held_by("agent-claude-b", nil))
                },
                "could not be read",
            ),
            (
                "the step is served without its metadata",
                false,
                |pending, method, path| {
                    stamped(
                        pending,
                        method,
                        path,
                        held_by("agent-claude-b", serde_json::json!(null)),
                    )
                },
                "could not be read",
            ),
        ];
        for (case, recorded, doors, says) in cases {
            let (retired, sent, pending, before, mut journal) = settling(recorded, doors).await;
            let said = format!("{:#}", retired.unwrap_err());
            assert!(
                said.contains(says)
                    && said.contains(&pending.request_id.to_string())
                    && said.contains("nothing claimed"),
                "{case}: {said}"
            );
            assert!(
                sent.iter().all(|line| line.starts_with("GET ")),
                "{case}: {sent:?}"
            );
            assert_eq!(
                std::fs::read(&journal.path).unwrap(),
                before,
                "{case}: the entry is kept as it was"
            );
            assert_eq!(journal.pending_station(), Some("build"), "{case}");
            assert!(
                kept_beside(&journal).is_empty(),
                "{case}: nothing is retired, so nothing is kept beside it"
            );
            journal.handed().unwrap();
        }
    }

    #[tokio::test]
    async fn a_settlement_fixture_ignores_a_previous_journal_at_the_same_address() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let actor = "agent-codex";
        // Simulate a previous listener that left its recorded claim under
        // this address, as in gate e09b127f. No OS port reuse is needed.
        let mut earlier = Journal::open(&base, actor).unwrap();
        let earlier_pending = earlier.request("build").unwrap();
        earlier
            .remember(&original_for(&earlier_pending, "build", actor))
            .unwrap();
        let earlier_path = earlier.path.clone();
        let earlier_bytes = std::fs::read(&earlier_path).unwrap();
        drop(earlier);

        let (retired, sent, pending, before, journal) =
            settling_from_listener(listener, false, None, |pending, method, path| {
                let nil = serde_json::json!({"claim_request": uuid::Uuid::nil(),
                                             "agent_run": OTHER_RUN});
                stamped(pending, method, path, held_by("agent-claude-b", nil))
            })
            .await;
        let fixture_bytes = std::fs::read(&journal.path).unwrap();
        let kept = kept_beside(&journal);
        drop(journal);
        let bytes_after = std::fs::read(&earlier_path).unwrap();
        Journal::open(&base, actor).unwrap().handed().unwrap();

        let said = format!("{:#}", retired.unwrap_err());
        assert!(said.contains("could not be read"), "{said}");
        assert!(said.contains(&pending.request_id.to_string()), "{said}");
        assert!(said.contains("nothing claimed"), "{said}");
        assert_ne!(pending.request_id, earlier_pending.request_id);
        assert_eq!(fixture_bytes, before);
        assert!(kept.is_empty(), "{kept:?}");
        assert_eq!(bytes_after, earlier_bytes);
        assert_eq!(
            sent,
            [
                format!("GET /api/stations/claims/{}", pending.request_id),
                format!("GET /api/jobs/{}", pending.run_id),
                "GET /api/jobs/packet-1".into(),
            ]
        );
    }

    /// THE PLANNED RUN ID IS MINTED HERE, AND ONLY HERE. The design says
    /// a missing run and a ready step are not enough on their own: a run
    /// still to be created could appear after the read. The retirement
    /// leans on this: the run id is minted by the journal when the request
    /// opens — never the caller's id, never an answer from the server —
    /// and is sent to the server by nothing but the run create
    /// (`dispatch_to`, under this journal's lock) and the run read. No
    /// claim-next carries it, so only the lock's holder can file the run,
    /// and the lock is held across the retirement (asserted inside
    /// [`settling`] at the moment the run is read).
    #[tokio::test]
    async fn the_planned_run_id_is_minted_by_the_journal_alone() {
        let (base, served) = crate::sor_client::stub::one_response("204 No Content", "").await;
        let wanted = uuid::Uuid::new_v4();
        let root = fixture_journal_root();
        let mut journal = Journal::open_at(&root, &base, "agent-codex").unwrap();
        let pending = journal.request_as("build", Some(wanted)).unwrap();
        assert!(
            pending.run_id != wanted
                && pending.run_id != pending.request_id
                && pending.run_id.get_version() == Some(uuid::Version::Random),
            "the run id is the journal's own fresh mint: {pending:?}"
        );
        assert_eq!(
            journal.request_as("build", Some(wanted)).unwrap().run_id,
            pending.run_id,
            "and the request's replay keeps it"
        );
        assert!(
            Journal::open_at(&root, &base, "agent-codex").is_err(),
            "while one journal is open, no second pull can hold it"
        );
        let http = crate::sor_client::machine_client().unwrap();
        let answer = claim_next_at(
            &http,
            &base,
            "build",
            "agent-codex",
            None,
            pending.request_id,
        )
        .await;
        assert!(matches!(answer, Ok(None)), "{answer:?}");
        let sent = served.await.unwrap().unwrap();
        assert!(
            sent.contains(&pending.request_id.to_string())
                && !sent.contains(&pending.run_id.to_string()),
            "claim-next carries the request id and never the planned run's: {sent}"
        );
        journal.handed().unwrap();
    }

    /// Review note 5524ff59 F3: a pull refused by the lock a pending view
    /// holds was told another station pull may own the request. The view
    /// takes the lock shared for a moment; the refusal names both holders.
    #[test]
    fn a_pull_refused_by_the_pending_views_lock_is_told_so() {
        let base = format!("http://journal-shared-{}.invalid", uuid::Uuid::new_v4());
        drop(Journal::open(&base, "agent-codex").unwrap());
        let lock = std::fs::File::open(
            journal_root()
                .unwrap()
                .join(format!("{}.lock", journal_key(&base, "agent-codex"))),
        )
        .unwrap();
        lock.try_lock_shared().unwrap();
        let refused = Journal::open(&base, "agent-codex").map(|_| ());
        let _ = lock.unlock();
        let said = format!("{:#}", refused.unwrap_err());
        assert!(
            said.contains("boss station pending") && said.contains("nothing claimed"),
            "{said}"
        );
    }
    /// One pull pending at `build` on a fresh address, its journal closed.
    struct Opened {
        listener: tokio::net::TcpListener,
        base: String,
        root: std::path::PathBuf,
        pending: Pending,
        before: Vec<u8>,
    }

    async fn opened(recorded: bool) -> Opened {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let root = fixture_journal_root();
        let mut journal = Journal::open_at(&root, &base, "agent-codex").unwrap();
        let pending = journal.request("build").unwrap();
        if recorded {
            journal
                .remember(&original_for(&pending, "build", "agent-codex"))
                .unwrap();
        }
        let before = std::fs::read(&journal.path).unwrap();
        Opened {
            listener,
            base,
            root,
            pending,
            before,
        }
    }

    type Reconciliation = (Result<String>, Vec<String>, Pending, Vec<u8>, Journal);

    /// One pull pending at `build`, `answers` served for it and an agents
    /// registry that ties the signer to nothing else, then reconciled: the
    /// answer, what was sent, the journal's bytes before, and the journal.
    async fn reconciling(
        recorded: bool,
        answers: impl Fn(&Pending, &str, &str) -> Option<(u16, String)> + Send + Sync + 'static,
    ) -> Reconciliation {
        reconciling_opened(opened(recorded).await, None, answers).await
    }

    async fn reconciling_opened(
        of: Opened,
        content_base: Option<&str>,
        answers: impl Fn(&Pending, &str, &str) -> Option<(u16, String)> + Send + Sync + 'static,
    ) -> Reconciliation {
        let Opened {
            listener,
            base,
            root,
            pending,
            before,
        } = of;
        let of = pending.clone();
        let answers = std::sync::Arc::new(answers);
        let (held_root, held_base) = (root.clone(), base.clone());
        let seen = serve_on(listener, move |method, path| {
            // THE TUPLE IS LOCKED FOR EVERY READ IT IS JUDGED ON: no pull
            // can open this journal between a read and the retirement.
            if Journal::open_at(&held_root, &held_base, "agent-codex").is_ok() {
                return (500, "read with the journal's lock free".into());
            }
            answers(&of, method, path).unwrap_or_else(|| match path {
                "/api/agents" => (200, r#"{"total":0,"data":[]}"#.into()),
                _ => (418, format!("unstubbed {method} {path}")),
            })
        });
        let http = crate::sor_client::machine_client().unwrap();
        let answer = reconcile_with_content(&http, &base, "agent-codex", &root, content_base).await;
        let sent = seen.lock().unwrap().clone();
        let journal = Journal::open_at(&root, &base, "agent-codex").unwrap();
        (answer, sent, pending, before, journal)
    }

    /// The doors of a pull recorded empty whose planned run was never
    /// filed.
    fn empty_without_a_run(pending: &Pending, method: &str, path: &str) -> Option<(u16, String)> {
        recorded_empty(pending, method, path).or_else(|| {
            (path == format!("/api/jobs/{}", pending.run_id))
                .then(|| (404, String::from_utf8(NOT_FOUND.to_vec()).unwrap()))
        })
    }

    /// THE EXPLICIT OPERATION RETIRES A SETTLED ENTRY AND CLAIMS NOTHING
    /// (design 73e6ed27; review dd77d980 F1 of car 2d14cf3a). Its bytes
    /// are kept beside the journal, only GETs were sent, and no new
    /// request stands in its place: the next pull is its own command.
    #[tokio::test]
    async fn reconciling_retires_a_settled_pull_and_claims_nothing() {
        type Doors = fn(&Pending, &str, &str) -> Option<(u16, String)>;
        let refused: Doors = |pending, method, path| {
            (path == format!("/api/stations/claims/{}", pending.request_id))
                .then(|| (200, recorded_refusal(pending).to_string()))
                .or_else(|| handed_back(pending, method, path))
        };
        let closed: Doors = |pending, method, path| {
            let original = original_for(pending, "build", "agent-codex");
            (path == format!("/api/jobs/{}", pending.run_id))
                .then(|| {
                    let run = run_for(pending, serde_json::json!(original));
                    (
                        200,
                        run.replace(r#""status":"open""#, r#""status":"closed""#),
                    )
                })
                .or_else(|| handed_back(pending, method, path))
        };
        let cases: [(&str, bool, Doors); 5] = [
            ("a claim whose planned run closed", true, closed),
            ("a claim handed back", false, handed_back),
            ("a recorded claim handed back", true, handed_back),
            ("an empty pull", false, empty_without_a_run),
            ("a recorded resource refusal", false, refused),
        ];
        for (case, recorded, doors) in cases {
            let (answer, sent, pending, before, journal) = reconciling(recorded, doors).await;
            let said = answer.unwrap_or_else(|error| panic!("{case}: {error:#}"));
            let digest = boss_core::evidence::sha256_hex(&before);
            let kept = journal
                .path
                .with_extension(format!("{}.{digest}.retired.json", pending.request_id));
            assert_eq!(std::fs::read(&kept).unwrap(), before, "{case}");
            assert!(
                said.contains(&kept.display().to_string())
                    && said.contains(&pending.request_id.to_string())
                    && said.contains("nothing was claimed or pulled"),
                "{case}: {said}"
            );
            assert!(journal.pending_station().is_none(), "{case}");
            assert_eq!(std::fs::read(&journal.path).unwrap(), b"null", "{case}");
            assert!(
                sent.iter().all(|line| line.starts_with("GET ")),
                "{case}: {sent:?}"
            );
        }
    }

    /// A missing, failed or contradictory read clears no marker, and says
    /// what it was: each keeps the entry's own bytes, with nothing beside
    /// them, and sends only GETs.
    #[tokio::test]
    async fn reconciling_keeps_anything_not_shown_settled() {
        type Doors = fn(&Pending, &str, &str) -> Option<(u16, String)>;
        let cases: [(&str, bool, Doors, &str); 10] = [
            (
                "its closed planned run cites another original",
                false,
                |pending, method, path| {
                    (path == format!("/api/jobs/{}", pending.run_id))
                        .then(|| {
                            let run = run_for(pending, serde_json::json!("another original"));
                            (
                                200,
                                run.replace(r#""status":"open""#, r#""status":"closed""#),
                            )
                        })
                        .or_else(|| handed_back(pending, method, path))
                },
                "selection original differs",
            ),
            (
                "the door holds no receipt",
                false,
                |pending, method, path| {
                    path.starts_with("/api/stations/claims/")
                        .then(|| (404, none_held(pending)))
                        .or_else(|| handed_back(pending, method, path))
                },
                "holds no receipt",
            ),
            (
                "the receipt door fails",
                false,
                |pending, method, path| {
                    path.starts_with("/api/stations/claims/")
                        .then(|| (500, "storage error".into()))
                        .or_else(|| handed_back(pending, method, path))
                },
                "unavailable or contradictory",
            ),
            (
                "the empty original was asked at another station",
                false,
                |pending, method, path| {
                    empty_asked_at("engineering", pending, path)
                        .or_else(|| handed_back(pending, method, path))
                },
                "asked at engineering",
            ),
            (
                "an empty original beside a planned run",
                false,
                |pending, method, path| {
                    recorded_empty(pending, method, path).or_else(|| {
                        (path == format!("/api/jobs/{}", pending.run_id))
                            .then(|| (200, run_for(pending, serde_json::json!(null))))
                    })
                },
                "a planned run exists",
            ),
            (
                "an empty original for a request that recorded a claim",
                true,
                empty_without_a_run,
                "differs from the bytes",
            ),
            (
                "the original was recorded for another actor",
                false,
                |pending, method, path| {
                    path.starts_with("/api/stations/claims/")
                        .then(|| (200, original_for(pending, "build", "agent-other")))
                        .or_else(|| handed_back(pending, method, path))
                },
                "another request, station or actor",
            ),
            (
                "the agents registry cannot be read",
                false,
                |pending, method, path| {
                    (path == "/api/agents")
                        .then(|| (503, "unavailable".into()))
                        .or_else(|| handed_back(pending, method, path))
                },
                "agents registry",
            ),
            (
                "its claim is still held",
                false,
                |pending, method, path| {
                    (path == "/api/jobs/packet-1")
                        .then(|| (200, source_at("active")))
                        .or_else(|| handed_back(pending, method, path))
                },
                "still live",
            ),
            (
                "the source packet fails",
                false,
                |pending, method, path| {
                    (path == "/api/jobs/packet-1")
                        .then(|| (500, "storage error".into()))
                        .or_else(|| handed_back(pending, method, path))
                },
                "could not be read",
            ),
        ];
        for (case, recorded, doors, says) in cases {
            let (answer, sent, pending, before, mut journal) = reconciling(recorded, doors).await;
            let said = format!("{:#}", answer.unwrap_err());
            assert!(
                said.contains(says)
                    && said.contains(&pending.request_id.to_string())
                    && said.contains("not reconciled")
                    && said.contains("it is kept, and nothing claimed"),
                "{case}: {said}"
            );
            assert!(
                sent.iter().all(|line| line.starts_with("GET ")),
                "{case}: {sent:?}"
            );
            assert_eq!(std::fs::read(&journal.path).unwrap(), before, "{case}");
            assert_eq!(journal.pending_station(), Some("build"), "{case}");
            assert!(kept_beside(&journal).is_empty(), "{case}");
            journal.handed().unwrap();
        }
    }

    // ---- ONLY VERIFIED EVIDENCE CLEARS THE MARKER (review 3f21de99 F3) ----

    /// The one file a planned run's reference names in these fixtures.
    const RETAINED: &str = "7d1a5f0c-6a5e-4a57-9a0e-3a9a5f6f2b11";

    /// A reference to [`RETAINED`] whose digest and size are `held`'s.
    fn citing(held: &str) -> serde_json::Value {
        serde_json::json!({"$evidence": {
            "file_id": RETAINED, "mime": "application/json", "encoding": "json-v1",
            "sha256": boss_core::evidence::sha256_hex(held.as_bytes()),
            "size_bytes": held.len(),
        }})
    }

    /// What the server shows of one pending pull: the receipt door's
    /// answer, the planned run's, the source packet's, and the content
    /// service's answer for [`RETAINED`].
    struct Shown {
        receipt: (u16, String),
        run: (u16, String),
        source: (u16, String),
        file: (u16, String),
    }

    /// A claim handed back, its planned run never filed: settled.
    fn shown(pending: &Pending) -> Shown {
        Shown {
            receipt: (200, original_for(pending, "build", "agent-codex")),
            run: (404, "job not found".into()),
            source: (200, source_at("ready")),
            file: (404, "no such file".into()),
        }
    }

    /// The same original with `edit` made to it.
    fn original_with(pending: &Pending, edit: impl Fn(&mut serde_json::Value)) -> Shown {
        let mut original =
            serde_json::from_str(&original_for(pending, "build", "agent-codex")).unwrap();
        edit(&mut original);
        Shown {
            receipt: (200, original.to_string()),
            ..shown(pending)
        }
    }

    /// The planned run closed, citing the served original inline, then
    /// `edit` made to the run.
    fn run_with(pending: &Pending, edit: impl Fn(&mut serde_json::Value)) -> Shown {
        let original = original_for(pending, "build", "agent-codex");
        let mut run = closed_run(pending, serde_json::json!(original));
        edit(&mut run);
        Shown {
            run: (200, run.to_string()),
            source: (200, source_at("completed")),
            ..shown(pending)
        }
    }

    /// The planned run closed, citing [`RETAINED`] as `cited`, and the
    /// content service answering `file` for it.
    fn run_citing(pending: &Pending, cited: &str, file: (u16, String)) -> Shown {
        let reference = citing(cited);
        Shown {
            file,
            ..run_with(pending, |run| {
                run["metadata"]["selected_by"]["next"]["receipt_json"] = reference.clone();
            })
        }
    }

    /// The served original as a `json-v1` object holds it: a JSON string.
    fn as_held(pending: &Pending) -> String {
        serde_json::json!(original_for(pending, "build", "agent-codex")).to_string()
    }

    /// Every shape the pending view can give a pull, each unknown,
    /// unread, uncompared or partial one apart from its established twin.
    const SHAPES: [&str; 13] = [
        "stored, empty",
        "stored, claimed",
        "stored, claimed at a station it does not name",
        "stored, resource refusal",
        "stored, another outcome",
        "stored, no packet named",
        "stored, no step named",
        "linked, closed and compared",
        "linked, closed and not compared",
        "linked, open",
        "linked, status unknown",
        "no receipt observed",
        "unavailable or contradictory",
    ];

    /// No wildcard and no `..`: a variant or a field added to the view
    /// does not compile here until it has a shape, and a shape no case
    /// below shows fails the test.
    fn shape(evidence: &Evidence) -> &'static str {
        let names = |original: &OriginalView| {
            let OriginalView {
                sha256: _,
                actor: _,
                packet,
                step,
            } = original;
            (packet.is_some(), step.is_some())
        };
        match evidence {
            Evidence::Stored { original, standing } => match (standing, names(original)) {
                (Standing::Empty, _) => SHAPES[0],
                (_, (false, _)) => SHAPES[5],
                (_, (_, false)) => SHAPES[6],
                (Standing::Claimed(Some(_)), _) => SHAPES[1],
                (Standing::Claimed(None), _) => SHAPES[2],
                (Standing::Unclaimed(outcome), _) if outcome == "resource-refused" => SHAPES[3],
                (Standing::Unclaimed(_), _) => SHAPES[4],
            },
            Evidence::Linked {
                original: _,
                run_status,
                original_compared,
            } => match (run_status.as_str(), original_compared) {
                ("closed", true) => SHAPES[7],
                ("closed", false) => SHAPES[8],
                ("unknown", _) => SHAPES[10],
                (_, _) => SHAPES[9],
            },
            Evidence::NoReceiptObserved => SHAPES[11],
            Evidence::Unavailable(_) => SHAPES[12],
        }
    }

    /// Whether a path clears the marker, or keeps it saying this.
    #[derive(Clone, Copy, Debug)]
    enum Marker {
        Cleared,
        Kept(&'static str),
    }
    use Marker::{Cleared, Kept};

    /// ONLY WHAT WAS VERIFIED CLEARS THE MARKER, ON BOTH PATHS (review
    /// 3f21de99 F3 of car 2d14cf3a). The view may say "only identities
    /// were compared"; a retirement may not, and it used to accept every
    /// linked run. Each case is judged by the view, reconciled by
    /// [`reconcile_at`]'s path, and met by a caller's other request on the
    /// pull's own station. The two columns differ where the view itself
    /// names something unknown, which only the explicit act refuses.
    #[tokio::test]
    async fn only_verified_evidence_clears_the_marker() {
        use serde_json::json;
        type Doors = fn(&Pending) -> Shown;
        const LIVE: Marker = Kept("still live");
        let cases: Vec<(&str, usize, Doors, Marker, Marker)> = vec![
            // Stored: no planned run was read.
            ("a claim handed back", 1, shown, Cleared, Cleared),
            (
                "a claim still held",
                1,
                |p| Shown {
                    source: (200, source_at("active")),
                    ..shown(p)
                },
                LIVE,
                LIVE,
            ),
            (
                "a planned run 404 that is not the packet door's own",
                1,
                |p| Shown {
                    run: (404, String::new()),
                    ..shown(p)
                },
                Kept("did not establish"),
                Kept("did not establish"),
            ),
            (
                "a planned run read as absent and named by the source step",
                1,
                |p| {
                    let step = json!({"id": "step-1", "status": "ready",
                                      "metadata": {"released_on_run_close": {"from_run": p.run_id}}});
                    let source = json!({"id": "packet-1", "steps": [step]});
                    Shown {
                        source: (200, source.to_string()),
                        ..shown(p)
                    }
                },
                Kept("names the planned run"),
                Kept("names the planned run"),
            ),
            (
                "a claim at a station the original does not name",
                2,
                |p| original_with(p, |o| o["claim_station"] = json!(null)),
                Kept("claim station"),
                Cleared,
            ),
            (
                "no packet named",
                5,
                |p| original_with(p, |o| o["selected"]["job_id"] = json!(null)),
                Kept("names no selected packet"),
                Kept("has no selected packet"),
            ),
            (
                "no step named",
                6,
                |p| original_with(p, |o| o["selected"]["step_id"] = json!(null)),
                Kept("names no selected step"),
                Kept("has no selected step"),
            ),
            (
                "a recorded resource refusal",
                3,
                |p| Shown {
                    receipt: (200, recorded_refusal(p).to_string()),
                    ..shown(p)
                },
                Cleared,
                Cleared,
            ),
            (
                "a resource refusal naming no refusal",
                3,
                |p| {
                    let mut refusal = recorded_refusal(p);
                    refusal["refusal"] = json!(null);
                    Shown {
                        receipt: (200, refusal.to_string()),
                        ..shown(p)
                    }
                },
                Kept("recorded resource refusal"),
                Kept("recorded resource refusal"),
            ),
            (
                "an outcome nobody knows",
                4,
                |p| {
                    original_with(p, |o| {
                        o.as_object_mut().unwrap().remove("claimed_step");
                        o["outcome"] = json!("deferred");
                    })
                },
                Kept("deferred"),
                Kept("recorded resource refusal"),
            ),
            (
                "an empty pull",
                0,
                |p| Shown {
                    receipt: recorded_empty(p, "GET", &claims_path(p)).unwrap(),
                    ..shown(p)
                },
                Cleared,
                Cleared,
            ),
            (
                "an empty pull whose planned run 404 is not the door's own",
                0,
                |p| Shown {
                    receipt: recorded_empty(p, "GET", &claims_path(p)).unwrap(),
                    run: (404, String::new()),
                    ..shown(p)
                },
                Kept("did not establish"),
                Kept("did not establish"),
            ),
            // Linked: the run holds the original inline.
            (
                "a closed run holding the original",
                7,
                |p| run_with(p, |_| {}),
                Cleared,
                Cleared,
            ),
            (
                "a closed run whose source step is held",
                7,
                |p| Shown {
                    source: (200, source_at("active")),
                    ..run_with(p, |_| {})
                },
                LIVE,
                LIVE,
            ),
            (
                "an open run",
                9,
                |p| run_with(p, |r| r["status"] = json!("open")),
                LIVE,
                LIVE,
            ),
            (
                "a run serving no status",
                10,
                |p| run_with(p, |r| r["status"] = json!(null)),
                Kept("unknown"),
                LIVE,
            ),
            (
                "a closed run naming no agent",
                7,
                |p| run_with(p, |r| r["metadata"]["agent"] = json!(null)),
                Kept("agent"),
                Kept("agent"),
            ),
            (
                "a closed run whose selection names no run",
                7,
                |p| {
                    run_with(p, |r| {
                        let next = &mut r["metadata"]["selected_by"]["next"];
                        next.as_object_mut().unwrap().remove("run_id");
                    })
                },
                Kept("planned run id"),
                Kept("planned run id"),
            ),
            (
                "a closed run naming no claimed step",
                7,
                |p| run_with(p, |r| r["metadata"]["claim_receipt"] = json!(null)),
                Kept("claimed step"),
                Kept("claimed step"),
            ),
            // Linked: the run holds a reference to it, matching by digest.
            (
                "a reference to the original, read back",
                7,
                |p| run_citing(p, &as_held(p), (200, as_held(p))),
                Cleared,
                Cleared,
            ),
            (
                "a reference to the original, its file gone",
                7,
                |p| run_citing(p, &as_held(p), (404, String::new())),
                Kept(RETAINED),
                Kept(RETAINED),
            ),
            (
                "a reference to the original, its file unreadable",
                7,
                |p| run_citing(p, &as_held(p), (503, String::new())),
                Kept(RETAINED),
                Kept(RETAINED),
            ),
            (
                "a reference to the original, other bytes served",
                7,
                |p| run_citing(p, &as_held(p), (200, "\"other\"".into())),
                Kept(RETAINED),
                Kept(RETAINED),
            ),
            // Linked: a reference the view leaves uncompared.
            (
                "a reference of another digest, holding the original",
                8,
                |p| {
                    let held = format!("{}\n", as_held(p));
                    run_citing(p, &held, (200, held.clone()))
                },
                Cleared,
                Cleared,
            ),
            (
                "a reference to another original",
                8,
                |p| {
                    run_citing(
                        p,
                        "\"another original\"",
                        (200, "\"another original\"".into()),
                    )
                },
                Kept("differs from the served one"),
                Kept("differs from the served one"),
            ),
            (
                "a reference not compared, its file gone",
                8,
                |p| run_citing(p, "\"another original\"", (410, String::new())),
                Kept(RETAINED),
                Kept(RETAINED),
            ),
            (
                "a reference not compared, its file unreadable",
                8,
                |p| run_citing(p, "\"another original\"", (500, String::new())),
                Kept(RETAINED),
                Kept(RETAINED),
            ),
            (
                "a reference not compared, the served original standing in its file",
                8,
                |p| run_citing(p, "\"another original\"", (200, as_held(p))),
                Kept(RETAINED),
                Kept(RETAINED),
            ),
            (
                "a reference to a parts manifest that is none",
                8,
                |p| {
                    run_citing(
                        p,
                        "{\"format\":\"other\"}",
                        (200, "{\"format\":\"other\"}".into()),
                    )
                },
                Kept("manifest"),
                Kept("manifest"),
            ),
            (
                "a reference whose encoding is not the original's",
                7,
                |p| {
                    let mut cited = citing(&as_held(p));
                    cited["$evidence"]["encoding"] = json!("bytes");
                    Shown {
                        file: (200, as_held(p)),
                        ..run_with(p, |r| {
                            r["metadata"]["selected_by"]["next"]["receipt_json"] = cited.clone();
                        })
                    }
                },
                Kept(RETAINED),
                Kept(RETAINED),
            ),
            // Nothing held, and everything the view cannot read as one.
            (
                "no receipt observed",
                11,
                |p| Shown {
                    receipt: (404, none_held(p)),
                    ..shown(p)
                },
                Kept("holds no receipt"),
                Kept(""),
            ),
            (
                "the receipt door unreadable",
                12,
                |p| Shown {
                    receipt: (503, String::new()),
                    ..shown(p)
                },
                Kept("unavailable or contradictory"),
                Kept("could not say"),
            ),
            (
                "the planned run unreadable",
                12,
                |p| Shown {
                    run: (503, String::new()),
                    ..shown(p)
                },
                Kept("unavailable or contradictory"),
                Kept("did not establish"),
            ),
            (
                "the planned run not JSON",
                12,
                |p| Shown {
                    run: (200, "<html>".into()),
                    ..shown(p)
                },
                Kept("not JSON"),
                Kept("did not establish"),
            ),
            (
                "another record at the planned run's id",
                12,
                |p| run_with(p, |r| r["kind"] = json!("gate-run")),
                Kept("another record"),
                Kept("different record"),
            ),
            (
                "a closed run of another agent",
                12,
                |p| run_with(p, |r| r["metadata"]["agent"] = json!("agent-other")),
                Kept("runs as agent-other"),
                Kept("agent"),
            ),
            (
                "a closed run of another packet",
                12,
                |p| run_with(p, |r| r["metadata"]["packet"] = json!("packet-2")),
                Kept("source packet"),
                Kept("source packet"),
            ),
            (
                "a closed run of another step",
                12,
                |p| {
                    run_with(p, |r| {
                        r["metadata"]["claim_receipt"]["id"] = json!("step-2")
                    })
                },
                Kept("another step"),
                Kept("claimed step"),
            ),
            (
                "a closed run selected for another run",
                12,
                |p| {
                    run_with(p, |r| {
                        r["metadata"]["selected_by"]["next"]["run_id"] = json!(OTHER_RUN);
                    })
                },
                Kept("another planned run"),
                Kept("planned run id"),
            ),
            (
                "a closed run holding another original",
                12,
                |p| {
                    run_with(p, |r| {
                        r["metadata"]["selected_by"]["next"]["receipt_json"] = json!("another");
                    })
                },
                Kept("differs"),
                Kept("differs from the served one"),
            ),
            (
                "a closed run holding no original",
                12,
                |p| {
                    run_with(p, |r| {
                        r["metadata"]["selected_by"]["next"]["receipt_json"] = json!(null);
                    })
                },
                Kept("no native selection original"),
                Kept("no native selection original"),
            ),
            (
                "a closed run whose reference is malformed",
                12,
                |p| {
                    run_with(p, |r| {
                        r["metadata"]["selected_by"]["next"]["receipt_json"] =
                            json!({"$evidence": {"sha256": "none"}});
                    })
                },
                Kept("malformed"),
                Kept("not an evidence reference"),
            ),
        ];
        let mut met = std::collections::BTreeSet::new();
        let mut wrong = Vec::new();
        for (case, of, doors, explicit, own_station) in cases {
            for (path, wants) in [("explicit", explicit), ("own station", own_station)] {
                let case = format!("{case}, {path}");
                let of_case = opened(false).await;
                let served = doors(&of_case.pending);
                let seen = judge(
                    &of_case.pending,
                    (served.receipt.0, served.receipt.1.as_bytes()),
                    (served.run.0, served.run.1.as_bytes()),
                );
                assert_eq!(shape(&seen), SHAPES[of], "{case}: {seen:?}");
                met.insert(shape(&seen));
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let content = format!("http://{}", listener.local_addr().unwrap());
                let file = served.file.clone();
                serve_on(listener, move |method, path| {
                    if method == "GET" && path == format!("/api/files/{RETAINED}") {
                        return file.clone();
                    }
                    (503, "no pin door here".into())
                });
                let answers = move |pending: &Pending, method: &str, path: &str| {
                    (method == "GET").then_some(())?;
                    if path == claims_path(pending) {
                        Some(served.receipt.clone())
                    } else if path == format!("/api/jobs/{}", pending.run_id) {
                        Some(served.run.clone())
                    } else {
                        (path == "/api/jobs/packet-1").then(|| served.source.clone())
                    }
                };
                let (said, sent, before, journal) = if path == "explicit" {
                    let (answer, sent, _, before, journal) =
                        reconciling_opened(of_case, Some(&content), answers).await;
                    (answer, sent, before, journal)
                } else {
                    let (answer, sent, before, journal) =
                        retiring_opened(of_case, &content, answers).await;
                    // "None held" is no error there: the pull is refused next.
                    let answer = answer.and_then(|kept| {
                        kept.map(|kept| kept.display().to_string())
                            .context("the caller's request is refused")
                    });
                    (answer, sent, before, journal)
                };
                assert!(
                    sent.iter().all(|line| line.starts_with("GET ")),
                    "{case}: {sent:?}"
                );
                let cleared = journal.pending_station().is_none();
                let as_it_was = std::fs::read(&journal.path).unwrap() == before
                    && kept_beside(&journal).is_empty();
                let said = said.map_err(|error| format!("{error:#}"));
                let right = match (wants, &said) {
                    (Cleared, Ok(_)) => cleared,
                    (Kept(why), Err(said)) => !cleared && as_it_was && said.contains(why),
                    _ => false,
                };
                if !right {
                    wrong.push(format!(
                        "{case}: wanted {wants:?}, cleared {cleared}: {said:?}"
                    ));
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        assert_eq!(
            met,
            std::collections::BTreeSet::from(SHAPES),
            "every shape the view gives has a case"
        );
    }

    fn claims_path(pending: &Pending) -> String {
        format!("/api/stations/claims/{}", pending.request_id)
    }

    /// The same doors met by a caller's other request at its own station.
    async fn retiring_opened(
        of: Opened,
        content: &str,
        answers: impl Fn(&Pending, &str, &str) -> Option<(u16, String)> + Clone + Send + Sync + 'static,
    ) -> (
        Result<Option<std::path::PathBuf>>,
        Vec<String>,
        Vec<u8>,
        Journal,
    ) {
        let pending = of.pending.clone();
        let seen = serve_on(of.listener, move |method, path| {
            answers(&pending, method, path)
                .unwrap_or_else(|| (418, format!("unstubbed {method} {path}")))
        });
        let mut journal = Journal::open_at(&of.root, &of.base, "agent-codex").unwrap();
        let http = crate::sor_client::machine_client().unwrap();
        let retired = journal
            .retire_settled_with_content(&http, None, uuid::Uuid::new_v4(), Some(content))
            .await;
        let sent = seen.lock().unwrap().clone();
        (retired, sent, of.before, journal)
    }

    /// A content service that accepts and never answers holds neither the
    /// command nor the journal's lock for ever, and clears nothing.
    #[tokio::test]
    async fn an_original_whose_read_never_answers_keeps_the_marker() {
        let hung = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let content = format!("http://{}", hung.local_addr().unwrap());
        let of = opened(false).await;
        let bound = std::time::Duration::from_secs(60);
        let reconciled = reconciling_opened(of, Some(&content), |pending, method, path| {
            if path == format!("/api/jobs/{}", pending.run_id) {
                let run = run_citing(pending, &as_held(pending), (200, String::new()));
                return Some(run.run);
            }
            handed_back(pending, method, path)
        });
        let (answer, _, _, before, journal) = tokio::time::timeout(bound, reconciled)
            .await
            .expect("the read is bounded");
        let said = format!("{:#}", answer.unwrap_err());
        assert!(said.contains("did not answer in time"), "{said}");
        assert_eq!(std::fs::read(&journal.path).unwrap(), before);
        drop(hung);
    }

    /// AN ORIGINAL TOO LARGE FOR ONE FILE IS READ BACK WHOLE (review
    /// 3f21de99 F3). Its run cites a parts manifest, which the view leaves
    /// uncompared; the reconciliation reads every part through the
    /// verified reader and clears on the complete bytes. One part of
    /// another original, and the marker stays.
    #[tokio::test]
    async fn a_run_citing_its_original_in_parts_is_compared_whole() {
        use serde_json::json;
        for same in [true, false] {
            let of = opened(false).await;
            let pending = of.pending.clone();
            let padded = |fill: &str| {
                let mut original: serde_json::Value =
                    serde_json::from_str(&original_for(&pending, "build", "agent-codex")).unwrap();
                original["observed"] = json!(fill.repeat(crate::attach::largest_file() as usize));
                original.to_string()
            };
            let served = padded("a");
            let retained = if same { served.clone() } else { padded("b") };
            let http = crate::sor_client::machine_client().unwrap();
            let content = crate::attach::tests::store().await;
            let run = crate::dispatch_brief::retain_at(
                &http,
                &content,
                "agent-codex",
                &uuid::Uuid::new_v4().to_string(),
                closed_run(&pending, json!(retained)),
            )
            .await
            .unwrap();
            let seen = judge(
                &pending,
                (200, served.as_bytes()),
                (200, run.to_string().as_bytes()),
            );
            assert_eq!(shape(&seen), "linked, closed and not compared", "{seen:?}");
            let (answer, _, _, before, journal) =
                reconciling_opened(of, Some(&content), move |pending, method, path| {
                    if path == claims_path(pending) {
                        return Some((200, served.clone()));
                    }
                    if path == format!("/api/jobs/{}", pending.run_id) {
                        return Some((200, run.to_string()));
                    }
                    handed_back(pending, method, path)
                })
                .await;
            if same {
                answer.unwrap();
                assert!(journal.pending_station().is_none());
            } else {
                let said = format!("{:#}", answer.unwrap_err());
                assert!(said.contains("differs from the served one"), "{said}");
                assert_eq!(std::fs::read(&journal.path).unwrap(), before);
            }
        }
    }
}
