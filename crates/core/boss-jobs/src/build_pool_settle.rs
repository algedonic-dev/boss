//! The station's answer for the runner's outstanding pull, read off
//! served doors (item 2ae53ee2; design ecc45bb1, its Q2 narrowed by
//! design fb2ae493). The runner ([`crate::build_pool_runner`]) landed
//! with a [`Settle`] seam only a test double filled, so a switched-on
//! runner could never have ended a reservation. This fills it, over
//! bodies the caller fetches and this module judges:
//!
//! - the receipt: `GET /api/stations/claims/{request}`. An Empty, a
//!   refused or an absent original is judged on that answer alone;
//! - the packet: `GET /api/jobs/{job}`, its claimed step's `agent_run`
//!   edge;
//! - the run: `GET /api/jobs/{run}`, which must cite this very original
//!   (`selected_by.next.receipt_json`), hold the claim of the same job and
//!   step (`claim_receipt`), and run as the receipt's actor;
//! - the file the run cites, `GET /api/files/{id}` on the content
//!   service, only when its citation is no whole copy of the receipt:
//!   above one stored file dispatch keeps it as a parts manifest
//!   ([`crate::selection_parts`], review 16acab45 F1);
//! - the runs opened for the packet, `GET /api/jobs?kind=agent-run`, only
//!   when the step's edge does not lead to the run;
//! - `GET /api/agents`, which ties the account a run signs as to that
//!   actor's canonical id;
//! - the charge: `GET /api/claims/capacity`, then `GET
//!   /api/stations/load` while the run still builds.
//!
//! AN OPEN RUN IS NOT A CHARGE (fb2ae493, backlog 83dcf972). ecc45bb1 took
//! an open run as accounted and a closed one as finished. On 2026-12-14
//! run 7473de9d was open with its `building` handed off, and the gates'
//! feed rightly did not count it, so a run's status says neither. A claim
//! is accounted when the ledger names the run's own allocation in the pool
//! the agent draws now ([`crate::build_pool_draw`]) AND the feed names the
//! run; or when the run's `building`
//! has ended and the complete ledger, read after that, holds nothing for
//! it. A car it handed off is the feed's to count from then on.
//!
//! AN ACCOUNT ROW CAN MOVE THE AGENT MEANWHILE (evidence_20261216T0000Z).
//! A run charged in the pool its agent left is in no count the next pull
//! reads, so its reservation stands until that run's `building` ends.
//!
//! A STEP LOSES ITS EDGE (item 181ae630). Every release clears it, and the
//! next claim writes its own, so by 2026-12-14 seven of eight native pulls
//! at the build station no longer led to their run. The run still cites
//! the original, so it is looked for among the packet's runs.
//!
//! Every missing, refused or disagreeing read is [`Judged::Unread`], so
//! the reservation stands and is seen to stand. Nothing here writes.

use std::collections::BTreeMap;
use std::time::Instant;

use boss_core::evidence::{Encoding, EvidenceRef};
use chrono::DateTime;
use serde_json::Value;
use uuid::Uuid;

use crate::agent_runs::claim_request::{
    ClaimRequestMatch, ClaimRequestReadError, judge_claim_request,
};
use crate::agent_runs::{EDGE_KEY, SELECTED_BY_KEY};
use crate::agents::identity::canonical_actor;
use crate::build_pool_draw::drawn_pool;
use crate::build_pool_observe::build_feed;
use crate::build_pool_plan::PoolIdentity;
use crate::build_pool_runner::{Answer, Settle};
use crate::build_pool_supervisor::{AccountedClaim, Block, PullReceipt};
use crate::car_release::BUILDING_SLUG;
use crate::run_progress::RUN_KIND;
use crate::selection_parts::SelectionParts;
use crate::station_claim::SelectionReceipt;

/// The file store's door, `GET /api/files/{id}`, which the content service
/// serves and the jobs API does not: a caller routes a path under it there.
pub const FILE_DOOR: &str = "/api/files/";

/// One door's answer: its HTTP status and its body as sent.
#[derive(Clone, Debug)]
pub struct Served {
    pub status: u16,
    pub body: String,
}

/// What the served reads say of one outstanding pull.
#[derive(Clone, Debug)]
pub enum Judged<'a> {
    /// Not judged yet: GET this path, [`ServedSettle::record`] its answer
    /// and judge again. The paths come in the order the judgement needs
    /// them read, the ledger after the run whose end it confirms.
    Read(String),
    /// The station's definitive receipt, its claim accounted.
    Settles(PullReceipt<'a>),
    /// The receipt door said, naming this request, that it holds nothing
    /// for it. That body is the door's own, so it is also the proof that
    /// the read reached it (backlog 614c2bb7).
    NoSelection,
    /// The exact stamped claim is still held, and no run cites it.
    ClaimStillHeld,
    /// The claim is gone and no run cites it. The runner settles only
    /// with an ending recorded before this pass started.
    ClaimGivenBack(PullReceipt<'a>),
    /// Why the reservation stands.
    Unread(String),
}

/// One pass over the doors: the answers read so far, by path. Made fresh
/// for each tick, so no answer outlives the pass it was read in, and
/// emptied when another request is judged: a ledger read before that
/// request's run proves nothing about the run's end (review 52a25443).
#[derive(Debug)]
pub struct ServedSettle {
    /// The request the answers were read for.
    request: Option<Uuid>,
    answers: BTreeMap<String, Result<Served, String>>,
    began_at: Instant,
}

impl Default for ServedSettle {
    fn default() -> Self {
        Self {
            request: None,
            answers: BTreeMap::new(),
            began_at: Instant::now(),
        }
    }
}

impl ServedSettle {
    /// Keep what `GET path` answered, or why it could not be asked. Create
    /// the pass before asking its doors so its start bounds every read.
    pub fn record(&mut self, path: String, answer: Result<Served, String>) {
        self.answers.insert(path, answer);
    }

    /// Whether `GET path` was answered in this pass.
    pub fn asked(&self, path: &str) -> bool {
        self.answers.contains_key(path)
    }

    /// Judge `owner`'s pull under `request` on the answers so far.
    pub fn judge<'a>(
        &mut self,
        owner: PoolIdentity<'a>,
        attempt: u64,
        request: Uuid,
    ) -> Judged<'a> {
        if self
            .request
            .replace(request)
            .is_some_and(|last| last != request)
        {
            self.answers.clear();
            self.began_at = Instant::now();
        }
        match self.settled(owner, attempt, request) {
            Ok(judged) => judged,
            Err(Stop::Read(path)) => Judged::Read(path),
            Err(Stop::Unread(why)) => Judged::Unread(why),
        }
    }

    /// [`PullReceipt::from_native`] is the one judge of the receipt: it
    /// answers `MissingRun` exactly when a claim still needs its run.
    fn settled<'a>(
        &self,
        owner: PoolIdentity<'a>,
        attempt: u64,
        request: Uuid,
    ) -> Result<Judged<'a>, Stop> {
        let path = format!("/api/stations/claims/{request}");
        let served = self.served(&path)?;
        let Some(original) = SelectionReceipt::from_door(request, served.status, &served.body)?
        else {
            return Ok(Judged::NoSelection);
        };
        let refused = |block: Block| {
            let why = match block {
                Block::NoRecheckInterval => "the station refused it a resource, and its row on \
                                             the receipt declares no empty_recheck_minutes to \
                                             ask again by"
                    .into(),
                block => format!("{block:?}"),
            };
            format!(
                "the station's receipt for {request} does not settle {}'s pull: {why}",
                owner.account
            )
        };
        match PullReceipt::from_native(owner, attempt, &original, None) {
            Ok(receipt) => return Ok(Judged::Settles(receipt)),
            Err(Block::MissingRun) => {}
            Err(block) => return Err(refused(block).into()),
        }
        let job = uuid_at(&original, "/selected/job_id").ok_or("the receipt names no packet")?;
        let step = uuid_at(&original, "/selected/step_id").ok_or("the receipt names no step")?;
        let packet = self.packet(job)?;
        let claimed = one(&packet["steps"], |row| uuid_at(row, "/id") == Some(step))
            .ok_or_else(|| format!("packet {job} serves no step {step}"))?;

        if let Some(run) = self.run_citing(job, claimed, &original)? {
            let claim = self.accounted(job, step, run, &original)?;
            let receipt = PullReceipt::from_native(owner, attempt, &original, Some(claim))
                .map_err(refused)?;
            return Ok(Judged::Settles(receipt));
        }

        match judge_claim_request(request, &original["claimed_step"], claimed) {
            Ok(ClaimRequestMatch::OriginalUnstamped) => {
                let said = uuid_at(&claimed["metadata"], &format!("/{EDGE_KEY}")).map_or_else(
                    || "the claimed step names no agent-run".into(),
                    |run| format!("run {run} does not cite this request's receipt"),
                );
                Err(format!("{said}, and no run of packet {job} cites it; the original has no matching claim request").into())
            }
            Ok(ClaimRequestMatch::ThisRequest) => match claimed["status"].as_str() {
                Some("active") => Ok(Judged::ClaimStillHeld),
                Some(status) => Err(format!(
                    "step {step} still carries the request but is not active (status {status})"
                )
                .into()),
                None => Err(format!(
                    "step {step} still carries the request but has no readable status"
                )
                .into()),
            },
            Err(ClaimRequestReadError::MissingMetadata) => {
                Err("the claimed step does not serve its metadata".into())
            }
            Err(ClaimRequestReadError::InvalidRequest) => {
                Err("the claimed step serves an invalid claim request".into())
            }
            // The run search above read the whole history and found no
            // run citing this original. The runner still needs its own
            // recorded end before it settles the reservation.
            Ok(ClaimRequestMatch::AnotherRequest | ClaimRequestMatch::Unstamped) => {
                PullReceipt::from_given_back(owner, attempt, &original)
                    .map(Judged::ClaimGivenBack)
                    .map_err(|block| refused(block).into())
            }
        }
    }

    /// The run that holds the original's claim, once the record accounts
    /// for it in its agent's pool and the feed, or shows its charge ended.
    fn accounted(
        &self,
        job: Uuid,
        step: Uuid,
        run: Uuid,
        original: &SelectionReceipt,
    ) -> Result<AccountedClaim, Stop> {
        let record = self.packet(run)?;
        if record["kind"] != RUN_KIND {
            return Err(format!("{run} is not an agent-run").into());
        }
        let held = &record["metadata"]["claim_receipt"];
        if uuid_at(held, "/job_id") != Some(job) || uuid_at(held, "/id") != Some(step) {
            return Err(format!("run {run} claimed another step than {step} of {job}").into());
        }
        let signs = record["metadata"]["agent"].as_str().unwrap_or_default();
        let agents = self.json("/api/agents")?;
        let rows =
            whole(&agents, "data", "total").ok_or("the agents read is not the whole registry")?;
        let agent = canonical_actor(rows, signs).map_err(|error| format!("{signs}: {error}"))?;
        if original["actor"] != agent.as_str() {
            return Err(format!("run {run} runs as {agent}, not the receipt's actor").into());
        }

        self.charged_or_ended(&agent, &agents, run, &record)?;
        Ok(AccountedClaim { run, job, step })
    }

    /// The run that cites this original: the one the claimed step names,
    /// else the one among the packet's runs that does (item 181ae630).
    /// More than one is no answer.
    fn run_citing(
        &self,
        job: Uuid,
        claimed: &Value,
        original: &SelectionReceipt,
    ) -> Result<Option<Uuid>, Stop> {
        let named = uuid_at(&claimed["metadata"], &format!("/{EDGE_KEY}"));
        if let Some(run) = named
            && self.cites(run, receipt_cited(&self.packet(run)?), original)?
        {
            return Ok(Some(run));
        }

        let runs = self.json(&runs_path(job))?;
        let runs = whole(&runs, "data", "total")
            .ok_or_else(|| format!("the runs read for packet {job} is not all of them"))?;
        let mut citing = Vec::new();
        let mut unsaid = Vec::new();
        for row in runs {
            let run = uuid_at(row, "/id").ok_or("a run is served with no id")?;
            // A server that ignored the filter answers every packet's runs.
            if row["kind"] != RUN_KIND || uuid_at(row, "/metadata/packet") != Some(job) {
                return Err(format!("the runs read for packet {job} serves {run}").into());
            }
            if is_text_of(receipt_cited(row), original) {
                citing.push(run);
            } else if named != Some(run) && !opened_before(row, original) {
                unsaid.push((run, receipt_cited(row)));
            }
        }
        // A manifest says whose it is only in its file, up to a whole
        // receipt each, so it is read only when no run cites the text.
        if citing.is_empty() {
            for (run, cited) in unsaid {
                if self.cites(run, cited, original)? {
                    citing.push(run);
                }
            }
        }
        match citing[..] {
            [run] => Ok(Some(run)),
            [] => Ok(None),
            _ => Err(format!("runs {citing:?} of packet {job} all cite this receipt").into()),
        }
    }

    /// fb2ae493 Q1: the run's own charge, or its own end. The ledger is
    /// asked for only once the run is read, so a row absent after the
    /// run's `building` ended is a charge returned, not one to come.
    fn charged_or_ended(
        &self,
        agent: &str,
        agents: &Value,
        run: Uuid,
        record: &Value,
    ) -> Result<(), Stop> {
        let building = one(&record["steps"], |row| row["spec_slug"] == BUILDING_SLUG)
            .ok_or_else(|| format!("run {run} serves no one `{BUILDING_SLUG}` step"))?;
        let ended = ["closed", "cancelled"]
            .iter()
            .any(|s| record["status"] == *s)
            || ["completed", "skipped"]
                .iter()
                .any(|s| building["status"] == *s);

        let ledger = self.json("/api/claims/capacity")?;
        let claims = whole(&ledger, "claims", "total_claims")
            .filter(|_| {
                ledger["basis"] == "current-reservation-ledger" && ledger["complete"] == true
            })
            .ok_or("the capacity read is not a complete reservation ledger")?;
        let charges: Vec<&Value> = claims
            .iter()
            .filter(|row| {
                uuid_at(row, "/run") == Some(run) || uuid_at(row, "/claim/job_id") == Some(run)
            })
            .collect();
        if ended {
            if charges.is_empty() {
                return Ok(());
            }
            return Err(format!("run {run} has ended and still holds a charge").into());
        }
        let pool = drawn_pool(agents, &ledger, agent)?;
        let in_pool = |charge: &Value| {
            uuid_at(charge, "/claim/step_id") == uuid_at(building, "/id")
                && charge["claim"]["allocations"]
                    .as_array()
                    .is_some_and(|rows| rows.iter().any(|row| row["pool"] == pool.as_str()))
        };
        if !matches!(charges[..], [charge] if in_pool(charge)) {
            return Err(format!(
                "run {run} has not ended, and the ledger names no one charge of its building in {pool}"
            )
            .into());
        }
        let feed = build_feed(&self.json("/api/stations/load")?)?;
        let counted = |row: &crate::station_feed::FeedRun| row.run == run.to_string();
        if !feed.runs.is_some_and(|runs| runs.iter().any(counted)) {
            return Err(format!("the gates' feed does not count run {run}").into());
        }
        Ok(())
    }

    /// Whether run `run`'s `selected_by.next.receipt_json` is this
    /// original, in any shape `boss dispatch` keeps it: its text; a
    /// verified reference to that text; or, above one stored file, a
    /// verified reference to a `boss-dispatch-selection-parts-v1` manifest
    /// whose own count and digest are this text's (review 16acab45 F1).
    /// Only the manifest needs a read, the cited file, checked against the
    /// reference before it says anything. A later claim of the same step
    /// by the same agent cites its own receipt, so it answers false.
    fn cites(&self, run: Uuid, cited: &Value, original: &SelectionReceipt) -> Result<bool, Stop> {
        if is_text_of(cited, original) {
            return Ok(true);
        }
        let Some(Ok(reference)) = EvidenceRef::from_value(cited) else {
            return Ok(false);
        };
        if reference.encoding != Encoding::JsonV1 {
            return Ok(false);
        }
        let path = format!("{FILE_DOOR}{}", reference.file_id);
        let served = self.served(&path)?;
        if served.status != 200 {
            return Err(format!("{path} answered {}: {}", served.status, served.body).into());
        }
        if reference.verify(served.body.as_bytes()).is_err() {
            return Err(
                format!("{path} served bytes that are not the bytes run {run} cites").into(),
            );
        }
        // Verified bytes that are no manifest (another receipt's whole
        // text) are a citation of something else, said as such.
        Ok(serde_json::from_str::<SelectionParts>(&served.body)
            .is_ok_and(|manifest| manifest.names(original.json())))
    }

    /// The packet `id` as its own door serves it, under its own id.
    fn packet(&self, id: Uuid) -> Result<Value, Stop> {
        let packet = self.json(&format!("/api/jobs/{id}"))?;
        if uuid_at(&packet, "/id") != Some(id) {
            return Err(format!("the body served for {id} is not the packet asked for").into());
        }
        Ok(packet)
    }

    fn json(&self, path: &str) -> Result<Value, Stop> {
        let served = self.served(path)?;
        if served.status != 200 {
            return Err(format!("{path} answered {}: {}", served.status, served.body).into());
        }
        serde_json::from_str(&served.body)
            .map_err(|error| format!("{path} served no JSON: {error}").into())
    }

    fn served(&self, path: &str) -> Result<&Served, Stop> {
        match self.answers.get(path) {
            None => Err(Stop::Read(path.into())),
            Some(Err(why)) => Err(format!("{path} could not be read: {why}").into()),
            Some(Ok(served)) => Ok(served),
        }
    }
}

/// Why a judgement stopped short of an answer.
enum Stop {
    Read(String),
    Unread(String),
}

impl From<String> for Stop {
    fn from(why: String) -> Self {
        Self::Unread(why)
    }
}

impl From<&str> for Stop {
    fn from(why: &str) -> Self {
        Self::Unread(why.into())
    }
}

/// Every run opened for packet `job`, open or closed.
fn runs_path(job: Uuid) -> String {
    format!("/api/jobs?kind={RUN_KIND}&metadata=%7B%22packet%22%3A%22{job}%22%7D")
}

/// The receipt an agent-run says its claim came from.
fn receipt_cited(run: &Value) -> &Value {
    &run["metadata"][SELECTED_BY_KEY]["next"]["receipt_json"]
}

/// Whether `cited` is the original's text or a verified reference to it,
/// which needs no file read.
fn is_text_of(cited: &Value, original: &SelectionReceipt) -> bool {
    match EvidenceRef::from_value(cited) {
        None => cited.as_str() == Some(original.json()),
        Some(reference) => serde_json::to_vec(original.json())
            .is_ok_and(|bytes| reference.is_ok_and(|r| r.verify(&bytes).is_ok())),
    }
}

/// A run is opened after the claim it was opened for. A row or an original
/// that does not say when is never ruled out.
fn opened_before(run: &Value, original: &SelectionReceipt) -> bool {
    matches!(
        (micros_at(run, "/opened_at"), micros_at(original, "/selected_at")),
        (Some(opened), Some(selected)) if opened < selected
    )
}

fn micros_at(value: &Value, path: &str) -> Option<i64> {
    let at = DateTime::parse_from_rfc3339(value.pointer(path)?.as_str()?).ok()?;
    Some(at.timestamp_micros())
}

/// The rows of a list that says it carries all of them.
fn whole<'v>(body: &'v Value, rows: &str, total: &str) -> Option<&'v [Value]> {
    let rows = body[rows].as_array()?;
    (body[total].as_u64() == Some(rows.len() as u64)).then_some(rows)
}

/// The one row of `rows` that matches; none when several do.
fn one(rows: &Value, matches: impl Fn(&Value) -> bool) -> Option<&Value> {
    let mut found = rows.as_array()?.iter().filter(|row| matches(row));
    found.next().filter(|_| found.next().is_none())
}

fn uuid_at(value: &Value, path: &str) -> Option<Uuid> {
    let id = Uuid::parse_str(value.pointer(path)?.as_str()?).ok()?;
    (!id.is_nil()).then_some(id)
}

impl Settle for ServedSettle {
    fn receipt<'a>(
        &mut self,
        owner: PoolIdentity<'a>,
        attempt: u64,
        request: Uuid,
        end_observed_at: Option<Instant>,
    ) -> Answer<'a> {
        match self.judge(owner, attempt, request) {
            Judged::Settles(receipt) => Answer::Receipt(receipt),
            Judged::NoSelection => Answer::NoSelection,
            Judged::ClaimStillHeld => Answer::ClaimStillHeld,
            Judged::ClaimGivenBack(receipt)
                if end_observed_at.is_some_and(|end| end < self.began_at) =>
            {
                Answer::Receipt(receipt)
            }
            Judged::ClaimGivenBack(_) => Answer::AwaitingEnd,
            Judged::Read(path) => Answer::Unread(format!("{path} was not read")),
            Judged::Unread(why) => Answer::Unread(why),
        }
    }
}

#[cfg(test)]
#[path = "build_pool_settle_tests.rs"]
mod tests;
