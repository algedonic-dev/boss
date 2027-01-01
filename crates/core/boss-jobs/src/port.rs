//! Hexagonal port: `JobsRepository` defines what the domain needs from
//! persistence. Adapters (in-memory for tests, Postgres for prod)
//! implement this trait.

use std::num::NonZeroU64;

use async_trait::async_trait;
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepId, StepStatus};
use boss_core::partition::Partition;
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::factory_seats::{FactorySeatDraft, SeatDraftError};

#[derive(Debug, thiserror::Error)]
pub enum JobsError {
    #[error("recovery hold refused: {0}")]
    RecoveryHold(String),
    #[error("backlog deferral refused: {0}")]
    Deferral(String),
    #[error("resource claim refused: {0}")]
    ResourceRefused(crate::flow_resources::Refusal),
    #[error("immutable metadata refused: {0}")]
    ImmutableMetadata(String),
    /// The evidence repair door refused; nothing was written (backlog
    /// 4f8783fb, [`crate::externalise::prepare_for_door`]).
    #[error("evidence externalisation refused: {0}")]
    Externalisation(Box<crate::externalise::DoorRefusal>),
    #[error("job not found: {0}")]
    NotFound(JobId),
    #[error("step not found: {0}")]
    StepNotFound(StepId),
    #[error("storage failure: {0}")]
    Storage(String),
    #[error("open gate-run {0} already owns this branch and head; nothing was filed")]
    GateRunAlreadyOpen(JobId),
    #[error("station {0} is not an active tree row")]
    InvalidCapacityStation(String),
    /// A claim lost its race (or targeted an unclaimable step). The
    /// loser learns the current holder and status so the queue lens
    /// can say "taken by X" instead of failing blankly.
    #[error("step not claimable: held by {holder:?}, status {status}")]
    ClaimConflict {
        holder: Option<String>,
        status: String,
    },
    /// A claim by an equipment station's automaton found every bay of
    /// that station occupied, counted inside the claim's own write
    /// (backlog 5a571b1a): under the station's lineage lock in the Pg
    /// adapter, under the state lock in the in-memory one. The claim
    /// door's read before the CAS could not hold its count still, so
    /// two claims both read the last bay free and both took it. Nothing
    /// is written.
    #[error("equipment station {station} has no free bay: {occupied} of {bays} occupied")]
    NoFreeBay {
        station: String,
        occupied: u32,
        bays: i32,
    },
    #[error("station selection refused: {0}")]
    SelectionConflict(String),
    /// A new builder claim refused by the declared downstream feed, full
    /// or unread, judged inside the claim transaction (22d20e93). Typed so
    /// the claim doors answer it as a JSON 409 with the feed's numbers
    /// (review 181512c5 F1). Nothing is written; the step stays ready.
    #[error("{0}")]
    FeedRefused(crate::station_feed::FeedRefusal),
    /// Every candidate of a station pull was withheld for urgent work the
    /// puller holds ([`crate::urgent_first::WithheldPull`]). Nothing is
    /// written; the claim-next door answers it with its own body, so a
    /// pull can tell it from an empty station and from every conflict.
    #[error("{0}")]
    WithheldForUrgent(crate::urgent_first::WithheldPull),
    #[error("station calendar conflict: {existing:?}")]
    SelectionCalendarConflict {
        existing: Vec<boss_core::calendar::Reservation>,
    },
    /// A metadata merge targeted a terminal (completed/skipped) step.
    /// `update_step_at` freezes those fields SILENTLY — its callers
    /// re-send whole rows and must stay idempotent — but a merge's
    /// entire purpose is changing metadata, so a freeze here would be
    /// the 204-that-wrote-nothing defect (job 903e6b90) reborn. The
    /// adapters refuse instead, atomically with the row check, and the
    /// handler turns this into the 409 the caller can act on.
    ///
    /// The judged whole-row write refuses with it too: a write over a
    /// terminal row it read afresh that would move a column the row
    /// freezes ([`terminal_write_moves_frozen`], backlog 6ec22d71).
    #[error("step {id} is {status} — what a terminal step recorded is frozen")]
    TerminalStep { id: StepId, status: String },
    /// A whole-row job write would move a finished (closed or
    /// cancelled) packet's status. The job PUT judges the row it READ;
    /// a close that commits between that read and this write is only
    /// visible here, so the adapters refuse atomically with the row
    /// check rather than write a stale open copy over the close
    /// (backlog 570e72bd, road 5).
    #[error("job {id} is {status} — a finished packet's status does not move")]
    TerminalJob { id: JobId, status: String },
    /// A metadata merge was judged on a read of the packet, and the
    /// row's status or metadata moved before the merge took its lock
    /// (the review of car 06973644, finding B). The metadata door
    /// decides whether a patch puts an experiment's split in force on
    /// the row as the patch would leave it; merged into a row another
    /// writer changed since, the decision would be about a row that
    /// never existed. Refused atomically with the row lock; nothing is
    /// written or recorded, and the caller re-reads and re-sends. The
    /// same refusal answers a write whose `expect` precondition no longer
    /// holds under the lock — a merge's or a whole-row save's (backlog
    /// 87fe090d).
    #[error("job {id} changed since this write was judged — nothing was written")]
    JobChanged { id: JobId },
    /// A whole-row step write was computed from a read of a version the
    /// row no longer is: another writer (the merge door, a claim, a
    /// completion) wrote it between that read and this write. Written,
    /// the stale copy would erase the other write while this one
    /// answered success — measured on run 6b6fe011, 2026-09-25 (backlog
    /// e381689d), and judged on every column since backlog 6ec22d71.
    /// Refused atomically with the row check instead; the caller
    /// re-reads and re-sends.
    #[error(
        "step {id} changed since this write read it — the row is no longer the version the write was computed from"
    )]
    StepChanged { id: StepId },
    /// A step write judged on ANOTHER step of the packet being open
    /// ([`JobsRepository::update_step_while_open_at`]) found that step
    /// no longer open under the write's lock — completed, skipped, or
    /// not a step of this packet at all (`status` = `absent`). Nothing
    /// is written or recorded (backlog 130ecb26; [`crate::while_open`]).
    #[error("step {watched} is {status}, so the write judged on it being open was refused")]
    WatchedStepClosed { watched: StepId, status: String },
    #[error("signer metadata authority no longer holds: {reason}")]
    SignerWriteRefused { reason: String },
    #[error("step {id} first record {key} is immutable")]
    FirstRecordImmutable { id: StepId, key: String },
    /// A sign-off stamp attests a shape the row no longer has: the
    /// sign-off door built it over the step it READ, and a write moved
    /// the row before the append took the lock (backlog 4174c4a9, the
    /// review of car e1a62aa5). Written, it would sit alive on the
    /// wrong shape — no edit ever voided it, because it landed after
    /// the edit — and a later write that put the row back on the signed
    /// shape (a claim dropping the run edge) would make it count.
    /// Refused atomically with the row lock instead; the approver reads
    /// the step again and signs what is there.
    #[error(
        "step {id} moved since the stamp was built — it signs shape {signed}, the step is {current}"
    )]
    StampOffShape {
        id: StepId,
        signed: String,
        current: String,
    },
    /// A presence stamp carries a ticket nonce already on a stamp of
    /// this step, live or voided (backlog 3977b3d2). A ticket is bound
    /// to one step and one shape and lives 120 s; the sign-off door
    /// answers a re-send idempotently only while its stamp is LIVE, so
    /// an A-B-A edit inside those 120 s let a captured ticket write a
    /// fresh live stamp no passkey touched. The step's own stamps are
    /// the record of the tickets it consumed — refused under the row
    /// lock with the shape check, and nothing is written.
    #[error("step {id} has already been stamped with presence ticket nonce {nonce}")]
    NonceSpent { id: StepId, nonce: String },
    /// An admission pins its packet to a Workflow `(kind, version)` a
    /// discard has removed (backlog ce8b7d66, part 4). The route read
    /// the draft before the discard committed — an experiment admits to
    /// its draft candidate — and admitted after; written, the packet
    /// would run a number no protocol answers to. Refused in the
    /// admission's own transaction, after it has waited out any discard
    /// holding the row; nothing is written. The caller re-reads the
    /// kind and admits onto what it now serves.
    #[error(
        "{kind} v{version} was discarded — a packet is never admitted onto a version no protocol answers to"
    )]
    VersionDiscarded { kind: String, version: i32 },
    /// The state event a write would stage is past its packet's budget
    /// and the write grows the packet, or is over the event bound
    /// itself (backlog 4f8783fb, design 6ab85352). Judged under the row
    /// lock, before anything is staged; nothing is written, and the
    /// door answers 413 naming the size, the budget, the bound
    /// and the reviewed recovery dependency.
    #[error("{0}")]
    OverBudget(crate::packet_budget::Refusal),
    /// A car or gate-run would come to name a run that ended on an
    /// accepted evidence receipt (backlog dd49f300). Judged under the
    /// run's fence, so a link and a receipt that race never both stand;
    /// nothing is written.
    #[error("{0}")]
    EvidenceLinkRefused(#[from] Box<crate::agent_runs::evidence_only::LinkRefusal>),
}

/// The nonce `stamp` would spend, if a stamp already on the step spent
/// it — live or voided, since a void kills the signature and not the
/// ticket (backlog 3977b3d2). `None` for a stamp with no nonce (session
/// assurance): there is no ticket to spend. The one judgement both
/// adapters' `append_sign_off` make under their lock.
pub(crate) fn spent_nonce(
    on_step: &[boss_core::job::SignOffStamp],
    stamp: &boss_core::job::SignOffStamp,
) -> Option<String> {
    let nonce = stamp.presence_nonce.as_ref()?;
    on_step
        .iter()
        .any(|s| s.presence_nonce.as_ref() == Some(nonce))
        .then(|| nonce.clone())
}

/// The version a step row was at when it was read — the judgement a
/// read-modify-write step writer's write is held to
/// ([`JobsRepository::update_step_if_unchanged_at`], backlog 6ec22d71).
///
/// EVERY write to the row moves it, by any writer and whatever column
/// it touched, and a read never does. That is the whole contract, and
/// it is why this is a version and not a value: car 88123ae0 judged
/// the write on the metadata it read, so a claim — status and holder,
/// no metadata — was erased by an assignment PUT computed a moment
/// before it, and a metadata number beyond f64 precision, written by
/// hand, never compared equal to the reader's parsed copy and wedged
/// the step.
///
/// The Pg adapter's is the row's `xmin`, the id of the transaction that
/// last wrote it: no column to maintain, no writer that can forget to
/// bump it, and nothing a rebuild has to reproduce — it is a
/// concurrency token, never state, so it is in no event and no
/// projection, and a read taken before a rebuild is simply refused
/// after it. `updated_at` was the alternative and is not one: it is the
/// write's own `now`, which the simulation clock can hold still, so two
/// writes can share it. The in-memory adapter's is a counter bumped by
/// every write under its lock. Opaque to callers — compare, never
/// compute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StepVersion(i64);

/// What a completion copied from the record was judged on: the packet, and
/// the version of every step it had, the one completed among them.
#[derive(Debug, Clone, Copy)]
pub struct JudgedOn<'a> {
    pub packet: &'a Job,
    pub steps: &'a std::collections::HashMap<StepId, StepVersion>,
}

impl JudgedOn<'_> {
    /// PURE: whether the record still reads so, given the packet and its
    /// steps' versions as they stand under the lock of the write to `step`.
    pub(crate) fn stands(
        &self,
        step: &StepId,
        packet: Option<&Job>,
        steps: &std::collections::HashMap<StepId, StepVersion>,
    ) -> Result<(), JobsError> {
        if packet != Some(self.packet) {
            return Err(JobsError::JobChanged { id: self.packet.id });
        }
        if steps != self.steps {
            return Err(JobsError::StepChanged { id: *step });
        }
        Ok(())
    }
}

/// What a whole-row step write is judged on beside the row itself, under
/// the same lock.
#[derive(Debug, Clone, Copy)]
pub(crate) enum While<'a> {
    /// This step of the same packet is open (backlog 130ecb26).
    Open(&'a StepId),
    /// The record an answer is copied from reads as it did.
    Judged(JudgedOn<'a>),
    /// These packet metadata keys read so (backlog 4d416279).
    PacketReads(&'a serde_json::Map<String, serde_json::Value>),
}

/// The growth budget on a copied completion's state event, against the
/// metadata `found` on the row.
pub(crate) fn admit_copy(
    events: &[boss_core::event::Event],
    found: &serde_json::Value,
) -> Result<(), JobsError> {
    events
        .iter()
        .filter(|event| event.kind == crate::events::STEP_UPDATED)
        .try_for_each(|event| crate::packet_budget::admit_against(event, found))
        .map_err(JobsError::OverBudget)
}

impl StepVersion {
    pub(crate) fn new(raw: i64) -> Self {
        Self(raw)
    }

    /// A comparison token scoped to its row; callers carry it unchanged.
    pub fn scoped_token(self, job: &JobId, step: &StepId) -> String {
        format!("{job}/{step}/{:x}", self.0)
    }
}

/// PURE: whether writing `write` over the TERMINAL row `row` would move
/// a column the row freezes — the columns the whole-row write keeps
/// under its terminal CASE (Pg) or copies back (in-memory): status,
/// completion date, who and when, metadata, the authored fields, and
/// what was completed (title, holder, notes and the embedded job link;
/// backlogs 42e7c6b9 and a5956b1a).
///
/// A write that would is refused rather than written (backlog
/// 6ec22d71): the row would keep its values, but the write's
/// `jobs.step.updated` carries the write's, and `rebuild.rs`
/// replays that event verbatim — so the rebuilt row would differ from
/// the live one. One definition for both adapters (CLAUDE.md §9a).
/// Compared on the parsed `Step` both sides hold, so a value the
/// reader's copy cannot represent exactly (a number beyond f64) does
/// not read as a change: the caller's copy of a terminal row came from
/// the same parse.
pub fn terminal_write_moves_frozen(row: &Step, write: &Step) -> bool {
    row.status != write.status
        || row.completed_on != write.completed_on
        || row.completed_by != write.completed_by
        || row.completed_at != write.completed_at
        || row.metadata != write.metadata
        || row.fields != write.fields
        || row.title != write.title
        || row.assignee_id != write.assignee_id
        || row.notes != write.notes
        || row.embedded_job != write.embedded_job
}

/// What [`JobsRepository::create_job_with_steps_at`] did with the id it
/// was handed (backlog 9d2af748).
///
/// The admission handler checks for an existing packet before it
/// materializes anything (558396ff), but a read is a moment: two first
/// admissions under one id can both read "none" and both reach the
/// adapter. The job row's `ON CONFLICT (id) DO NOTHING` let only one
/// in, while the loser still inserted its steps — materialized with
/// fresh ids, so their own guard never fired — hung them on the
/// winner's packet, and the handler recorded a `step.ready` for each
/// and answered 201. The adapter is the only place that knows which
/// admission won, so it says: the handler records nothing more and
/// answers the packet that exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum Admission {
    /// The job row was inserted, and every step and event with it.
    Admitted,
    /// The id already named a packet: no job, no step and no event was
    /// written.
    AlreadyAdmitted,
}

pub(crate) fn require_open_admission(job: &Job) -> Result<(), JobsError> {
    if job.status != JobStatus::Open {
        return Err(JobsError::Storage(
            "open-subject admission requires an open packet".into(),
        ));
    }
    Ok(())
}

/// The NEW row and its uncommitted birth fact must carry one admission
/// instant (7d1f0662). Existing ids are answered before this function:
/// neither legacy rows nor recorded events are back-filled here.
pub(crate) fn admission_birth(
    job: &Job,
    steps: &[Step],
    now: DateTime<Utc>,
    job_events: &[boss_core::event::Event],
    step_events: &[boss_core::event::Event],
) -> Result<(Job, Vec<boss_core::event::Event>), JobsError> {
    // The documented bare-job convenience has no fact to normalize.
    // Preserve its unknown stamp; it is not an audited graph admission.
    if steps.is_empty() && job_events.is_empty() && step_events.is_empty() {
        return Ok((job.clone(), Vec::new()));
    }
    let invalid = |why: &str| JobsError::Storage(format!("admission birth: {why}"));
    let mut births = job_events
        .iter()
        .enumerate()
        .filter(|(_, event)| event.kind == crate::events::JOB_CREATED);
    let (index, birth) = births
        .next()
        .ok_or_else(|| invalid("exactly one JOB_CREATED fact is required"))?;
    if births.next().is_some() {
        return Err(invalid("exactly one JOB_CREATED fact is required"));
    }
    let payload = birth
        .payload
        .as_object()
        .ok_or_else(|| invalid("JOB_CREATED payload must be an object"))?;
    let mut fact: Job = serde_json::from_value(birth.payload.clone())
        .map_err(|_| invalid("JOB_CREATED payload must be a replayable job"))?;
    let fact_at = fact.opened_at;
    let at = job.opened_at.unwrap_or(now);
    if fact_at.is_some_and(|fact_at| fact_at != at) {
        return Err(invalid(
            "JOB_CREATED opened_at contradicts the admitted row",
        ));
    }
    let mut admitted = job.clone();
    admitted.opened_at = Some(at);
    fact.opened_at = Some(at);
    if fact != admitted {
        return Err(invalid("JOB_CREATED contradicts the admitted row"));
    }
    let mut events = job_events.to_vec();
    if fact_at.is_none() {
        // Copy every opaque field and the original envelope. A matching
        // explicit JSON timestamp is retained verbatim, not reserialized.
        let mut payload = payload.clone();
        payload.insert(
            "opened_at".into(),
            serde_json::to_value(at)
                .map_err(|_| invalid("JOB_CREATED opened_at cannot be encoded"))?,
        );
        events[index].payload = serde_json::Value::Object(payload);
    }
    Ok((admitted, events))
}

/// Metadata keys that describe the DELIVERY a create body arrived on,
/// not the packet it describes: which event a rule reacted to, on which
/// topic. Stamped at the first admission and never compared against a
/// re-send (backlog 4bdb8150, the round-3 review of car 983696b5).
///
/// `jobs.spawn` keys a delegate-subjob's child on its parent STEP, so a
/// step that becomes Ready a second time emits a new `step.ready` — a
/// new event id — and re-sends the same child id. Compared, the event id
/// refused that re-send 409 `metadata`; the handler maps any non-2xx to
/// a downstream error, so the rule erred on every delivery of the event
/// while the one child it owns stood. The packet keeps the provenance
/// of the delivery that admitted it; a later one is answered, not
/// recorded.
pub const DELIVERY_SCOPED_KEYS: [&str; 2] = ["triggered_by_event_id", "triggered_by_topic"];

/// Every field of `sent` — a create body under an id `existing` already
/// holds — that does not read the same on that packet (backlog
/// 558396ff; the round-2 review of car 983696b5, SF2). Empty means the
/// body describes the packet that exists, and a re-send of it is
/// answered rather than admitted twice.
///
/// Two admission doors ask it, so it lives beside [`Admission`] rather
/// than in either: the jobs API's create, for a re-sent body, and the
/// guarded admission port, for a packet already under a delayed rule's
/// child id ([`crate::guarded_admission::reconciles`]; review d6774dfd
/// of car 2b7ff3ca found that port comparing kind, version and
/// partition and nothing else — the shape round 2 of car 983696b5 found
/// here).
///
/// What is compared is what the CALLER decides at admission. Left out,
/// each because the server writes it and a re-send cannot be expected
/// to match it: `workflow_version` (the pin), `opened_at`, an `owner_id`
/// admission would not keep as sent (`owner_kept_as_sent` false: an
/// automation-shaped id, or a person not on the active roster, both
/// resolved to a role holder — [`crate::owner_resolution::kept_as_sent`];
/// a kept owner is compared), `opened_on` when the clock supplied it,
/// the metadata keys the server stamps beside the caller's (only the
/// keys SENT are compared), and `status`, which the packet's protocol
/// moves after admission. A field an edit has moved since then differs
/// too, and is refused: the packet under that id no longer reads as the
/// body.
///
/// The owner is judged by the keep rule, not by re-running the
/// resolution (backlog dc7c91cc, SF-B): the role holder a replaced owner
/// resolves to is a hash over the role's CURRENT holders, so a holder
/// joining or leaving between the two sends would move it and refuse
/// the re-send again.
///
/// The keys in [`DELIVERY_SCOPED_KEYS`] are not compared either
/// (backlog 4bdb8150): they name the delivery that sent the body, and
/// the first admission's value is the one the packet keeps.
pub fn admission_differences(
    sent: &Job,
    dated_by_caller: bool,
    owner_kept_as_sent: bool,
    existing: &Job,
) -> Vec<&'static str> {
    let metadata_differs = match sent.metadata.as_object() {
        Some(keys) => keys
            .iter()
            .filter(|(k, _)| !DELIVERY_SCOPED_KEYS.contains(&k.as_str()))
            .any(|(k, v)| existing.metadata.get(k) != Some(v)),
        None => !sent.metadata.is_null() && sent.metadata != existing.metadata,
    };
    let owner_differs = owner_kept_as_sent && sent.owner_id != existing.owner_id;
    [
        ("kind", sent.kind != existing.kind),
        ("subject", sent.subject != existing.subject),
        ("partition", sent.partition != existing.partition),
        ("title", sent.title != existing.title),
        ("owner_id", owner_differs),
        ("priority", sent.priority != existing.priority),
        (
            "opened_on",
            dated_by_caller && sent.opened_on != existing.opened_on,
        ),
        ("due_on", sent.due_on != existing.due_on),
        ("tags", sent.tags != existing.tags),
        ("metadata", metadata_differs),
    ]
    .into_iter()
    .filter_map(|(field, differs)| differs.then_some(field))
    .collect()
}

pub(crate) fn validate_job_list_request(
    filter: &JobFilter,
    limit: i64,
    offset: i64,
) -> Result<(), JobsError> {
    if limit < 0 || offset < 0 {
        return Err(JobsError::Storage(format!(
            "job list limit and offset must be nonnegative (limit {limit}, offset {offset})"
        )));
    }
    if filter
        .metadata_contains
        .as_ref()
        .is_some_and(|value| !value.is_object())
    {
        return Err(JobsError::Storage(
            "metadata_contains must be a JSON object".into(),
        ));
    }
    Ok(())
}

/// Optional filters for listing jobs.
#[derive(Debug, Clone, Default)]
pub struct JobFilter {
    /// Internal review-history selection by dispatch edge or recorded review car.
    pub review_car: Option<String>,
    /// Absolute inclusive completion frontier over ANY actual step.
    /// Applied before count and pagination; unrelated to the domain
    /// clock, admission date, step title/slug or Job close date.
    /// A missing completion timestamp does not match.
    pub step_completed_since: Option<chrono::DateTime<chrono::Utc>>,
    /// Match packets with a ready, unassigned actual step of this slug.
    /// Step eligibility, page identities and total describe one snapshot.
    pub unassigned_ready_step: Option<String>,
    pub kind: Option<String>,
    /// Prefix match on `kind`. Used by the UI for nav buckets that
    /// span related registry kinds (e.g. `refurb-used` + `refurb-oem-new`
    /// both match `kind_prefix = "refurb"`).
    pub kind_prefix: Option<String>,
    /// Keep only packets whose `kind` is IN this set — and `Some(vec![])`
    /// keeps NOTHING. Born as the department listing's filter (backlog
    /// cc76f755, 2026-09-18), which has its own field now
    /// (`department`); the regions read's inbound kind set still asks
    /// for exactly a set of kinds. An empty set answering the
    /// unfiltered count would be the trap cc76f755 was filed on —
    /// measured on prod, `?department=sales` answered 1944, the
    /// unfiltered total, because nothing read the parameter at all.
    pub kinds: Option<Vec<String>>,
    /// Complement of a declared kind set. Unknown historical kinds remain visible.
    /// ANDed with inclusion, policy and every other predicate before count/paging.
    pub excluded_kinds: Option<Vec<String>>,
    /// Opt-in admission-time ascending order; existing callers stay newest first.
    pub oldest_first: bool,
    /// Keep only the packets IN one department — the `?department=`
    /// listing's filter. See [`DepartmentFilter`] for which packets
    /// that is; `None` is no filter.
    pub department: Option<DepartmentFilter>,
    pub status: Option<JobStatus>,
    /// A retention window on TERMINAL packets: keep everything still
    /// live, plus anything closed on or after this date. Drop
    /// everything closed before it.
    ///
    /// A board renders a card in the column of its current step, so
    /// terminal packets have to be fetched to appear in terminal
    /// columns — and the feedback board was fetching all 173
    /// user-feedback packets to show 14 live ones, 92% of it finished
    /// work, 27 packets away from silently truncating at its
    /// `limit=200`. Filtering after the fetch does not fix that; the
    /// window has to be in the query.
    ///
    /// Same idea as the station row's `terminal_window_days` (station-tree.md), which
    /// `my-watchlist` sets to 14 so a filer can still see an outcome.
    /// Combines with `status` as OR, not AND: `status = open` plus a
    /// window means "live OR recently closed", which is the useful
    /// question and the only one a board asks.
    pub closed_since: Option<chrono::NaiveDate>,
    /// `Some(true)` keeps only TERMINAL packets (closed or cancelled),
    /// `Some(false)` only LIVE ones (draft or open); `None` either.
    /// ANDed with every other field — `status` and `closed_since`
    /// included — so `terminal = true` plus the retention window is
    /// the window's departures with its live half taken away.
    ///
    /// Why it exists (backlog a22311a1): the department jobs view read
    /// live packets and the window's departures as ONE page of 200,
    /// newest first. Once 61 platform kinds declared `it`, about 1,230
    /// chores a day would close inside IT's window, the page would hold
    /// four hours of them, and the 429 open backlog-items would fall
    /// off it. The live and the departed are now two reads, each with
    /// its own `total`.
    pub terminal: Option<bool>,
    pub priority: Option<Priority>,
    /// Keep only packets whose priority NUMBER is inside this inclusive
    /// `(floor, ceiling)`; a floor above its ceiling keeps nothing.
    /// ANDed with `priority`.
    ///
    /// Why it exists (backlog 9ca42fe5, design 67f17da0 D1-D3): a band
    /// is a contiguous range over the number, and `priority` asks for
    /// one exact value, so the top board's outranks read asked for
    /// `emergency` and then `urgent` and never fetched a 750, which is
    /// Critical. The board asks for each flagged band's floor and
    /// ceiling ([`crate::outranks::outranking_ranges`]). Postgres
    /// compares `jobs.priority_number`.
    ///
    /// A plain pair, not a `RangeInclusive` (review b6a8944d F1): an
    /// iterator range carries an `exhausted` flag its endpoints do not
    /// show, so Postgres, reading the endpoints, listed the 800s for an
    /// exhausted `800..=800` that in-memory's `contains` kept empty.
    /// Two numbers hold no state either adapter can read differently.
    pub priority_range: Option<(u16, u16)>,
    pub owner_id: Option<String>,
    /// Filter by subject reference (e.g., device serial, account id).
    pub subject_id: Option<String>,
    /// Only jobs waiting on this Job (its full id): matches a
    /// `metadata.waiting_on` holding the full id or a >= 8-char
    /// prefix of it — the same resolution contract as
    /// `job_edge_resolves`. The clear-on-close handler's query.
    pub waiting_on: Option<String>,
    /// Jobs whose `metadata` CONTAINS this document — the JSONB
    /// containment shape (`metadata @> $1`), so a station predicate's
    /// `metadata_equals` clause narrows in SQL instead of after the
    /// page is drawn. A per-actor station is the case that needs it: a
    /// watchlist filtered only in memory would page through the whole
    /// company's newest packets to find one person's.
    ///
    /// The document must be a JSON object. The station's `metadata_equals`
    /// filter and the HTTP query use flat string-valued objects.
    pub metadata_contains: Option<serde_json::Value>,
    /// Jobs whose `metadata` carries this top-level key, whatever its
    /// value — the JSONB existence shape (`metadata ? $n`). The
    /// question a probe asks most: "the alerts carrying
    /// `estate_finding`", "the cars with a `proof_probe`". Before this
    /// existed (4d9aa761, 2026-09-14) every such reader paged 60-200
    /// rows and filtered in jq, exact only while the page was bigger
    /// than the world; one measured 356 closed rows in 14 days against
    /// a 200-row page.
    ///
    /// Top-level keys only: `?` does not walk paths, and the HTTP layer
    /// refuses anything that is not a plain identifier so a dotted key
    /// cannot silently match nothing.
    pub metadata_has: Option<String>,
    /// Leave out the gate-runs whose own row shows that no yard lane
    /// awaits them, judged by [`crate::yard::unawaited_on_its_row`]
    /// against these branches ([`crate::yard::spent_branches`]). `None`
    /// is no filter; an empty list still leaves out the train gates it
    /// can judge.
    ///
    /// Why it is in the query (backlog aad6c5db): a held run keeps its
    /// `hold` for life, so on 2026-12-27 the yard fetched 5909 of them,
    /// about 17 KB each, on every status and map read to keep 182. It
    /// leaves out only what the row settles; the yard still applies its
    /// two whole rules to what comes back.
    pub unawaited_gate_runs: Option<Vec<String>>,
    /// Only ship-a-change packets that answer this exact item through
    /// `backlog_item` or a member of `also_answers`.
    pub answering_item: Option<JobId>,
    /// Keep backlog items with this effective `metadata.company_outcome`.
    /// A missing or unreadable tag is upkeep. None leaves all kinds eligible.
    pub company_outcome: Option<String>,
    /// Row-level policy scope — translated from `boss_policy_client::Predicate`
    /// by the HTTP handler before calling the adapter. Pushing it down
    /// into SQL here means scoped roles get accurate `total` counts
    /// and pages that only contain jobs they can see (no wasted page
    /// space on rows the post-fetch filter would discard).
    pub scope: JobScope,
    /// Keep only the packets of ONE partition — `Some(Real)`,
    /// `Some(Simulated)` or `Some(Shadow)`. `None` — the default — is
    /// every packet, which is what every existing caller already gets.
    /// There is deliberately no "not real" filter: a real-lane surface
    /// asks for `Real` and so excludes shadow packets without knowing
    /// the word, and the sim asks for `Simulated` and never sees them
    /// (packet 508cc38c, Q5).
    ///
    /// WHY IT IS A QUERY FILTER AND NOT A CLIENT-SIDE `.filter()`, for
    /// exactly the reason `closed_since` above is: measured
    /// 2026-08-17, **5,201 of 5,964 packets (87%) are simulated**, and
    /// a page of 200 drawn from that population holds roughly 26 real
    /// ones. A surface that fetches a page and then discards the
    /// simulated rows shows a nearly empty list, a wrong `total`, and
    /// silently truncates — the same failure the retention window was
    /// added to fix, one order of magnitude worse.
    ///
    /// The partition is set at admission and immutable afterwards
    /// (`update_job` restores it from the existing row), so this is a
    /// stable partition rather than a mutable label. Measured on the
    /// same population: of 39 kinds, **zero are mixed** — a kind is
    /// either entirely simulated or entirely real — so filtering here
    /// never splits a kind's packets across two answers.
    pub partition: Option<Partition>,
}

/// Which packets are IN a department — `GET /api/jobs?department=`.
///
/// A department is declared as data in two places, and a packet is in
/// the one its OWN `metadata.department` names, or — when it names
/// none — the one its kind's active workflow row declares
/// (`crate::department::carried`, the same rule for both). One packet,
/// one department: the packet's word is the more specific, so it wins.
///
/// Why the packet's word counts at all (backlog 481d7939, measured
/// 2026-09-23): the kinds every department has — `department-retro`,
/// `page-audit`, the `backlog-item`s a page audit files — were platform
/// rows that declared no department, because they serve all of them;
/// each packet carries the department it is about, and the retro and
/// audit schemas require it (`backlog-item` declares `it` since
/// a8458043, and its audited packets still carry their own word).
/// Joined over kinds alone, the warehouse's retro and two
/// page-audits answered `?department=warehouse` with total 0, and the
/// finance retro was absent from finance's view. Membership stays data
/// — the handler resolves `declaring_kinds` from the registry and the
/// packet carries its own word — never a list of kinds in code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DepartmentFilter {
    /// The department code asked for.
    pub code: String,
    /// The kinds whose ACTIVE workflow row declares `code`
    /// (`crate::department::kinds_declaring`). Empty is a real answer —
    /// no kind declares it — and then only packets naming it match.
    pub declaring_kinds: Vec<String>,
}

impl DepartmentFilter {
    /// Whether a packet of `kind` carrying `metadata` is in this
    /// department. The Postgres adapter spells the same rule as a
    /// `CASE` over the same two sources; each is pinned by a test.
    pub fn keeps(&self, kind: &str, metadata: &serde_json::Value) -> bool {
        match crate::department::carried(metadata) {
            Some(own) => own == self.code,
            None => self.declaring_kinds.iter().any(|k| k == kind),
        }
    }
}

/// The policy-scope slice applied to a listing. Mirrors the shapes
/// of `boss_policy_client::Predicate` that translate cleanly to SQL;
/// `DepartmentIs` is absent because Jobs don't carry a department
/// column (the HTTP handler still handles that case as an all-or-nothing
/// pre-check since the answer only depends on the caller's department).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum JobScope {
    /// No additional constraint. Adapter applies only the usual filter
    /// fields.
    #[default]
    All,
    /// Short-circuit to an empty result set (policy says the caller
    /// can see nothing).
    None,
    /// Only jobs where `owner_id = user_id`.
    OwnerIs(String),
    /// Only jobs where `owner_id IN (ids)` (user + direct reports).
    OwnerIn(Vec<String>),
    /// Only jobs whose subject references a account_id in the
    /// provided list. Matches both `Subject::Account { id }` and
    /// `Subject::Employee { id }` — the policy convention treats
    /// an employee's account_id bucket the same as a account row.
    AccountIn(Vec<String>),
}

impl JobScope {
    /// The caller's read-scope `Predicate`, translated into the scope
    /// the adapters can push into a query. `DepartmentIs` is the odd one
    /// out: packets carry no department column, so it is either `All`
    /// (the caller's department matches) or `None` (it does not).
    ///
    /// THE ONE TRANSLATION. Every packet read asks it, and so does every
    /// door that withholds a record not scoped by packet from a caller
    /// who does not read every packet — the yard reads, the map, and the
    /// dispatcher's schedule and rule reads (backlog d0058c92). "Every
    /// packet" is this translation's `All`, never the policy's own
    /// answer: a department grant held outside its department is a
    /// predicate, not `Predicate::None`, and reads nothing. It lives
    /// beside the port type it produces, not in the HTTP adapter, so
    /// another service imports a port function rather than this one's
    /// HTTP module (review abebd39c, N1).
    pub fn from_predicate(
        user: &boss_policy_client::User,
        predicate: &boss_policy_client::Predicate,
    ) -> Self {
        use boss_policy_client::Predicate;
        match predicate {
            Predicate::Unrestricted => JobScope::All,
            Predicate::None => JobScope::None,
            Predicate::OwnerIs { user_id } => JobScope::OwnerIs(user_id.clone()),
            Predicate::OwnerIn { user_ids } => JobScope::OwnerIn(user_ids.clone()),
            Predicate::AccountIn { account_ids } => JobScope::AccountIn(account_ids.clone()),
            Predicate::DepartmentIs { department } => {
                if user.department.as_deref() == Some(department.as_str()) {
                    JobScope::All
                } else {
                    JobScope::None
                }
            }
        }
    }

    /// Whether ONE row falls inside this scope — the in-memory adapter's
    /// listing rule and the map's by-id predecessor read (backlog
    /// 0964ba80) both ask it here, so the two cannot disagree about what
    /// a scope admits. The Postgres adapter spells the same rule in SQL.
    pub fn admits(&self, job: &Job) -> bool {
        self.admits_binding(
            &job.owner_id,
            boss_core::primitives::Subject::kind(&job.subject),
            boss_core::primitives::Subject::id(&job.subject),
        )
    }

    /// The same read predicate applied to an immutable captured subject binding.
    pub(crate) fn admits_binding(&self, owner: &str, kind: &str, id: &str) -> bool {
        match self {
            JobScope::All => true,
            JobScope::None => false,
            JobScope::OwnerIs(u) => owner == u,
            JobScope::OwnerIn(us) => us.iter().any(|user| user == owner),
            JobScope::AccountIn(ps) => {
                // Same territory-scope shape as policy_glue::territory_matches
                // (Wave 3): only Account/Employee subjects carry an id
                // that maps into the account list; all others deny.
                matches!(kind, "account" | "employee") && ps.iter().any(|p| p == id)
            }
        }
    }

    /// Whether every binding `other` admits, this scope admits too —
    /// decided from the two scopes alone, never from rows. A selection
    /// receipt digests its competitors rather than copying them (backlog
    /// a8e91ac5), so a replay cannot check each competitor's binding; it
    /// checks that the reader's scope covers the one every competitor was
    /// admitted under. Anything not provably covered answers false.
    pub(crate) fn covers(&self, other: &JobScope) -> bool {
        let within = |narrow: &[String], wide: &[String]| narrow.iter().all(|n| wide.contains(n));
        match (self, other) {
            (JobScope::All, _) | (_, JobScope::None) => true,
            (JobScope::OwnerIs(own), JobScope::OwnerIs(other)) => own == other,
            (JobScope::OwnerIn(owners), JobScope::OwnerIs(other)) => owners.contains(other),
            (JobScope::OwnerIs(own), JobScope::OwnerIn(others)) => {
                within(others, std::slice::from_ref(own))
            }
            (JobScope::OwnerIn(owners), JobScope::OwnerIn(others)) => within(others, owners),
            (JobScope::AccountIn(accounts), JobScope::AccountIn(others)) => {
                within(others, accounts)
            }
            _ => false,
        }
    }
}

/// Every packet pinned to one Workflow row, `(kind, version)`, in ANY
/// status: how many, and the lowest id among them, so a refusal can
/// name one a reader can open (backlog ce8b7d66). Both adapters pick
/// the same packet — the lowest UUID — so they agree row for row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedJobs {
    pub count: i64,
    pub first: Option<JobId>,
}

impl PinnedJobs {
    /// The one sentence a discard of a pinned draft is refused with —
    /// by the route, which asks the jobs port so every adapter answers,
    /// and by the Pg registry, which asks again inside the discard's
    /// own transaction (backlog ce8b7d66). One wording, so the two
    /// refusals cannot drift apart.
    pub fn discard_refusal(&self, kind: &str, version: i32) -> String {
        let named = self
            .first
            .map(|id| format!(" (e.g. {id})"))
            .unwrap_or_default();
        let noun = if self.count == 1 {
            "packet is"
        } else {
            "packets are"
        };
        format!(
            "{kind} v{version} cannot be discarded: {} {noun} pinned to it{named}, \
             and a pinned packet runs the text it was admitted under. A candidate \
             that met traffic and lost is REJECTED instead — kept for those packets, \
             never published: `boss workflow reject {kind} {version}`",
            self.count
        )
    }

    /// The sentence a reject of a draft NO packet is pinned to refuses
    /// with (backlog 50ded63d): it admitted nothing, so it is
    /// pre-history and the discard removes it. One wording for both
    /// adapters.
    pub fn reject_needs_traffic(kind: &str, version: i32) -> String {
        format!(
            "{kind} v{version} cannot be rejected: no packet is pinned to it, so it met \
             no traffic and is not history — discard it instead: `boss workflow discard \
             {kind} {version}`"
        )
    }

    /// The sentence a reject of a row that is not a draft refuses with.
    /// A rejected row is not refused: rejecting it again is a no-op.
    pub fn reject_history(kind: &str, version: i32, status: &str) -> String {
        format!(
            "{kind} v{version} is {status}, not a draft — an active or retired version \
             is history; only a draft that met traffic can be rejected"
        )
    }
}

/// One cohort's block in the per-kind terminal report — Tier 1 of
/// the experiments program (the network-experiments decision in docs/architecture-decisions.md):
/// measure what version pinning already records. The version
/// dimension is the packet's PINNED `workflow_version`, so the report
/// compares protocol variants by what actually ran each packet.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VersionTerminalReport {
    pub version: i32,
    /// The arm dimension (Tier 2, packet 6ea5a12a): the
    /// `experiment_arm` stamp split admission writes on every packet
    /// it admits (`control` / `candidate`), `None` for packets that
    /// ran outside any experiment window. Grouped alongside the
    /// version so a cohort never blends with same-version bystanders.
    pub arm: Option<String>,
    /// Every packet pinned to this version (any status).
    pub total: i64,
    /// Packet count per status — the six job statuses, zero-count
    /// statuses omitted.
    pub by_status: std::collections::BTreeMap<String, i64>,
    /// Outcome distribution over CLOSED packets: `metadata.outcome`
    /// value → count. Cancelled packets are terminal but not closed,
    /// so they stay out of the measurement.
    pub outcomes: std::collections::BTreeMap<String, i64>,
    /// Closed packets that declared no outcome (the catch-all close).
    /// Counted separately rather than under a sentinel key so a
    /// machine reading `outcomes` only ever sees real outcome values.
    pub closed_without_outcome: i64,
    /// Open→close cycle time over closed packets, in days. Fractional
    /// when the packet carries the precise `opened_at` / `closed_at`
    /// metadata stamps; otherwise whole days from the row's dates
    /// (`opened_on` / `closed_on` — both reproduced by the rebuilder).
    pub cycle_time_days: CycleTimeDays,
}

/// Median + p90 with the sample count they were computed over. A
/// closed packet without a `closed_on` date (or a pair of precise
/// metadata stamps) is not a sample, which is why `samples` can
/// undercut `by_status["closed"]`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CycleTimeDays {
    pub samples: i64,
    pub median: Option<f64>,
    pub p90: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobFlowDay {
    pub day: NaiveDate,
    pub filed: i64,
    pub closed: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobFlowReport {
    pub kind: String,
    pub partition: String,
    pub days: Vec<JobFlowDay>,
}

/// Count changes to backlog size on the recorded days. Admission
/// stamps are UTC and immutable. Old rows use their recorded opening
/// date, and closure uses the close event's replayed date, independent
/// of when the same packet was filed. Cancellation is not closure.
pub fn job_flow_from_jobs(jobs: &[Job], since: NaiveDate, through: NaiveDate) -> Vec<JobFlowDay> {
    let mut days: std::collections::BTreeMap<_, _> = since
        .iter_days()
        .take_while(|day| *day <= through)
        .map(|day| {
            (
                day,
                JobFlowDay {
                    day,
                    filed: 0,
                    closed: 0,
                },
            )
        })
        .collect();
    for job in jobs {
        let filed = job.opened_at.map_or(job.opened_on, |at| at.date_naive());
        if let Some(day) = days.get_mut(&filed) {
            day.filed += 1;
        }
        if job.status == JobStatus::Closed
            && let Some(day) = job.closed_on.and_then(|closed| days.get_mut(&closed))
        {
            day.closed += 1;
        }
    }
    days.into_values().collect()
}

/// `percentile_cont` over an already-sorted slice — the same
/// continuous-percentile arithmetic Postgres runs, mirrored here so
/// the default (in-memory) report and the SQL override agree to the
/// bit-level formula, not just approximately.
fn percentile_cont(sorted: &[f64], p: f64) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    let rn = p * (sorted.len() - 1) as f64;
    let frn = rn.floor();
    let crn = rn.ceil();
    let lo = sorted[frn as usize];
    if frn == crn {
        return Some(lo);
    }
    let hi = sorted[crn as usize];
    Some((crn - rn) * lo + (rn - frn) * hi)
}

/// The status's public wire string — derived from the one serde
/// definition on [`JobStatus`] rather than a third hand-written
/// match (postgres.rs and http/jobs.rs already carry two).
fn job_status_key(status: JobStatus) -> String {
    match serde_json::to_value(status) {
        Ok(serde_json::Value::String(s)) => s,
        _ => format!("{status:?}"),
    }
}

/// The outcome as `metadata->>'outcome'` would read it: absent or
/// JSON null is no outcome; a string is itself; any other JSON value
/// is its text.
fn outcome_key(metadata: &serde_json::Value) -> Option<String> {
    match metadata.get("outcome") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) => Some(s.clone()),
        Some(other) => Some(other.to_string()),
    }
}

/// The packet's cycle-time sample, in fractional days. The precise
/// `opened_at` / `closed_at` metadata stamps (RFC3339 instants,
/// written at admission and at the close hooks) win when both parse —
/// the row's dates have one-day resolution by construction, so a
/// same-day close measured 0 days no matter how long it really took.
/// Packets that predate the stamps, or carry only one, keep the
/// `closed_on - opened_on` date arithmetic. Mirrors the SQL override's
/// `EXTRACT(EPOCH ...) / 86400.0` COALESCEd to the date form
/// (postgres.rs), pinned by tests/terminal_report_pg.rs.
fn cycle_days_sample(job: &Job) -> Option<f64> {
    let stamp = |key: &str| -> Option<chrono::DateTime<chrono::FixedOffset>> {
        chrono::DateTime::parse_from_rfc3339(job.metadata.get(key)?.as_str()?).ok()
    };
    if let (Some(opened), Some(closed)) = (stamp("opened_at"), stamp("closed_at"))
        && let Some(us) = (closed - opened).num_microseconds()
    {
        return Some(us as f64 / 86_400_000_000.0);
    }
    job.closed_on
        .map(|closed| (closed - job.opened_on).num_days() as f64)
}

/// Pure selection behind [`JobsRepository::newest_closed_job`]: the
/// closed packet with the greatest `closed_on`, then the greatest
/// `opened_on`. `jobs` arrives newest-opened first from `list_jobs`,
/// and a stable max keeps that order as the last tie-break.
pub fn newest_closed_from_jobs(jobs: Vec<Job>) -> Option<Job> {
    jobs.into_iter()
        .filter(|j| j.status == JobStatus::Closed)
        .fold(None, |best: Option<Job>, j| match best {
            Some(b) if (b.closed_on, b.opened_on) >= (j.closed_on, j.opened_on) => Some(b),
            _ => Some(j),
        })
}

/// Pure aggregation behind [`JobsRepository::workflow_terminal_report`]
/// — a function of the packets, so any adapter's answer is checkable
/// against it. Versions sort newest first.
pub fn terminal_report_from_jobs(
    jobs: &[Job],
    since: Option<chrono::NaiveDate>,
) -> Vec<VersionTerminalReport> {
    use std::collections::BTreeMap;

    struct Acc {
        total: i64,
        by_status: BTreeMap<String, i64>,
        outcomes: BTreeMap<String, i64>,
        closed_without_outcome: i64,
        cycle_days: Vec<f64>,
    }

    // Cohort key: (pinned version, experiment_arm stamp). The arm is
    // the second axis so a BTreeMap's reverse iteration yields
    // version-desc, and within a version the stamped cohorts before
    // the unstamped bystanders (`None` sorts below `Some` and last
    // after `.rev()`) — matching the Postgres override's
    // `ORDER BY workflow_version DESC, arm DESC NULLS LAST`.
    let mut per_version: BTreeMap<(i32, Option<String>), Acc> = BTreeMap::new();
    for job in jobs {
        if let Some(since) = since
            && job.opened_on < since
        {
            continue;
        }
        let arm = job
            .metadata
            .get(crate::experiments::ARM_KEY)
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        let acc = per_version
            .entry((job.workflow_version, arm))
            .or_insert(Acc {
                total: 0,
                by_status: BTreeMap::new(),
                outcomes: BTreeMap::new(),
                closed_without_outcome: 0,
                cycle_days: Vec::new(),
            });
        acc.total += 1;
        *acc.by_status.entry(job_status_key(job.status)).or_insert(0) += 1;
        if job.status == JobStatus::Closed {
            match outcome_key(&job.metadata) {
                Some(outcome) => *acc.outcomes.entry(outcome).or_insert(0) += 1,
                None => acc.closed_without_outcome += 1,
            }
            if let Some(days) = cycle_days_sample(job) {
                acc.cycle_days.push(days);
            }
        }
    }

    per_version
        .into_iter()
        .rev()
        .map(|((version, arm), mut acc)| {
            acc.cycle_days
                .sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            VersionTerminalReport {
                version,
                arm,
                total: acc.total,
                by_status: acc.by_status,
                outcomes: acc.outcomes,
                closed_without_outcome: acc.closed_without_outcome,
                cycle_time_days: CycleTimeDays {
                    samples: acc.cycle_days.len() as i64,
                    median: percentile_cont(&acc.cycle_days, 0.5),
                    p90: percentile_cont(&acc.cycle_days, 0.9),
                },
            }
        })
        .collect()
}

/// One open, workable step surfaced to an executor's "My Day" pull
/// query — the step plus the minimum Job context the caller needs to
/// act on it without a second fetch. Returned by
/// [`JobsRepository::list_assignments`]; consumed by the SPA My Day
/// surface and the sim's workforce loop.
#[derive(Debug, Clone, Serialize)]
pub struct AssignmentRow {
    pub job_id: JobId,
    /// The envelope's identity, so a queue lens can name the packet
    /// without a second fetch.
    pub job_title: String,
    pub due_on: Option<chrono::NaiveDate>,
    /// The day the packet was admitted, so a personal queue can say
    /// how long each step has waited without a second fetch — the
    /// same argument as `job_title`. `boss orient`'s MY WORK section
    /// is the first reader (65a89769: 25 ready steps sat on the
    /// agent's alias unseen, and a list with no age hides which of
    /// them has been waiting a week).
    pub opened_on: chrono::NaiveDate,
    pub workflow: String,
    /// The protocol version this packet was admitted under. Rides on
    /// the row so an executor can resolve the step's spec (its
    /// spec-authored `duration_hours`, for one) against the exact
    /// Workflow row the Job is pinned to, without a second fetch.
    pub workflow_version: i32,
    pub subject_kind: String,
    pub subject_id: String,
    pub priority: Priority,
    /// The Job's admission-fixed partition, and its tags. A
    /// projection, not the Job — but a queue lens renders a packet
    /// card from the row alone, and a simulated packet has to look
    /// simulated in a personal queue exactly as it does in the yard.
    /// On the wire this is `partition` plus the legacy `simulated`
    /// bool (derived as not-real — `boss_core::partition::wire`), so
    /// the sim workforce's fail-closed read of the row keeps working
    /// and a shadow packet reads as not-real to it.
    /// `tags` rides along for the same reason: the shared card
    /// predicate falls back to a `sim` / `simulated` / `synthetic` tag
    /// for packets that predate the column (there was no backfill), so
    /// without it the two lenses would disagree on the same packet.
    #[serde(flatten, with = "boss_core::partition::wire")]
    pub partition: Partition,
    pub tags: Vec<String>,
    /// How many red trains have released this car — the conductor's
    /// `red_trains` stamp on the job's metadata, absent = 0. The row
    /// carries the packet's identity and no metadata, so until
    /// d6e53a35 (2026-09-14) a builder's own struck car read clean on
    /// their My Day while the yard drew the same car struck — and the
    /// builder is the one who can act on a strike before the next red
    /// holds the car out. `default` so a row from an older server reads
    /// back as 0 rather than failing to parse, as [`crate::yard::DockCar`]
    /// does.
    #[serde(default)]
    pub red_trains: u32,
    /// Effective company outcome for backlog rows. Omitted for other
    /// kinds and optional when reading a row from an older server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub company_outcome: Option<String>,
    /// Validated recovery facts only; no packet metadata or authority.
    pub recovery_window: Option<crate::recovery_hold::Observation>,
    /// The current packet block as a short blocker id and optional step slug.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_on: Option<String>,
    /// A backlog item's standing deferral in a few words
    /// ([`crate::block::deferred`]): the pulls pass over it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferred: Option<String>,
    pub step: Step,
}

impl AssignmentRow {
    /// The row for `step` on `job` — the one place the envelope's
    /// context is copied onto a queue row.
    pub fn of(job: &Job, step: Step) -> Self {
        AssignmentRow {
            job_id: job.id,
            job_title: job.title.clone(),
            due_on: job.due_on,
            opened_on: job.opened_on,
            workflow: job.kind.clone(),
            workflow_version: job.workflow_version,
            subject_kind: boss_core::primitives::Subject::kind(&job.subject).to_string(),
            subject_id: boss_core::primitives::Subject::id(&job.subject).to_string(),
            priority: job.priority,
            partition: job.partition,
            tags: job.tags.clone(),
            red_trains: crate::yard::red_trains_of(&job.metadata),
            company_outcome: crate::company_outcome::assignment_tag(
                &job.kind,
                job.metadata.get(crate::company_outcome::KEY),
            ),
            recovery_window: crate::recovery_hold::observation(&job.metadata),
            blocked_on: crate::block::describe(&job.metadata),
            deferred: crate::block::deferred(&job.kind, crate::block::hurries(job), &job.metadata),
            step,
        }
    }
}

/// One outstanding obligation — a `ready` or `active` step on an
/// `open` packet — and the instant it has been waiting since. The row
/// type of the queue-age lens (`GET /api/jobs/queue-age`, packet
/// 2a0b034e).
///
/// A LENS, NOT A FIELD. The wait instant lives one layer below the
/// domain types (`steps.became_ready_at` / `steps.updated_at` in
/// Postgres; the write-instant maps in the in-memory adapter), and
/// hoisting timestamps onto `Job` / `Step` was measured at a
/// 97-struct-literal-site mechanical change to Tier-1 core — so the
/// lens returns its own shape and the domain types stay untouched,
/// the same trade [`VersionTerminalReport`] made.
///
/// `since` semantics, stated rather than implied: when the projection
/// recorded the ready flip (`became_ready_at`, written once, never
/// moved by later writes) `exact` is `true` and `since` IS the moment
/// the step became an obligation. For rows that predate the stamp,
/// `since` falls back to `updated_at` and `exact` is `false`: any
/// write bumps `updated_at` — annotating a packet is enough
/// (2a77e5fc) — so `now - since` is then a LOWER BOUND on the wait.
/// A lower bound still sorts a queue by staleness; it just may
/// under-report, never over-report, a labelled direction.
#[derive(Debug, Clone, Serialize)]
pub struct QueueAgeRow {
    pub job_id: JobId,
    /// Protocol + title, so a reader can name the packet without a
    /// second fetch — a bare UUID is not an answer.
    pub job_kind: String,
    pub job_title: String,
    pub step_id: StepId,
    pub spec_slug: Option<String>,
    pub step_title: String,
    pub status: StepStatus,
    pub assignee_id: Option<String>,
    /// Rides along for the same reason it rides on [`AssignmentRow`]:
    /// a simulated packet has to look simulated in every lens.
    #[serde(flatten, with = "boss_core::partition::wire")]
    pub partition: Partition,
    /// The instant this obligation has been waiting since.
    pub since: DateTime<Utc>,
    /// `true` when `since` is the recorded ready-flip instant;
    /// `false` when it is the `updated_at` lower bound.
    pub exact: bool,
}

/// A machine BOSS runs on, as the estate registry declares it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct EstateNode {
    pub id: String,
    pub label: String,
    pub address: String,
    /// The PRIMARY role — what the estate page keys on (`bastion` is
    /// the jump host). One value, from `nodes.role`.
    pub role: String,
    /// Every role the node DECLARES, sorted — Classes of `node` joined
    /// through `node_roles` (202609120300). The set a managed host
    /// derives its unit roster from; empty when the node declares
    /// nothing, which the converge reads as "install every row".
    #[serde(default)]
    pub roles: Vec<String>,
    pub cpu: Option<i32>,
    pub memory_gb: Option<i32>,
    pub disk_gb: Option<i32>,
    pub notes: Option<String>,
    /// Retired machines stay readable so history resolves, exactly as
    /// retired subject kinds do.
    pub retired: bool,
    /// The physical drives the node DECLARES (backlog ba0b7308), empty
    /// when it declares none.
    #[serde(default)]
    pub disks: Vec<EstateDisk>,
}

/// One physical drive of a node, as the tree declares it (backlog
/// ba0b7308; design f29798c0 §7). On 2026-10-29 the drive CLASS was the
/// whole diagnosis of the WAL stalls — DRAM-less OEM client NVMe under
/// etcd and the database — and the registry knew each node's disk size
/// and nothing about what the disk was, so the models were read five
/// times through `talos-get <node> disks` and copied into a packet.
///
/// `model` is the Talos `disks` resource's `spec.model`, `size_bytes`
/// its `spec.size`, copied from that reading rather than rounded. Never
/// a kernel name: the forge's devices renumbered when a disk was added
/// (2026-09-21). No serial: the tree is published to the public mirror.
/// Latency is a measurement and rides the log (`talos-read-diskstats`),
/// so a key the shape does not name is refused.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EstateDisk {
    pub model: String,
    pub size_bytes: i64,
}

/// A machine as the tree DECLARES it (`[[node]]` in
/// infra/estate/estate.toml) and as `POST /api/estate/nodes/batch`
/// takes it — the columns 144-estate-subjects.sql gave `nodes`, plus
/// the roles 202609120300 gave `node_roles`. Declared capacity only:
/// free space now is an observation and rides the log.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EstateNodeInput {
    pub id: String,
    pub label: String,
    pub address: String,
    /// The PRIMARY role (`talos-control-plane`, `talos-worker`,
    /// `forge`, `bastion`) — what the estate page keys on and the
    /// comparison selects on (`talos-*` participates in the cluster
    /// compare).
    pub role: String,
    /// Every role the node declares — Classes of `node`, so an
    /// undeclared code is refused by the schema's FK, never invented.
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub cpu: Option<i32>,
    #[serde(default)]
    pub memory_gb: Option<i32>,
    #[serde(default)]
    pub disk_gb: Option<i32>,
    #[serde(default)]
    pub notes: Option<String>,
    /// The node's physical drives. `None` keeps what a kept node has;
    /// an explicit list refreshes it, as `disk_gb` does. Left out of the
    /// serialized form when `None`, so a declaration that names no disks
    /// writes the same fact it did before the field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disks: Option<Vec<EstateDisk>>,
}

/// Shape validation for the estate file and HTTP declaration door.
/// The disk-capacity guard also runs at both adapters before any write.
pub fn validate_estate_node(n: &EstateNodeInput) -> Result<(), String> {
    let slug = |field: &str, v: &str| -> Result<(), String> {
        if v.is_empty() {
            return Err(format!("node {}: {field} is required", n.id));
        }
        if !v
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            return Err(format!(
                "node {}: {field} `{v}` is not kebab-case (lowercase, digits, hyphens)",
                n.id
            ));
        }
        Ok(())
    };
    if n.id.is_empty() {
        return Err("a node needs an id (e.g. cp-1)".into());
    }
    slug("id", &n.id)?;
    slug("role", &n.role)?;
    validate_estate_disk_capacity(n)?;
    for r in &n.roles {
        slug("roles entry", r)?;
    }
    for (field, v) in [("label", &n.label), ("address", &n.address)] {
        if v.trim().is_empty() {
            return Err(format!("node {}: {field} is required", n.id));
        }
    }
    Ok(())
}

/// The disk guard both adapters run before any write: declared capacity,
/// and each declared drive (backlog ba0b7308), so a bad entry refuses the
/// whole batch rather than landing half of it.
pub(crate) fn validate_estate_disk_capacity(n: &EstateNodeInput) -> Result<(), String> {
    if n.disk_gb.is_some_and(|disk| disk <= 0) {
        return Err(format!(
            "node {}: disk_gb must be positive when supplied",
            n.id
        ));
    }
    for d in n.disks.iter().flatten() {
        if d.model.trim().is_empty() {
            return Err(format!(
                "node {}: a declared disk needs its model (spec.model of the Talos disks resource)",
                n.id
            ));
        }
        if d.size_bytes <= 0 {
            return Err(format!(
                "node {}: disk {} must declare a positive size_bytes, got {}",
                n.id, d.model, d.size_bytes
            ));
        }
    }
    Ok(())
}

/// What `POST /api/estate/nodes/batch` takes.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EstateNodeBatch {
    pub nodes: Vec<EstateNodeInput>,
}

/// The file and every batch path share one identity rule. Conflicting
/// duplicates would otherwise change capacity back and forth on retry.
pub fn validate_estate_node_ids(nodes: &[EstateNodeInput]) -> Result<(), String> {
    let mut seen = std::collections::BTreeSet::new();
    for node in nodes {
        if !seen.insert(&node.id) {
            return Err(format!("node {} is declared twice", node.id));
        }
    }
    Ok(())
}

/// What a declaration did: nodes received, nodes inserted, distinct
/// kept nodes whose explicit disk capacity or declared disks changed
/// (a node counts once whichever changed), and roles
/// inserted (a role landed on a node already there counts here — the
/// forge gained `cluster-operator` after its row existed).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EstateBatchOutcome {
    pub received: usize,
    pub inserted: usize,
    #[serde(default)]
    pub updated: usize,
    pub roles_inserted: usize,
}

/// Only an explicit disk declaration refreshes a kept node. Other
/// fields retain their existing ownership; omission never clears one.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct EstateDiskChange {
    pub before: Option<i32>,
    pub after: i32,
}

pub(crate) fn estate_disk_change(
    before: Option<i32>,
    declared: Option<i32>,
) -> Option<EstateDiskChange> {
    declared
        .filter(|after| Some(*after) != before)
        .map(|after| EstateDiskChange { before, after })
}

/// A declared disk list that differs from the kept one, with both sides
/// (backlog ba0b7308). As with `disk_gb`, only an explicit list refreshes
/// a kept node; an omitted one never clears it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct EstateDisksChange {
    pub before: Vec<EstateDisk>,
    pub after: Vec<EstateDisk>,
}

pub(crate) fn estate_disks_change(
    before: &[EstateDisk],
    declared: Option<&Vec<EstateDisk>>,
) -> Option<EstateDisksChange> {
    declared
        .filter(|after| after.as_slice() != before)
        .map(|after| EstateDisksChange {
            before: before.to_vec(),
            after: after.clone(),
        })
}

/// Which rows of one event kind [`JobsRepository::recent_events_by_kind`]
/// reads: an exact payload `scope`, and a half-open `[since, until)`
/// window on the event's timestamp — every filter applied where the
/// limit is. All absent reads the whole kind.
///
/// `latest_per` names a top-level payload key: set, the window answers
/// only the NEWEST row of each distinct value of that key (a row
/// without the key is one group of its own), grouped inside the window
/// and before the limit, and the page's `total` counts GROUPS. Backlog
/// 725532ab: `scope=host` still let forge's fifteen-minute rows spend
/// the whole page, so boss-gcp's daily comparison was unreadable about
/// half of every day; "the newest word from each host" is a question
/// about hosts, and only a read that groups by host answers it whole.
/// `latest_per=host` groups by the row's host exactly as `host` below
/// selects it — an observation by its first node — because grouping
/// by the bare key put every observation in the one NULL group and
/// answered one row for a two-host estate (4579f9b5).
///
/// `host` selects ONE host's series: a row whose payload `host` is it,
/// or — for a row with no `host` stamp, which every observation is
/// (4579f9b5) — whose first node's `id` is it, the identity
/// compare_host stamps a comparison from. Backlog 111996f5: the estate
/// alarm needs a daily host's last THREE comparisons, which neither the
/// scope (forge's fifteen-minute rows spend the page) nor `latest_per`
/// (one row per host) can answer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventWindow {
    pub scope: Option<String>,
    pub host: Option<String>,
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    pub latest_per: Option<String>,
}

/// One page of an event series, newest first, as the raw rows
/// `{event_id, timestamp, source, kind, payload}`, and how many rows
/// its WINDOW holds — so `rows.len() < total` says there is more.
#[derive(Debug, Clone, PartialEq)]
pub struct EventPage {
    pub rows: Vec<serde_json::Value>,
    pub total: i64,
}

/// The fact one declaration leaves: `node.declared`, once per node the
/// batch changed (its row inserted, a role landed, its disk capacity or
/// its declared disks changed), carrying the request, explicit `landed`
/// fields and `declared_by`. Older role-only facts carry requested fields
/// that did NOT land; never infer an update from those request fields.
pub const NODE_DECLARED: &str = "node.declared";

pub fn node_declared_event(
    stamp: &boss_core::publisher::EventStamp,
    node: &EstateNodeInput,
    inserted: bool,
    roles_inserted: &[String],
) -> Result<boss_core::event::Event, JobsError> {
    node_declared_event_with_disk(stamp, node, inserted, roles_inserted, None, None)
}

pub(crate) fn node_declared_event_with_disk(
    stamp: &boss_core::publisher::EventStamp,
    node: &EstateNodeInput,
    inserted: bool,
    roles_inserted: &[String],
    disk: Option<&EstateDiskChange>,
    disks: Option<&EstateDisksChange>,
) -> Result<boss_core::event::Event, JobsError> {
    let mut payload = serde_json::to_value(node).map_err(|e| JobsError::Storage(e.to_string()))?;
    if let serde_json::Value::Object(map) = &mut payload {
        map.insert(
            "declared_by".to_string(),
            serde_json::Value::String(stamp.actor().to_string()),
        );
        let mut landed = serde_json::json!({ "node": inserted, "roles": roles_inserted });
        if let Some(disk) = disk {
            landed["disk_gb"] =
                serde_json::to_value(disk).map_err(|e| JobsError::Storage(e.to_string()))?;
        }
        if let Some(disks) = disks {
            landed["disks"] =
                serde_json::to_value(disks).map_err(|e| JobsError::Storage(e.to_string()))?;
        }
        map.insert("landed".to_string(), landed);
    }
    Ok(stamp.event(NODE_DECLARED, payload))
}

/// The page [`JobsRepository::open_packets`] takes of the list at a time.
const OPEN_PACKETS_PAGE: i64 = 1000;

/// Persistence port for jobs and steps.
///
/// **Timestamp threading.** The four mutation methods come in two
/// flavors: a convenience overload (`create_job(&job)`) that stamps
/// `Utc::now()` server-side, and an `_at` variant
/// (`create_job_at(&job, now, events)`) that takes an explicit
/// timestamp. Handlers use the `_at` form so the projection write
/// and the audit_log event share one timestamp — required for the
/// audit_log → projection rebuild path to reproduce `created_at` /
/// `updated_at` exactly. See `docs/design/projection-rebuilders.md`.
///
/// **OUTBOX (phase 2) — events ride the write.** Every `_at` mutation
/// takes `events: &[boss_core::event::Event]` — the pre-built state
/// event(s) + marker event(s) describing the mutation — and records
/// them on the transactional outbox INSIDE the write transaction
/// (`boss_events::outbox::record_event_in_tx`); boss-event-relay
/// delivers to audit_log + NATS post-commit. The HANDLER keeps the
/// event-derivation logic (status-transition markers, `step.done` /
/// `step.ready` dispatcher signals, actor stamping); the adapter
/// guarantees fact + events commit or fail together. Creation paths
/// (`create_job_with_steps_at`, `add_step_at`) are ON CONFLICT DO
/// NOTHING replay-tolerant — their events record ONLY when the insert
/// actually inserted, so a replayed create records nothing (before,
/// every replay published duplicate created events). The convenience
/// overloads pass no events (test-path ergonomics).
#[async_trait]
pub trait JobsRepository: Send + Sync {
    /// Commit a resolved station acceptance after its route has been authorized.
    ///
    /// The caller retains one push ID for retries of the same acceptance.
    /// An active station without a declaration has no frame to write. The
    /// activation edge must wait for frame-aware completion and routing.
    async fn admit_station_frame_at(
        &self,
        _job: &JobId,
        _station_id: &str,
        _push_id: uuid::Uuid,
        _stamp: &boss_core::publisher::EventStamp,
    ) -> Result<Option<crate::station_frames::FramePushed>, JobsError> {
        Err(JobsError::Storage(
            "station frame admission is unsupported by this adapter".into(),
        ))
    }

    /// RETURN the packet's open station frame once `terminal_step_id`, a
    /// completed terminal of that frame's pinned protocol, has completed
    /// (backlog 074cb7c8, design ac03ddee D4). In one transaction: the
    /// frame's other open steps are skipped, the pinned protocol's return
    /// contract judges the pop (`station_returns::plan_frame_return`), and
    /// the skips' events and the pop are staged together, so a refusal
    /// leaves the frame exactly as it was.
    ///
    /// The parent station's live route for the outcome is applied in the
    /// same transaction: a child station is admitted, and a `return` row
    /// returns the parent's own frame when its terminal asks for nothing
    /// more (design a46cd727). Otherwise the packet stands at the parent,
    /// and the completed terminal names why (`held_for_parent_route`).
    ///
    /// `Ok(None)` when the step is no terminal of any frame on the packet.
    /// A retry for the terminal a frame already returned through reads
    /// that pop and writes nothing; another terminal of a returned frame,
    /// or an outer frame while one admitted after it is open, is refused.
    /// An adapter that cannot admit frames holds none, so it answers
    /// `Ok(None)`.
    async fn return_station_frame_at(
        &self,
        _job: &JobId,
        _terminal_step_id: StepId,
        _stamp: &boss_core::publisher::EventStamp,
    ) -> Result<Option<crate::station_frames::FramePopped>, JobsError> {
        Ok(None)
    }

    /// The packet's station frames, replayed from its frame events in
    /// admission order, returned ones included — the stack the frame
    /// writers judge, read in one snapshot. The step door's frame
    /// readiness pass reads it (backlog e922df39). An adapter that cannot
    /// admit frames holds none, so it answers an empty stack, exactly as
    /// its `return_station_frame_at` answers `None`.
    async fn station_frames(
        &self,
        _job: &JobId,
    ) -> Result<Vec<crate::station_frames::StationFrame>, JobsError> {
        Ok(Vec::new())
    }

    /// The open packets standing at `parent` because a child returned
    /// there and no route moved them on: the pop read no live route set
    /// for the parent, or one with no row for its outcome (design
    /// a46cd727 points 3 and 4). A route publication moves none of them;
    /// its answer names them, read after it commits. At most
    /// `station_frames::STANDING_READ_BOUND` candidates are read, and
    /// `read_whole` says whether that was all of them. An adapter that
    /// cannot admit frames holds none, so it answers none, read whole,
    /// as its `station_frames` answers an empty stack.
    async fn standing_without_route(
        &self,
        _parent: &str,
    ) -> Result<crate::station_frames::StandingAtParent, JobsError> {
        Ok(crate::station_frames::StandingAtParent {
            read_whole: true,
            ..Default::default()
        })
    }

    /// HAND A PACKET TO A STATION (074cb7c8): `step`, a ready
    /// `at-station` step, hands its packet to the station it names. In
    /// one transaction the station's frame is admitted under a push id
    /// derived from the step (`hand_off_push_id`) and the step goes
    /// active, recording `frame_id` and `station`; a retry answers the
    /// recorded frame and writes nothing. A station that cannot take it
    /// (no `admits_with`, a declared trust boundary, retired, or an
    /// admission refusal) answers `Refused`, recorded on the step as
    /// `admission_refused`, and the step stays ready.
    async fn hand_off_to_station_at(
        &self,
        _job: &JobId,
        _step: StepId,
        _stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::station_frames::HandOff, JobsError> {
        Err(JobsError::Storage(
            "a station hand-off is unsupported by this adapter".into(),
        ))
    }

    /// Read the active row and the newest bounded page in one snapshot.
    /// The optional cursor bounds the history page, independently of the active row.
    async fn operating_rule_lineage(
        &self,
        _name: &str,
        _before: Option<i32>,
    ) -> Result<crate::rule_lineage::OperatingRuleLineage, JobsError> {
        Err(JobsError::Storage(
            "operating-rule registry unavailable".into(),
        ))
    }

    /// Complete current reservation ledger, or an explicit unavailable result.
    /// Adapters must read the same facts as their claim writer in one snapshot.
    /// A selector absent from the active station tree in that snapshot returns
    /// `InvalidCapacityStation`.
    async fn resource_occupancy(
        &self,
        _station: Option<&str>,
    ) -> Result<crate::resource_occupancy::Reading, JobsError> {
        Err(JobsError::Storage(
            "current reservation ledger read unsupported".into(),
        ))
    }

    /// Read the station line and pool ledger for a prospective run.
    /// This does not reserve resources or record a wait.
    async fn observe_dispatch_demands(
        &self,
        _bill: &crate::resources::ResourceBill,
        _metadata: &serde_json::Value,
        _holder: &str,
        _station: Option<&str>,
    ) -> Result<Vec<crate::flow_resources::Demand>, JobsError> {
        Err(JobsError::Storage(
            "dispatch capacity read unsupported".into(),
        ))
    }
    async fn bind_resource_identity_at(
        &self,
        _step: &StepId,
        _actor: &str,
        _binding: &crate::resource_leases::IdentityBinding,
        _stamp: &boss_core::publisher::EventStamp,
    ) -> Result<(), JobsError> {
        Err(JobsError::Storage(
            "resource identity binding unsupported".into(),
        ))
    }
    /// Expire up to `limit` (1..=`MAX_SWEEP`) active claims whose lease
    /// lapsed at `stamp.timestamp`: FLOW is released, STOCK becomes an
    /// obligation its reclaimer discharges. Called by
    /// `POST /api/jobs/resource-leases/sweep`, which the dispatcher's
    /// `resource-leases-are-swept-every-five-minutes` rule fires (backlog
    /// 3aeaf08c, once qualified physical return landed in car 2c, #1546).
    /// The stamp signs every expiry, but each expiry is recorded under
    /// its own packet's admission partition, never the stamp's.
    async fn sweep_resource_leases_at(
        &self,
        _stamp: &boss_core::publisher::EventStamp,
        _limit: usize,
    ) -> Result<crate::resource_leases::SweepResult, JobsError> {
        Err(JobsError::Storage(
            "resource lease sweep unsupported".into(),
        ))
    }
    async fn stock_obligations(
        &self,
        _acquisition: uuid::Uuid,
    ) -> Result<Vec<crate::resource_leases::StockObligation>, JobsError> {
        Err(JobsError::Storage("stock obligations unsupported".into()))
    }
    /// The READY steps of live (not closed or cancelled) packets whose
    /// `metadata.waiting_on` names `pool` — the claim door's own reading
    /// of a live packet — as the pool's line, unordered; one pure function
    /// orders it for every adapter (`flow_resources::line`, backlog
    /// 587f395a). An adapter that cannot read it says so, never an empty
    /// line.
    async fn resource_waiting_rows(
        &self,
        _pool: &str,
    ) -> Result<Vec<crate::flow_resources::WaitingRow>, JobsError> {
        Err(JobsError::Storage(
            "resource waiting line unsupported".into(),
        ))
    }
    /// Exact historical declaration for an obligation, never the newest pool.
    async fn resource_pool_version(
        &self,
        _name: &str,
        _version: i32,
    ) -> Result<Option<crate::pools::PoolSpec>, JobsError> {
        Err(JobsError::Storage(
            "pinned resource pool read unsupported".into(),
        ))
    }
    /// Every ACTIVE pool row, name-ordered — what the station tree read
    /// serves beside the stations that hold from them (T5 of design
    /// 4b27a65a, backlog 3f58c823). An adapter that cannot say is an
    /// error, which the read names, never an empty list.
    async fn active_resource_pools(&self) -> Result<Vec<crate::pools::PoolSpec>, JobsError> {
        Err(JobsError::Storage(
            "active resource pool list unsupported".into(),
        ))
    }
    /// Whether a pool named `name` has an ACTIVE version now — the claim
    /// door's evidence that a robot's recorded model class is a declared
    /// one (`robots:<class>`; T2d, backlog 06d8988b). An adapter that
    /// cannot say is an error, never a `false` and never a `true`.
    async fn resource_pool_is_active(&self, _name: &str) -> Result<bool, JobsError> {
        Err(JobsError::Storage(
            "active resource pool read unsupported".into(),
        ))
    }
    async fn discharge_stock_at(
        &self,
        _acquisition: uuid::Uuid,
        _pool: &str,
        _actor: &str,
        _evidence: uuid::Uuid,
        _verifier: &dyn crate::resource_leases::ResourceReturnVerifier,
        _stamp: &boss_core::publisher::EventStamp,
    ) -> Result<(), JobsError> {
        Err(JobsError::Storage("stock discharge unsupported".into()))
    }
    // ----- Jobs -----

    async fn create_job(&self, job: &Job) -> Result<(), JobsError> {
        self.create_job_at(job, Utc::now(), &[]).await
    }

    /// A job with no steps of its own — every test that builds a bare
    /// job. (The HTTP `?materialize_steps=false` opt-out, whose sim
    /// caller posted its own steps afterwards, is refused since
    /// afbf4f73.) The one-transaction contract is
    /// [`JobsRepository::create_job_with_steps_at`]'s; this is that
    /// call with nothing to add.
    async fn create_job_at(
        &self,
        job: &Job,
        now: DateTime<Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        self.create_job_with_steps_at(job, &[], now, events, &[])
            .await
            .map(|_| ())
    }

    /// Admit a job WITH its materialized steps: the job row, every
    /// step row, the caller's job events and one STEP_CREATED per
    /// step commit in ONE transaction, or none of them do.
    /// A new audited graph requires exactly one matching JOB_CREATED.
    /// Its missing `opened_at` and the row's are normalized from this
    /// call's trusted `now` (or the explicit row stamp), before any write;
    /// contradictory or malformed birth facts refuse the whole graph.
    /// Existing ids remain no-ops, including legacy unknown instants.
    /// The bare convenience with all three lists empty is unchanged:
    /// no event or admission instant is invented for it (7d1f0662).
    ///
    /// This is the honest shape of admission (backlog f2ba226e). Until
    /// 2026-09-16 the handler committed the job through
    /// `create_job_at` and then wrote each step through `add_step_at`
    /// — ten transactions for a pr-train — warning on a failed step
    /// and answering 201 regardless. On a slow database (pr-train
    /// 06e5610f, 02:32Z) the client timed out, axum dropped the
    /// handler between step nine and step ten, and the terminal was
    /// never written: no error, a packet that could neither advance
    /// nor be cancelled, ninety minutes on the track. A dropped
    /// request now drops one open transaction, and the database
    /// rolls it back — the row a reader can see is always the whole
    /// graph.
    ///
    /// `step_events` is index-aligned with `steps` — one STEP_CREATED
    /// each, the event the rebuilder (`rebuild.rs`) reproduces the
    /// row from. A length mismatch is refused before any write: a
    /// short zip would record fewer events than rows and the replayed
    /// projection would hold fewer steps than the live one.
    ///
    /// THE JOB ROW DECIDES FOR THE WHOLE GRAPH (backlog 9d2af748). A job
    /// id that already names a packet inserts nothing — not the job,
    /// not one step, not one event — and answers
    /// [`Admission::AlreadyAdmitted`]. The guard was per row until then,
    /// and steps are materialized with fresh ids on every admission, so
    /// a second admission under one id hung a second copy of every step
    /// on the packet that existed. Two first admissions racing past the
    /// handler's existence check are ordered by the job row's unique
    /// index; the one that loses writes nothing. Pinned on both
    /// adapters: `a_packet_admitted_twice_under_one_id_exists_once`
    /// (in-memory, and the handler's answer) and
    /// `a_packet_is_created_whole_or_not_at_all_pg` (the race itself).
    /// Each step row is stamped with its plugin version by the rule
    /// [`JobsRepository::add_step_at`] states.
    ///
    /// A BIRTH-BY-JOB SUBJECT IS MINTED HERE, AND THAT IS
    /// ADAPTER-SCOPED (backlog 82448947). A subject kind whose
    /// SubjectKind row carries `metadata.birth = "job"` (`workflow`,
    /// `custom`) has no domain table: the job about it IS its birth
    /// record. The Postgres adapter mints its `subjects` identity row
    /// in the same transaction as the job insert, insert-if-absent;
    /// a domain kind, or a retired one, mints nothing. Pinned by
    /// `birth_by_workflows_pass_gate_and_create_mints_identity` in
    /// `tests/subject_existence_pg.rs`.
    ///
    /// The in-memory adapter does NOT implement this: it has no
    /// identity table to mint into, and this trait has no read of
    /// one, so the mint is invisible through the port and no port-level
    /// test can hold it — the Pg test is its only pin. What returns is
    /// the same either way. A new adapter that keeps subject
    /// identities must mint them here and say so.
    ///
    /// A DISCARDED VERSION ADMITS NOTHING (backlog ce8b7d66, part 4). A
    /// packet pinned to a Workflow `(kind, version)` a discard has spent
    /// is refused [`JobsError::VersionDiscarded`] and nothing is written.
    /// The admission is ORDERED against the discard, not merely checked
    /// beside it: the Pg adapter takes `FOR KEY SHARE` on the workflows
    /// row first thing in its transaction — the discard holds `FOR
    /// UPDATE` on it while it counts pins — and asks
    /// `workflow_discarded_versions` when the row is gone; the in-memory
    /// adapter checks its spent pairs under the lock the discard spends
    /// them under (`InMemoryWorkflows::with_packets`). A version no row
    /// and no discard names admits as before. Pinned on both adapters by
    /// `the_adapters_agree_on_the_workflow_registry_pg`, and the two
    /// interleavings by `a_packet_is_never_admitted_onto_a_discarded_version_pg`.
    async fn create_job_with_steps_at(
        &self,
        job: &Job,
        steps: &[Step],
        now: DateTime<Utc>,
        job_events: &[boss_core::event::Event],
        step_events: &[boss_core::event::Event],
    ) -> Result<Admission, JobsError>;

    /// Admit an open packet only if no open packet already has its job
    /// kind and subject ID (the identity of the publish guard, backlog
    /// 66304b06). A match suppresses the entire graph and outbox write
    /// and returns `None`. An existing packet under the requested ID
    /// retains ordinary admission's replay result.
    ///
    /// Competing calls to this operation serialize the guard and graph
    /// write for that identity. Ordinary admission does not take this
    /// fence. Callers must qualify the pinned rule, authorize admission,
    /// and put every competing producer through this operation before
    /// enabling a guarded filing. The repository does not grant access
    /// to matching packets.
    async fn create_job_if_no_open_subject_at(
        &self,
        _job: &Job,
        _steps: &[Step],
        _now: DateTime<Utc>,
        _job_events: &[boss_core::event::Event],
        _step_events: &[boss_core::event::Event],
    ) -> Result<Option<Admission>, JobsError> {
        Err(JobsError::Storage(
            "open-subject admission is unsupported by this adapter".into(),
        ))
    }

    async fn get_job(&self, id: &JobId) -> Result<Option<Job>, JobsError>;

    /// The packets `ids` name, in no particular order; an id that names
    /// no packet is simply absent from the answer, and a repeated id is
    /// one packet. The collection reads that cut their rows to a
    /// caller's scope judge every row's packet with it (backlog
    /// 046832d3). The default reads each one; the Postgres adapter
    /// overrides it with one `= ANY($1)` query.
    async fn get_jobs(&self, ids: &[JobId]) -> Result<Vec<Job>, JobsError> {
        let mut seen = std::collections::HashSet::with_capacity(ids.len());
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if !seen.insert(*id) {
                continue;
            }
            if let Some(job) = self.get_job(id).await? {
                out.push(job);
            }
        }
        Ok(out)
    }

    /// Resolve a lowercase hex id prefix to the ids it matches, capped
    /// at two — enough for the caller to tell none from one from many
    /// without scanning the whole table. The prefix is the canonical
    /// text form (`id::text`): lowercase, hyphenated, so a bare 8-char
    /// prefix and a hyphen-bearing longer one both match. The read
    /// handler owns the none→404 / one→200 / many→409 decision; the
    /// store only reports what matched.
    async fn resolve_job_id_prefix(&self, prefix: &str) -> Result<Vec<JobId>, JobsError>;

    /// A write with no read behind it: `read` is the status it writes.
    async fn update_job(&self, job: &Job) -> Result<(), JobsError> {
        self.update_job_at(job, job.status, Utc::now(), &[]).await
    }

    /// Replace the Job's row with `job`, recording `events` with it.
    /// `read` is the status the writer judged the row in.
    ///
    /// A compare-and-set on a FINISHED status: a row stored Closed or
    /// Cancelled keeps it, and a write whose `status` differs is refused
    /// as [`JobsError::TerminalJob`] with nothing written or recorded
    /// (backlog 570e72bd). A write that keeps the finished status (a
    /// retitle after the close) lands only when its writer READ the row
    /// finished: one that read it open and closes it has lost to a close
    /// that committed after its read, and written, its body would erase
    /// what that close stamped — the outcome — and record JOB_CLOSED a
    /// second time. That is refused the same way (backlog 29a7ea09: the
    /// job PUT's hand close, the one close site `close_job_at` did not
    /// take). The job PUT judged the row it read; only the store sees a
    /// close that committed after that read.
    async fn update_job_at(
        &self,
        job: &Job,
        read: JobStatus,
        now: DateTime<Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError>;

    /// Merge `patch`'s top-level keys into the Job's `metadata`,
    /// atomically, touching no envelope field. A `null` value REMOVES
    /// the key (the conductor's `overlay_metadata` convention); any
    /// other value replaces that key wholesale. Returns the post-merge
    /// Job.
    ///
    /// This is the server-side home of the read-modify-write every
    /// metadata-merging caller used to run client-side through the
    /// full-replacement job PUT — a race over the ENVELOPE: a packet
    /// closed (status + `metadata.outcome` stamped) between the GET
    /// and the PUT came back open with its outcome erased, on the
    /// system of record.
    ///
    /// Unlike the other `_at` mutations this takes the
    /// [`boss_core::publisher::EventStamp`] rather than pre-built
    /// events: the JOB_UPDATED payload is full
    /// row state (what the rebuild consumes), so it must be built from
    /// the POST-merge row, which only the adapter's transaction knows.
    /// Same precedent as the workflow registry's `publish_authored`
    /// recording WORKFLOW_PUBLISHED beside the row it describes. The
    /// stamp's `timestamp` is the write's timestamp.
    ///
    /// `judged_on`, when given, is the copy of the packet the caller
    /// judged this patch against: the merge lands only while the row's
    /// `status` and `metadata` are still that copy's, and otherwise
    /// refuses with [`JobsError::JobChanged`], writing and recording
    /// nothing (finding B of the review of car 06973644 — the door that
    /// asks Publish of a split put in force judged a row the merge
    /// never touched). `None` merges against the row as it stands,
    /// which is the whole contract for a caller whose decision does not
    /// read the other keys.
    async fn merge_job_metadata_at(
        &self,
        id: &JobId,
        patch: &serde_json::Map<String, serde_json::Value>,
        judged_on: Option<&Job>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<Job, JobsError>;

    /// Swap each named metadata value for the evidence reference to it
    /// (backlog 4f8783fb, design 6ab85352 point 5), in ONE write under
    /// the row's lock, recording the one
    /// [`crate::events::JOB_EVIDENCE_EXTERNALISED`] event in the same
    /// transaction. The row and its pinned workflow are read under that
    /// lock and judged by [`crate::externalise::prepare_for_door`]: each
    /// reference must hash equal to the value the row holds THEN, which
    /// is the guard against a concurrent writer, and a key it does not
    /// name keeps whatever that writer left. References already on the
    /// row move nothing and record nothing, so a retry is safe.
    async fn externalise_job_evidence_at(
        &self,
        id: &JobId,
        prepared: &std::collections::BTreeMap<String, serde_json::Value>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::externalise::Externalised, JobsError> {
        let _ = (id, prepared, stamp);
        Err(JobsError::Storage(
            "evidence externalisation is unsupported by this adapter".into(),
        ))
    }

    /// [`Self::update_job_at`] with `expect`, a precondition on the row's
    /// metadata judged under the same lock as the write
    /// ([`crate::step_metadata_write::metadata_still_reads`]): a row that
    /// no longer reads so is refused with [`JobsError::JobChanged`] and
    /// nothing is written or recorded. The job PUT sends the owed-proof
    /// payment it judged ([`crate::car::payment_as_read`]), so a payment,
    /// debt or erasure committed after its read is not undone by a
    /// whole-row save judged on the row before it (backlog 87fe090d). An
    /// adapter that cannot judge it refuses it, as the step door's
    /// guarded merge does.
    async fn update_job_expecting_at(
        &self,
        job: &Job,
        read: JobStatus,
        expect: Option<&serde_json::Map<String, serde_json::Value>>,
        now: DateTime<Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        if expect.is_some() {
            return Err(JobsError::Storage(
                "adapter cannot judge a metadata precondition under its write".into(),
            ));
        }
        self.update_job_at(job, read, now, events).await
    }

    /// [`Self::merge_job_metadata_at`] with `expect`, judged as
    /// [`Self::update_job_expecting_at`] judges it: narrower than
    /// `judged_on` on purpose, because a key it does not name may move
    /// freely under the merge (backlog 87fe090d).
    async fn merge_job_metadata_expecting_at(
        &self,
        id: &JobId,
        patch: &serde_json::Map<String, serde_json::Value>,
        judged_on: Option<&Job>,
        expect: Option<&serde_json::Map<String, serde_json::Value>>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<Job, JobsError> {
        if expect.is_some() {
            return Err(JobsError::Storage(
                "adapter cannot judge a metadata precondition under its write".into(),
            ));
        }
        self.merge_job_metadata_at(id, patch, judged_on, stamp)
            .await
    }

    /// Merge under the same guards while recording an additional fact in
    /// the same transaction as the post-merge JOB_UPDATED. An adapter that
    /// cannot stage the pair refuses before writing either record.
    async fn merge_job_metadata_with_event_at(
        &self,
        id: &JobId,
        patch: &serde_json::Map<String, serde_json::Value>,
        judged_on: Option<&Job>,
        expect: Option<&serde_json::Map<String, serde_json::Value>>,
        stamp: &boss_core::publisher::EventStamp,
        extra_event: Option<&boss_core::event::Event>,
    ) -> Result<Job, JobsError> {
        if extra_event.is_some() {
            return Err(JobsError::Storage(
                "adapter cannot stage an additional event with a metadata merge".into(),
            ));
        }
        self.merge_job_metadata_expecting_at(id, patch, judged_on, expect, stamp)
            .await
    }

    /// Set the Job's `priority` to `to` and append the move to its
    /// reserved `priority_changes` list ([`crate::priority`], backlog
    /// eb26059d), in ONE write under the row's lock, recording the
    /// JOB_UPDATED state event built from the post-write row. The
    /// record's `from` is the stored priority at write time and its
    /// `by` is the stamp's actor. A Closed or Cancelled row is refused
    /// with [`JobsError::TerminalJob`]; a row already at `to` writes and
    /// records nothing (`changed: false`). Touches no other envelope
    /// field and no other metadata key.
    async fn set_priority_at(
        &self,
        id: &JobId,
        to: boss_core::job::Priority,
        why: &str,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::priority::PriorityMove, JobsError> {
        let _ = (id, to, why, stamp);
        Err(JobsError::Storage(
            "the priority door is unsupported by this adapter".into(),
        ))
    }

    /// Judge `expected` under the same lock as the priority column and
    /// history append. A stale observation writes and records nothing,
    /// even when `to` is already stored. An adapter without this contract
    /// refuses a guarded move; it never downgrades it to the legacy write.
    async fn set_priority_expecting_at(
        &self,
        id: &JobId,
        to: boss_core::job::Priority,
        why: &str,
        expected: Option<&crate::priority::PriorityExpectation>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::priority::PriorityMove, JobsError> {
        if expected.is_some() {
            return Err(JobsError::Storage(
                "adapter cannot judge a priority precondition under its write".into(),
            ));
        }
        self.set_priority_at(id, to, why, stamp).await
    }

    /// The whole priority door (backlog 227e8b8a): the move
    /// [`Self::set_priority_expecting_at`] makes, plus the bundle parent
    /// the moved packet waits on, raised in the SAME write when
    /// [`crate::priority::parent_must_rise`] holds on both rows as they
    /// stand under the write's locks — to `to`, never lower than it was,
    /// with its own `priority_changes` record naming the member
    /// ([`crate::priority::parent_why`]) and its own JOB_UPDATED state
    /// event, partitioned as the parent's row. `expected` guards the
    /// member only.
    ///
    /// `parent` is the bundle parent the CALLER was authorised to raise
    /// (the door matched Update against the parent's row). A move whose
    /// parent must rise and is not the one named refuses whole with
    /// [`JobsError::JobChanged`] on the member: nothing is written on
    /// either row, and the caller re-reads and re-judges. Naming a
    /// parent obliges nothing: one that need not rise is not written.
    ///
    /// Locks are taken in ONE fixed order — by id, over every row the
    /// write may touch — so a member move cannot deadlock against a
    /// concurrent move of its parent. [`Self::set_priority_at`] and
    /// [`Self::set_priority_expecting_at`] are this call naming no parent.
    ///
    /// `over` is the excess the door judged when it let a machine's move
    /// into a full band (design fe4a08fc D3); the record carries it.
    async fn set_priority_raising_parent_at(
        &self,
        id: &JobId,
        to: boss_core::job::Priority,
        why: &str,
        expected: Option<&crate::priority::PriorityExpectation>,
        parent: Option<&JobId>,
        over: Option<&crate::priority::OverBound>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::priority::PriorityMove, JobsError> {
        if over.is_some() {
            return Err(JobsError::Storage(
                "adapter cannot record a move into a full band".into(),
            ));
        }
        if parent.is_some() {
            return Err(JobsError::Storage(
                "adapter cannot raise a bundle parent in a priority write".into(),
            ));
        }
        self.set_priority_expecting_at(id, to, why, expected, stamp)
            .await
    }

    /// Atomically test exact key presence/value, apply and retain the
    /// actor-bound idempotency receipt and full state event. A replay
    /// returns its ORIGINAL receipt even after the row moves.
    async fn conditional_job_metadata_at(
        &self,
        id: &JobId,
        command: &crate::conditional_metadata::Command,
        judged_on: Option<&Job>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::conditional_metadata::Receipt, JobsError> {
        self.conditional_job_metadata_decision_at(id, command, judged_on, stamp)
            .await
            .map(|outcome| outcome.receipt)
    }

    async fn conditional_job_metadata_receipt(
        &self,
        id: &JobId,
        actor: &str,
        command_id: uuid::Uuid,
    ) -> Result<Option<crate::conditional_metadata::Receipt>, JobsError> {
        let _ = (id, actor, command_id);
        Err(JobsError::Storage(
            "conditional metadata receipt lookup is unsupported by this adapter".into(),
        ))
    }

    /// Every conditional receipt this packet retains, every actor's, in no
    /// order: the history a gate attempt id is judged fresh against
    /// (backlog 0471152b).
    async fn conditional_job_metadata_receipts(
        &self,
        id: &JobId,
    ) -> Result<Vec<crate::conditional_metadata::Receipt>, JobsError> {
        let _ = id;
        Err(JobsError::Storage(
            "conditional metadata receipt history is unsupported by this adapter".into(),
        ))
    }

    /// Bounded receipts for one writer of a field. A page that reaches
    /// the limit is insufficient to establish a complete lineage.
    async fn conditional_field_receipts(
        &self,
        id: &JobId,
        actor: &str,
        field: &str,
        limit: i64,
    ) -> Result<Vec<crate::conditional_metadata::Receipt>, JobsError> {
        let _ = (id, actor, field, limit);
        Err(JobsError::Storage(
            "conditional field receipt history is unsupported by this adapter".into(),
        ))
    }

    async fn conditional_job_metadata_decision_at(
        &self,
        id: &JobId,
        command: &crate::conditional_metadata::Command,
        judged_on: Option<&Job>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::conditional_metadata::Outcome, JobsError> {
        let _ = (id, command, judged_on, stamp);
        Err(JobsError::Storage(
            "conditional metadata is unsupported by this adapter".into(),
        ))
    }

    /// Close the Job, writing ONLY the fields a close owns: `status`
    /// becomes `closed`, `closed_on` is set, and `owned`'s top-level
    /// keys (`closed_at`, and `outcome` when the close names one) merge
    /// into `metadata` against the row as it stands. Every other key
    /// and every other envelope field is left exactly as the row holds
    /// it at write time.
    ///
    /// It is also a compare-and-set on the status: only an OPEN row
    /// closes. A row already Closed (another closer won), Cancelled or
    /// Draft is left untouched and the answer is `Ok(None)` — nothing
    /// written, nothing recorded. `Some` carries the post-close row.
    ///
    /// WHY (backlog 29a7ea09): the two closers of a step write — the
    /// declared-terminal close and the all-steps-terminal catch-all —
    /// were each GET → mutate → whole-row `update_job_at`. Measured on
    /// car 6b23d135 at 2026-09-24T22:18:10Z: the terminal close wrote
    /// `outcome=disproved`, then the catch-all, holding a copy read
    /// before that write committed, wrote its whole row back and the
    /// outcome was gone. Any key another writer merged between a
    /// closer's read and its write was lost the same way, silently — a
    /// conservation break in the system of record.
    ///
    /// Records, in the same transaction, JOB_UPDATED built from the
    /// POST-close row (full row state, what the rebuild consumes, as
    /// `merge_job_metadata_at`'s is) and then whatever `markers` builds
    /// from that same row (the status-changed and closed markers).
    async fn close_job_at(
        &self,
        id: &JobId,
        closed_on: chrono::NaiveDate,
        owned: &serde_json::Map<String, serde_json::Value>,
        stamp: &boss_core::publisher::EventStamp,
        markers: &(dyn for<'j> Fn(&'j Job) -> Vec<boss_core::event::Event> + Send + Sync),
    ) -> Result<Option<Job>, JobsError>;

    /// Accept an evidence-only run's receipt in ONE transaction (backlog
    /// dd49f300, design a0951d90 Q1): `building` completes with result
    /// `evidence-only` and the `evidence-recorded` terminal completes
    /// carrying the receipt, with their events and the release of what
    /// `building` held, or nothing is written.
    ///
    /// Judged on rows no other writer can move before the commit: the
    /// exact parent claim, the run, its steps and its pinned protocol.
    /// Delivery evidence is counted AFTER the run's row is locked, and
    /// every write that links a packet to a run takes that row first
    /// (backlog ea0b576b), so no link can land between the
    /// count and the receipt. A source that did not answer refuses as
    /// `DeliveryUnread`; it is never read as no delivery. Once the receipt
    /// stands, every write that would make a car or gate-run name the run
    /// is refused [`JobsError::EvidenceLinkRefused`].
    ///
    /// The exact request again answers the receipt it was given, however
    /// the parent or the run has moved since. Another request for a run
    /// already accepted is a conflict. The parent is read and never
    /// written: its wait, holder and edge stand, and its return is a
    /// separate act (design a0951d90 Q2, Q3). The run stays open; its
    /// caller settles it as any completed terminal is settled.
    ///
    /// This judges no caller: whoever exposes it authenticates the actor
    /// in `stamp`. An adapter without it refuses.
    async fn accept_evidence_receipt_at(
        &self,
        request: &crate::agent_runs::evidence_only::AcceptanceRequest,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::agent_runs::evidence_only::Acceptance, JobsError> {
        let _ = (request, stamp);
        Err(JobsError::Storage(
            "evidence receipt acceptance is unsupported by this adapter".into(),
        ))
    }

    /// Close Review and open Release in one guarded commit. Both phase
    /// rows, the car's pin/head and the source verdict must still equal
    /// the snapshots the station judged. The receipt and outbox records
    /// commit with the pair. Replaying its run returns the same receipt.
    async fn transfer_car_review_at(
        &self,
        request: &crate::car_release::transfer_write::Request<'_>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<serde_json::Value, JobsError> {
        let _ = (request, stamp);
        Err(JobsError::Storage(
            "car review transfer is unsupported by this adapter".into(),
        ))
    }

    /// Admit a delayed rule's child under its intent's guard, in ONE
    /// transaction (backlog 84a010cb, car 3; design f1d66249): the
    /// intent's `due` step is decided and, when the guard holds, the
    /// child graph is created — the job row, every step row, their
    /// events and the decided `due` step with its events all commit
    /// together, or none of them do.
    ///
    /// The binding is the intent's immutable `envelope`, read under the
    /// intent's lock; the request's child must be the envelope's
    /// ([`crate::guarded_admission::preflight`]). Before the due
    /// instant, or once decided, nothing is written. The guard is judged
    /// ([`crate::guarded_admission::judge`]) on rows FENCED against their
    /// real writers until commit: the source job's row (the close and
    /// cancel doors lock it `FOR UPDATE`) and each named guard step's row
    /// (the step write door locks it `FOR UPDATE`). LOCK ORDER, shared
    /// with those writers: job rows first — the intent `FOR UPDATE`, the
    /// source and an existing child `FOR SHARE` — then the step-write
    /// reservation, then step rows: the intent's `due` step `FOR UPDATE`,
    /// the source's named steps `FOR SHARE`, then an existing child's
    /// steps `FOR SHARE`, each by id. A writer that committed first is
    /// SEEN (a locking read re-reads the newest row version); one that
    /// comes after waits for this commit.
    ///
    /// The exact requested child already under the envelope's id — its
    /// job row and its step graph, closed included — is reconciled, not
    /// admitted twice; a packet under that id that differs from it in
    /// any field admission compares, or in its step graph, is refused
    /// ([`crate::guarded_admission::reconciles`]) whatever the guard
    /// says, as is a child step carrying another job's id, and so is the
    /// exact child when the guard suppresses
    /// ([`crate::guarded_admission::decide`]). `due_events` builds the decided step's events from
    /// the row as written. The outcome steps and the intent's close
    /// follow through the ordinary step advance; this port does not
    /// write them, and it does not recheck policy — its caller does.
    async fn guarded_admission_at(
        &self,
        request: &crate::guarded_admission::Request,
        due_events: &(dyn for<'s> Fn(&'s Step) -> Vec<boss_core::event::Event> + Send + Sync),
    ) -> Result<crate::guarded_admission::Outcome, JobsError> {
        let _ = (request, due_events);
        Err(JobsError::Storage(
            "guarded admission is unsupported by this adapter".into(),
        ))
    }

    /// Translate a source packet into its successor in ONE transaction
    /// (design 429cf74a, backlog f375ae85): the source's rows and all of
    /// its steps are read under the adapter's write fence and judged by
    /// [`crate::packet_translation::decide`]; on `Translate` the
    /// successor graph is admitted (with the request's events), every
    /// step the decision moved is written with its `jobs.step.updated`,
    /// and the source is closed with its JOB_UPDATED and whatever
    /// `markers` builds from the closed row — all committed together, or
    /// nothing. A refusal or a replay writes nothing.
    ///
    /// The fence must hold off the step door and the close door for the
    /// whole decision, so an approval either commits first (and the
    /// basis refuses) or finds its step skipped (and its own version
    /// compare refuses). The in-memory and Pg adapters implement it;
    /// an adapter that does not is a refusal, never a fallback to
    /// separate writes. No HTTP door or live caller is enabled here.
    /// Both adapters refuse a new translation if source or successor has no recorded
    /// `opened_at` instant: its historical replay fallback would otherwise
    /// change that absence into a timestamp. It never guesses those instants;
    /// existing raw-admission repair is tracked separately (7d1f0662).
    /// `prepare_until` is the caller's original absolute preparation deadline,
    /// never part of the logical translation or its replay identity. Pg spends
    /// it across transaction acquisition, declarations, fences and writes,
    /// resetting SQL timeouts before dispatching COMMIT. COMMIT completion is
    /// not bounded by this deadline; an uncertain commit needs reconciliation.
    /// A returned [`crate::packet_translation::Error::NotWritten`] guarantees
    /// this call dispatched no COMMIT. It does not settle an earlier
    /// `CommitUnknown` for the same logical request: that original identity
    /// still requires reconciliation. An interrupted call with no answer
    /// proves neither result. No storage-error text establishes the phase.
    async fn translate_packet_at(
        &self,
        request: &crate::packet_translation::Request,
        stamp: &boss_core::publisher::EventStamp,
        prepare_until: tokio::time::Instant,
        markers: &(dyn for<'j> Fn(&'j Job) -> Vec<boss_core::event::Event> + Send + Sync),
    ) -> Result<crate::packet_translation::Outcome, crate::packet_translation::Error> {
        let _ = (request, stamp, prepare_until, markers);
        Err(crate::packet_translation::Error::NotWritten(
            JobsError::Storage("packet translation is unsupported by this adapter".into()),
        ))
    }

    /// Execute an immutable INTERNAL materialized translation command.
    /// The original actor-bound receipt is resolved under the same fence
    /// before judging a new write; exact replay returns historical state
    /// without facts or readiness wakes. A different command/actor over a
    /// legacy raw translation cannot adopt its partial witness.
    ///
    /// No HTTP admission/policy/field-writer equivalence is provided here.
    /// A future wire door must reconcile its original body before fresh
    /// materialization. Error phases and cancellation uncertainty are the
    /// same as `translate_packet_at`, including an earlier CommitUnknown
    /// remaining unsettled by this call's NotWritten.
    async fn translate_packet_command_at(
        &self,
        command: &crate::packet_translation::command::Command,
        stamp: &boss_core::publisher::EventStamp,
        prepare_until: tokio::time::Instant,
        markers: &(dyn for<'j> Fn(&'j Job) -> Vec<boss_core::event::Event> + Send + Sync),
    ) -> Result<crate::packet_translation::command::CommandOutcome, crate::packet_translation::Error>
    {
        let _ = (command, stamp, prepare_until, markers);
        Err(crate::packet_translation::Error::NotWritten(
            JobsError::Storage(
                "packet translation commands are unsupported by this adapter".into(),
            ),
        ))
    }

    /// Read an original command receipt; absence never establishes that
    /// an interrupted or earlier CommitUnknown call dispatched no write.
    async fn packet_translation_receipt(
        &self,
        source: &JobId,
        actor: &str,
        command_id: uuid::Uuid,
    ) -> Result<Option<crate::packet_translation::command::Receipt>, JobsError> {
        let _ = (source, actor, command_id);
        Err(JobsError::Storage(
            "packet translation receipt read is unsupported".into(),
        ))
    }

    /// Append one entry to the Job's reserved `corrections` list
    /// (`crate::corrections`, design 4105b020), atomically against the
    /// row as it stands, and return the post-append Job with the index
    /// the entry landed at. A non-list under the key, or a non-object
    /// metadata, folds to an empty list first.
    ///
    /// Append, never read-modify-write: two corrections landing at once
    /// must both survive, which a caller-side GET → push → PATCH cannot
    /// promise. Records, in the same transaction, JOB_UPDATED (full row
    /// state, what the rebuild consumes — so it must be built from the
    /// post-append row, as `merge_job_metadata_at`'s is) and
    /// STEP_CORRECTED naming the step (the entry's `step`) and index.
    async fn append_step_correction_at(
        &self,
        id: &JobId,
        entry: &serde_json::Value,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<(Job, usize), JobsError>;

    /// Append one entry to the Job's reserved `input_classifications`
    /// list (`crate::execution_inputs`, design e72dc7c9), atomically
    /// against the row as it stands, exactly as
    /// [`JobsRepository::append_step_correction_at`] appends a correction:
    /// two classifications landing at once both survive. Records, in the
    /// same transaction, JOB_UPDATED from the post-append row and
    /// JOB_INPUT_CLASSIFIED naming the index.
    async fn append_input_classification_at(
        &self,
        id: &JobId,
        entry: &serde_json::Value,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<(Job, usize), JobsError>;

    /// Every machine the estate declares, in byte order by primary role
    /// and node ID. Each machine's declared roles are also in byte order.
    ///
    /// Declaring a machine is a change to the TREE that converges
    /// (infra/estate/estate.toml), never a hand write: until backlog
    /// ee368d0c (2026-09-18) the tree's copy was a schema migration, so
    /// every fresh database — every OSS install — carried this LAN's
    /// nodes; now the launcher publishes the tree's declaration through
    /// `declare_estate_nodes` on every start. What was
    /// missing before either existed was any way to READ it: the tables
    /// had existed since 144-estate-subjects.sql and no service served
    /// them, so "what hardware is running" was unanswerable from inside
    /// BOSS and had to be re-derived by shelling into machines
    /// (59ef456a).
    ///
    /// DECLARED capacity, not observed. Free space now is a
    /// measurement with a timestamp and belongs on the log, which is
    /// what the `node` subject kind's own description says.
    async fn list_estate_nodes(&self) -> Result<Vec<EstateNode>, JobsError>;

    /// Land the tree's declaration: insert a `nodes` row and its
    /// `subjects` identity for each new id. On kept nodes, an explicit
    /// disk_gb refreshes declared disk capacity, and an explicit `disks`
    /// list the declared drives; None keeps either. Notes,
    /// cpu/memory, identity, address, primary role and retirement stay
    /// unchanged. There is no revision ordering: the last accepted
    /// explicit disk declaration wins. Also insert a
    /// `node_roles` row for each (node, role) pair not already there,
    /// on kept nodes too. One `node.declared` fact per node the batch
    /// changed, with an explicit before/after for a landed disk change,
    /// staged in the write's own transaction; none for a node
    /// it left alone. A role that is not a Class of `node` is refused
    /// by the schema's FK — the vocabulary stays registry data
    /// (202609120300).
    async fn declare_estate_nodes(
        &self,
        declared: &[EstateNodeInput],
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<EstateBatchOutcome, JobsError>;

    /// Recent recorded events of ONE exact kind, newest first, as the
    /// raw rows `{event_id, timestamp, source, kind, payload}`.
    ///
    /// The read half of `record_events`: the estate doors record
    /// observations and comparisons as events, and until this method
    /// existed those series were readable only through an in-pod
    /// port-forward to the events service — two proven arbiters were
    /// SATISFIED and unprobeable for exactly that reason (d471a8ce).
    /// Raw `Value` rows on purpose: the readers serve their instrument
    /// verbatim, and a port type per payload shape would be a second
    /// instrument.
    ///
    /// `scope`, when given, keeps only rows whose payload carries that
    /// exact top-level `scope` — and it is applied BEFORE `limit`, not
    /// after. One kind carries many series at different cadences: the
    /// estate observer records `kubernetes-nodes` every 15 minutes
    /// while `codebase` is recorded once a night. A limit taken across
    /// all of them is spent by whichever series ticks fastest, so the
    /// slow one is unreadable through the reader that is supposed to
    /// serve it — invisible by construction rather than by outage
    /// (measured 2026-09-02: the 50-row ceiling held 49
    /// `kubernetes-nodes` rows and 1 `host`, spanning half a day).
    /// This is the same rule `TailQuery::simulated` states in
    /// boss-events: a filter has to be where the LIMIT is applied, or
    /// it does not really filter.
    ///
    /// The window's `since` (inclusive) and `until` (exclusive) obey the
    /// same rule, in time rather than cadence (backlog bf362f25): a
    /// post-mortem thirty hours on could not reach the rows it needed
    /// through a reader that only ever served the newest page. The
    /// page's `total` counts the whole window, so a caller compares its
    /// rows against it instead of mistaking a full page for the answer.
    async fn recent_events_by_kind(
        &self,
        kind: &str,
        window: &EventWindow,
        limit: i64,
    ) -> Result<EventPage, JobsError>;

    /// The station flow cube over `[since, now]` — how many
    /// obligations of each `(job kind, step kind, spec slug, authority
    /// role)` shape became ready, and how many were completed, inside
    /// a WALL-CLOCK window.
    ///
    /// `since` is wall clock, deliberately NOT the sim clock: the
    /// question is how long real people and agents actually waited,
    /// and event time is sim-authoritative on a demo deployment
    /// (`boss-views/src/flow.rs` owns that doctrine).
    ///
    /// Deliberately NO default impl, for the same reason
    /// [`Self::queue_age`] has none: the window is a storage-level
    /// instant (`audit_log.created_at`, the in-memory adapter's
    /// recorded write instants) that `list_jobs` + `list_steps` cannot
    /// see, so a default would have to invent one. An adapter with no
    /// log answers with no cells, and the surface says "flow not
    /// countable" rather than printing a zero rate.
    async fn step_flow_cube(
        &self,
        since: DateTime<Utc>,
    ) -> Result<Vec<crate::station_flow::FlowCell>, JobsError>;

    /// THE SET OF PACKET IDS A NARROWED SCOPE ADMITS RIGHT NOW, the map
    /// cache's authorization binding (review run 94784c1a of car
    /// dc7a2a00, F1). `None` for `All`, whose set is everything; an error
    /// for `None`, for a bound outside 1..=1,000,000, or for a set larger
    /// than `limit` — never a truncated set, which would let two different
    /// sets share a key. An adapter that cannot answer refuses, and the
    /// map answers 503: the guard fails closed. Until design 7b8ed079
    /// car 2 this was the membership replay's `membership_census`; the
    /// replay is retired and the read stays, as a plain scoped read.
    async fn scope_census(
        &self,
        _scope: &JobScope,
        _limit: i64,
    ) -> Result<Option<std::collections::BTreeSet<String>>, JobsError> {
        Err(JobsError::Storage("scope census unavailable".into()))
    }

    /// Everything the log holds about ONE job, oldest first: every
    /// recorded event whose payload names the job (step events under
    /// `job_id`, the job's own lifecycle events under `id`). The
    /// per-packet audit read (c17871fe) — the provenance the log already
    /// holds, one read from the step. `limit` keeps the NEWEST rows:
    /// a long history answers with its most recent `limit` events in
    /// the order they happened.
    async fn events_for_job(
        &self,
        job_id: &JobId,
        limit: i64,
    ) -> Result<Vec<boss_core::event::Event>, JobsError>;

    /// A packet and its steps' bounded audit history only when the
    /// judged packet still matches and there are no unrelayed facts in
    /// the same snapshot. None is insufficient coverage.
    async fn drained_events_for_job(
        &self,
        judged: &Job,
        limit: i64,
    ) -> Result<Option<Vec<boss_core::event::Event>>, JobsError> {
        let _ = (judged, limit);
        Ok(None)
    }

    /// Number of distinct packets whose full state history names this agent run
    /// as their builder. Includes events that have committed but await relay.
    /// A storage backend without that history cannot establish a zero.
    async fn count_builder_history(
        &self,
        _kind: &str,
        _run: &JobId,
        _partition: Partition,
        _deadline: tokio::time::Instant,
    ) -> Result<i64, JobsError> {
        Err(JobsError::Storage("builder history unavailable".into()))
    }

    /// The run's row and what the log says of its status, read in ONE
    /// snapshot, for [`crate::agent_runs::closure`] to judge. `None` when
    /// there is no such packet. An adapter without a log refuses.
    async fn closure_history(
        &self,
        _run: &JobId,
        _deadline: tokio::time::Instant,
    ) -> Result<Option<crate::agent_runs::closure::ClosureHistory>, JobsError> {
        Err(JobsError::Storage("status history unavailable".into()))
    }

    /// Exact immutable receipt read; a bounded recent page cannot prove
    /// an old completion's provenance. Adapters without a log refuse.
    async fn recorded_event(
        &self,
        _id: uuid::Uuid,
    ) -> Result<Option<boss_core::event::Event>, JobsError> {
        Err(JobsError::Storage(
            "recorded event lookup unavailable".into(),
        ))
    }

    /// Re-pin a packet to a different protocol version.
    ///
    /// A DELIBERATELY SEPARATE VERB, not a field on `update_job`.
    /// `workflow_version` is excluded from that UPDATE's SET list
    /// alongside `simulated`, because the storage enforces pinning
    /// rather than trusting every caller to respect it — and that
    /// immutability is what makes "in-flight packets stay on the
    /// version they were admitted under" true rather than aspirational.
    ///
    /// So conversion gets its own door. The caller is expected to have
    /// asked [`crate::protocol_conversion::convertibility_for_packet`]
    /// first, and hands over what the move writes
    /// ([`crate::repin::plan`]). Widening `update_job` instead would have
    /// let any PUT re-pin a packet by accident, which is the failure
    /// this shape exists to prevent (bfc74b3a).
    ///
    /// ONE TRANSACTION, because a move is true of the packet only whole
    /// (design 7cf202a9 Q2/Q3; backlog 1e973965 measured the door that
    /// moved the column alone): the pinned version, `record` appended
    /// to the reserved `repins` list, each re-projected step row, each
    /// inserted one — recorded as JOB_UPDATED, a STEP_UPDATED per
    /// rewritten row and a STEP_CREATED per inserted one (the state the
    /// rebuild replays), and the `jobs.job.repinned` marker carrying
    /// `record`. The move is written only while every step of the packet
    /// stands at the version the plan read it at, rewritten or not
    /// ([`crate::repin::RepinPlan::read`]), judged under the rows' locks: a
    /// step anything wrote or added since — a claim, a completion, a
    /// station's admission — refuses the whole move with
    /// [`JobsError::StepChanged`], nothing written, and the caller plans
    /// again from a fresh read. A completed row the plan read as
    /// completed still keeps everything but its `sort_order`.
    async fn repin_workflow_version_at(
        &self,
        id: &JobId,
        to_version: i32,
        plan: &crate::repin::RepinPlan,
        record: &serde_json::Value,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<Job, JobsError>;

    /// Draw a page of the matching jobs and return the total before pagination.
    /// A zero limit draws no rows. Negative limits and offsets are rejected.
    async fn list_jobs(
        &self,
        filter: &JobFilter,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<Job>, i64), JobsError>;

    /// [`JobsRepository::list_jobs`] with each row's metadata cut to
    /// `keys`: the same rows, order and total, the filter judged on the
    /// whole packet, and of its metadata only the named top-level keys it
    /// carries, a null among them. `None` keeps every key.
    ///
    /// For a reader of many packets that asks each one little. The yard
    /// reads every car ever built for three keys, and on 2026-12-27 those
    /// 4353 rows were 136 MB, 79 MB of it gate receipts (backlog aad6c5db).
    ///
    /// A row cut this way is a reading, never the base of a whole-row
    /// write: the keys left out would be erased.
    ///
    /// This default is the rule; the Postgres adapter asks it in SQL, so
    /// the keys left out are not sent. Case `the_named_metadata_keys` of
    /// `the_adapters_agree_on_every_list_filter_pg.rs` holds the two equal.
    async fn list_jobs_keeping(
        &self,
        filter: &JobFilter,
        keys: Option<&[&str]>,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<Job>, i64), JobsError> {
        let (mut jobs, total) = self.list_jobs(filter, limit, offset).await?;
        if let Some(keys) = keys {
            for job in &mut jobs {
                job.metadata = keys
                    .iter()
                    .filter_map(|key| Some((key.to_string(), job.metadata.get(*key)?.clone())))
                    .collect::<serde_json::Map<_, _>>()
                    .into();
            }
        }
        Ok((jobs, total))
    }

    // ----- Steps -----

    async fn add_step(&self, step: &Step) -> Result<(), JobsError> {
        self.add_step_at(step, Utc::now(), &[]).await
    }

    /// Write one step row, recording `events` with it; a step whose id
    /// already exists inserts nothing and records nothing.
    ///
    /// THE ROW IS STAMPED WITH ITS PLUGIN VERSION (backlog 82448947).
    /// A step written with `step_plugin_version = 0` is stored at the
    /// version of the step plugin active for its `kind` at the write,
    /// and at 0 when no plugin serves the kind; a non-zero version the
    /// caller supplies is kept (a replay seeding its own). The stamp
    /// is a snapshot, so a plugin republished or retired later never
    /// moves which bundle an existing step renders against. Every
    /// adapter stamps from the step-plugin registry it reads: the
    /// Postgres adapter from the `step_plugins` table inside the
    /// insert's transaction, the in-memory adapter from the registry
    /// given to `InMemoryJobs::with_step_plugins` — none given is an
    /// empty registry, so it keeps the caller's value, as Postgres
    /// does over a table with no active row. The stamp changes what
    /// [`JobsRepository::get_step`] returns, and one body of
    /// assertions holds both adapters to it:
    /// `tests/the_adapters_agree_on_a_steps_plugin_version_pg.rs`.
    /// [`JobsRepository::create_job_with_steps_at`] writes each of its
    /// steps by the same rule.
    async fn add_step_at(
        &self,
        step: &Step,
        now: DateTime<Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError>;

    async fn get_step(&self, id: &StepId) -> Result<Option<Step>, JobsError>;

    /// [`JobsRepository::get_step`] with the [`StepVersion`] the row was
    /// at, read in the same statement — the read a judged write
    /// ([`JobsRepository::update_step_if_unchanged_at`]) is computed
    /// from (backlog 6ec22d71).
    async fn get_step_versioned(
        &self,
        id: &StepId,
    ) -> Result<Option<(Step, StepVersion)>, JobsError>;

    /// [`JobsRepository::list_steps`] with each row's [`StepVersion`],
    /// for the writers that judge a list read: the readiness
    /// re-evaluator and the terminal close's skip (backlog 6ec22d71).
    async fn list_steps_versioned(
        &self,
        job_id: &JobId,
    ) -> Result<Vec<(Step, StepVersion)>, JobsError>;

    /// A whole-row step write NOBODY JUDGES — no row-version compare, so
    /// it lands over whatever wrote the step since the caller's copy was
    /// read. Tests plant rows and interleaved writers with it; no
    /// service may write through it, so it exists only under the
    /// `test-support` feature, which only this crate's own dev-dependency
    /// turns on (backlog 428332da: it had no production caller once every
    /// step writer moved to [`JobsRepository::update_step_if_unchanged_at`],
    /// and a public unjudged door is the one a future writer walks round
    /// the judgement through).
    #[cfg(feature = "test-support")]
    async fn update_step(&self, step: &Step) -> Result<(), JobsError> {
        self.update_step_at(step, Utc::now(), &[]).await
    }

    /// `update_step` stamped at `now`, carrying `events` — test-support
    /// only, for the same reason.
    #[cfg(feature = "test-support")]
    async fn update_step_at(
        &self,
        step: &Step,
        now: DateTime<Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError>;

    /// The step write for a write computed from a
    /// READ: `read` is the [`StepVersion`] the caller's copy of the step
    /// was read at ([`JobsRepository::get_step_versioned`] /
    /// [`JobsRepository::list_steps_versioned`]), and the write lands
    /// only while the live row is still that version — no writer has
    /// touched ANY column since. Otherwise it is refused with
    /// [`JobsError::StepChanged`] and nothing — row or events — is
    /// written.
    ///
    /// WHY (backlog e381689d, measured 2026-09-25 on run 6b6fe011).
    /// `boss dispatch` merged `prompt_bytes` onto a step through the
    /// merge door (204, and its STEP_UPDATED carries the key) at
    /// 11:01:14.649Z; the dispatcher's assignment PUT, whose handler had
    /// read the step a moment BEFORE, wrote the whole row back at
    /// 11:01:14.651Z with the metadata it had read, and answered 204
    /// too. The key was gone and both writers had been told success.
    /// Every read-modify-write step writer has that shape, so every one
    /// in the service writes through this door; the check rides the
    /// write's own statement, so no window is left between them.
    ///
    /// ON EVERY COLUMN, AND OVER A TERMINAL ROW TOO (backlog 6ec22d71).
    /// The first version of this door compared the METADATA read, and
    /// exempted a terminal row because its metadata is frozen. Two
    /// reviews reproduced what that left on 2026-09-25: a claim moves
    /// status and holder and no metadata, so the assignment PUT computed
    /// a moment before it wrote `ready` and its own holder back over the
    /// claim; and a stale write over a row that went `completed`
    /// answered Ok, the row kept its values under the terminal CASE,
    /// and a `jobs.step.updated` carrying the stale ones was recorded
    /// anyway — which `rebuild.rs::upsert_step` replays verbatim, so
    /// replay demoted the step. Now any write since the read refuses,
    /// and a terminal row read at this version still refuses
    /// ([`JobsError::TerminalStep`]) a write that would move a column
    /// it freezes ([`terminal_write_moves_frozen`]) — so no event is
    /// ever recorded for a value the row refused. An idempotent re-send
    /// over a fresh read of a terminal row moves nothing and lands.
    async fn update_step_if_unchanged_at(
        &self,
        step: &Step,
        read: StepVersion,
        now: DateTime<Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError>;

    /// Complete the alarm step and its outbox only if the recorded car
    /// and review still establish this particular retirement reason.
    async fn retire_changes_alarm_step_at(
        &self,
        _step: &Step,
        _read: StepVersion,
        _guard: &crate::changes_alarm_retirement::Retirement,
        _now: DateTime<Utc>,
        _events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        Err(JobsError::Storage(
            "adapter cannot judge a CHANGES alarm under its write".into(),
        ))
    }

    /// [`JobsRepository::update_step_if_unchanged_at`], landing only while
    /// step `open` — another step of the SAME packet — is still Pending,
    /// Ready or Active, judged under the same lock as the write: the
    /// watched row is held for the write's transaction, so a completion
    /// of it either committed first (refused,
    /// [`JobsError::WatchedStepClosed`], nothing written) or waits for
    /// this write to commit (backlog 130ecb26; [`crate::while_open`]).
    ///
    /// An adapter that cannot hold the watched row under its write
    /// refuses, never falls back to the unjudged write.
    async fn update_step_while_open_at(
        &self,
        step: &Step,
        read: StepVersion,
        open: &StepId,
        now: DateTime<Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        let _ = (step, read, open, now, events);
        Err(JobsError::Storage(
            "adapter cannot judge a watched step under its write".into(),
        ))
    }

    /// [`JobsRepository::update_step_if_unchanged_at`], landing only while
    /// the step's packet still reads every key of `expect` as given (`null`
    /// = absent), judged under the packet's row lock in the write's own
    /// transaction. One that reads otherwise is refused with
    /// [`JobsError::JobChanged`] and nothing is written
    /// ([`crate::while_packet_reads`]).
    ///
    /// An adapter that cannot judge the packet under its write refuses,
    /// never falls back to the unjudged write.
    async fn update_step_while_packet_reads_at(
        &self,
        step: &Step,
        read: StepVersion,
        expect: &serde_json::Map<String, serde_json::Value>,
        now: DateTime<Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        let _ = (step, read, expect, now, events);
        Err(JobsError::Storage(
            "adapter cannot judge the packet under its step write".into(),
        ))
    }

    /// [`JobsRepository::update_step_if_unchanged_at`] for a completion
    /// COPIED from what the packet's own record holds
    /// ([`crate::admission_record`]), landing only while all of `judged`
    /// still reads as it did, under the same lock as the write (review
    /// 2f18e2a1): a packet that moved is refused with
    /// [`JobsError::JobChanged`], a step of it with
    /// [`JobsError::StepChanged`]. The caller reads both again and judges
    /// again.
    ///
    /// The state event meets the growth budget, as a metadata merge's does
    /// ([`JobsError::OverBudget`]): the answer is written by no caller who
    /// could be told to shorten it.
    ///
    /// An adapter that cannot judge the record under its write refuses,
    /// never falls back to the unjudged write.
    async fn complete_step_from_record_at(
        &self,
        step: &Step,
        judged: JudgedOn<'_>,
        now: DateTime<Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        let _ = (step, judged, now, events);
        Err(JobsError::Storage(
            "adapter cannot judge the packet's record under its write".into(),
        ))
    }

    /// Merge `patch`'s top-level keys into the Step's `metadata`,
    /// atomically, touching no other field. Same contract as
    /// [`JobsRepository::merge_job_metadata_at`]: a `null` value
    /// REMOVES the key, any other value replaces that key wholesale,
    /// and the returned Step is the post-merge row. Takes the
    /// [`boss_core::publisher::EventStamp`] rather than pre-built
    /// events for the same reason the job merge does: the
    /// STEP_UPDATED payload is full row state, so it must be built
    /// from the POST-merge row, which only the adapter's transaction
    /// knows.
    ///
    /// A terminal (Completed/Skipped) step's metadata is frozen —
    /// `update_step_at`'s invariant — and the merge refuses with
    /// [`JobsError::TerminalStep`] rather than silently keeping the
    /// row: the check rides the same statement as the write, so a
    /// step completing between the caller's read and this write is
    /// still refused, never half-honored.
    async fn merge_step_metadata_at(
        &self,
        id: &StepId,
        patch: &serde_json::Map<String, serde_json::Value>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<Step, JobsError>;

    /// A signer guard is checked under the actual row/event writers, and again
    /// before Pg COMMIT dispatch. An adapter with no such owner refuses it.
    ///
    /// `expect` is a precondition on the row's metadata, judged under the
    /// same lock as the write ([`crate::step_metadata_write::metadata_still_reads`]):
    /// a row that no longer reads so is refused with
    /// [`JobsError::StepChanged`] and nothing is written. The release door
    /// sends the `hold` and `hold_sha` it judged, so a hold written between
    /// its read and its write is not lifted (review 792b871a N1). An
    /// adapter that cannot judge it refuses it, as it refuses a guard.
    async fn merge_step_metadata_guarded_at(
        &self,
        id: &StepId,
        patch: &serde_json::Map<String, serde_json::Value>,
        stamp: &boss_core::publisher::EventStamp,
        guard: Option<&crate::signer_write::SignerWriteGuard>,
        expect: Option<&serde_json::Map<String, serde_json::Value>>,
    ) -> Result<Step, JobsError> {
        if guard.is_some() {
            return Err(JobsError::Storage(
                "adapter has no owning signer metadata guard".into(),
            ));
        }
        if expect.is_some() {
            return Err(JobsError::Storage(
                "adapter cannot judge a metadata precondition under its write".into(),
            ));
        }
        self.merge_step_metadata_at(id, patch, stamp).await
    }

    /// A context writer may have been admitted only before a person's
    /// decision. Carry the opaque whole-row version into the SAME merge
    /// lock: metadata-only expectations cannot detect a competing stamp.
    /// Existing callers retain their ordinary merge semantics with None.
    /// An adapter without this owning comparison must refuse, never
    /// silently fall back to an unchecked write.
    async fn merge_step_metadata_checked_at(
        &self,
        id: &StepId,
        patch: &serde_json::Map<String, serde_json::Value>,
        stamp: &boss_core::publisher::EventStamp,
        guard: Option<&crate::signer_write::SignerWriteGuard>,
        expect: Option<&serde_json::Map<String, serde_json::Value>>,
        read: Option<StepVersion>,
    ) -> Result<Step, JobsError> {
        if read.is_some() {
            return Err(JobsError::Storage(
                "adapter cannot enforce the expected step version under its metadata merge lock"
                    .into(),
            ));
        }
        self.merge_step_metadata_guarded_at(id, patch, stamp, guard, expect)
            .await
    }

    /// Read the original receipt without a caller value or replay write.
    /// Storage unavailability is an error, never evidence that no record exists.
    async fn first_step_record(
        &self,
        id: &StepId,
        key: &str,
    ) -> Result<Option<crate::first_record::FirstRecord>, JobsError> {
        let _ = (id, key);
        Err(JobsError::Storage(
            "adapter does not support original first-record reads".into(),
        ))
    }

    /// Insert an immutable first record under the same lock as completion.
    /// No overwrite, and an equal replay returns the original receipt without an event.
    /// A terminal row permits only that replay; absence is not retroactive evidence.
    async fn record_step_metadata_at(
        &self,
        id: &StepId,
        key: &str,
        value: &serde_json::Value,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::first_record::FirstRecordResult, JobsError> {
        self.record_step_metadata_if_unchanged_at(id, key, value, None, stamp)
            .await
    }

    /// The HTTP door supplies its judged row version; trusted internal callers
    /// still use the unchecked overload, as the existing whole-row port does.
    /// A supplied version is checked before returning existing evidence too:
    /// stale authorization cannot obtain a replay receipt after declarations move.
    async fn record_step_metadata_if_unchanged_at(
        &self,
        id: &StepId,
        key: &str,
        value: &serde_json::Value,
        read: Option<StepVersion>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::first_record::FirstRecordResult, JobsError> {
        let _ = (id, key, value, read, stamp);
        Err(JobsError::Storage(
            "adapter does not support atomic first records".into(),
        ))
    }

    async fn record_step_metadata_guarded_at(
        &self,
        id: &StepId,
        key: &str,
        value: &serde_json::Value,
        read: Option<StepVersion>,
        stamp: &boss_core::publisher::EventStamp,
        guard: Option<&crate::signer_write::SignerWriteGuard>,
    ) -> Result<crate::first_record::FirstRecordResult, JobsError> {
        if guard.is_some() {
            return Err(JobsError::Storage(
                "adapter has no owning signer first-record guard".into(),
            ));
        }
        self.record_step_metadata_if_unchanged_at(id, key, value, read, stamp)
            .await
    }

    /// Correct one legacy alias reservation on the founder's approval
    /// (backlog c3e83668, [`crate::release_reservation`]). In ONE
    /// transaction: the approval and the car's review step read under
    /// their locks, judged by [`crate::release_reservation::decide`], and
    /// the reservation moved with the immutable first record that spends
    /// the approval. A refusal and a replay write nothing. An adapter
    /// without that transaction refuses, and is never made to grow one.
    async fn correct_release_reservation_at(
        &self,
        ask: &crate::release_reservation::Ask,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::release_reservation::Outcome, JobsError> {
        let _ = (ask, stamp);
        Err(JobsError::Storage(
            "adapter cannot correct a release reservation in one transaction".into(),
        ))
    }

    /// Claim a ready step for an actor — the Ready→Active
    /// compare-and-set (queue-visibility Q2, in the decision record). Succeeds only while
    /// the step is `ready` and unassigned; a re-claim by the current
    /// holder (ready or active) is an idempotent success. Everything
    /// else is `ClaimConflict` naming the holder. Like
    /// `append_sign_off`, this write path owns its fields — the
    /// generic step UPDATE racing a claim cannot un-decide it.
    ///
    /// WHO COUNTS AS "THE CURRENT HOLDER" IS ADAPTER-SCOPED (backlog
    /// 28dcc735). The Postgres adapter reads the claimant's aliases
    /// from `actor_aliases` inside the claim transaction, admits a
    /// holder spelled by any of them, and rewrites `assignee_id` to
    /// the claimant's registered id (backlog d7fef617: steps nominated
    /// with an agent's login refused the agent's own claim). It is
    /// directional: an alias claiming a step the registered id holds
    /// is refused. Pinned by
    /// `tests/step_claim_admits_an_aliased_holder_pg.rs`.
    ///
    /// The in-memory adapter does NOT implement this: it has no alias
    /// source and compares spellings exactly, so a port-level test
    /// cannot catch a regression of the alias admission. Deliberately
    /// so — an alias store there would be a second identity registry
    /// to keep in step with the table. Pinned by
    /// `in_memory::tests::an_aliased_holder_is_refused_in_memory_because_it_has_no_alias_source`.
    /// A new adapter must decide which of the two it is and say so
    /// here.
    ///
    /// A CLAIM THAT MOVES THE SHAPE VOIDS WHAT IT MOVED (backlog
    /// 4174c4a9). Dropping the run edge changes the metadata, which is
    /// inside `step_shape_hash`, so the claim is an edit of the signed
    /// content: both adapters void every live stamp under the lock when
    /// it does, and record the `jobs.step.stamps_invalidated` event —
    /// built from `stamp`, after the caller's `events` — in the claim's
    /// own write. `stamp.timestamp` is the claim's instant.
    ///
    /// `actor` IS THE HOLDER THE CLAIM INSTALLS, not necessarily the
    /// caller (design 611fbffd): the route passes the nominee of a claim
    /// made on someone else's behalf, and signs the events in `stamp` as
    /// the caller. Both adapters treat it only as the holder, so the
    /// alias rules above apply to the nominee.
    ///
    /// This is [`Self::claim_step_displacing_at`] displacing no one.
    async fn claim_step_at(
        &self,
        step_id: &StepId,
        actor: &str,
        stamp: &boss_core::publisher::EventStamp,
        events: &[boss_core::event::Event],
    ) -> Result<Step, JobsError> {
        self.claim_step_displacing_at(step_id, actor, &[], stamp, events)
            .await
    }

    /// A persisted request receipt is evidence of the original selection,
    /// never permission to acquire another ACTIVE step on a client retry.
    async fn station_claim_receipt(
        &self,
        request_id: uuid::Uuid,
    ) -> Result<Option<crate::station_claim::SelectionReceipt>, JobsError> {
        let _ = request_id;
        Err(JobsError::Storage(
            "adapter does not support durable station selection".into(),
        ))
    }

    /// Store `receipt`, an Empty original
    /// ([`crate::station_claim::empty_pull`]), as the original for
    /// `request_id`, with `event` conserving it, in one transaction (design
    /// ecc45bb1 Q1, item 2ae53ee2). A request that already has an original
    /// keeps it: the stored original is returned as `Replayed` and nothing
    /// is written, so the caller judges a replay against what the store holds.
    ///
    /// `ingress` is the pull's own, when it has one: the write spends what
    /// is left of its budget and no more, and one that cannot start its
    /// COMMIT in time is refused with nothing stored (review 0f96725c F4).
    async fn record_empty_pull(
        &self,
        ingress: Option<&crate::station_claim::AuthenticatedSelectionIngress>,
        request_id: uuid::Uuid,
        receipt: crate::station_claim::SelectionReceipt,
        event: boss_core::event::Event,
    ) -> Result<crate::station_claim::EmptyPullWrite, JobsError> {
        let _ = (ingress, request_id, receipt, event);
        Err(JobsError::Storage(
            "adapter does not support durable station selection".into(),
        ))
    }

    /// Optional real native read owner, including current-scope original replay.
    /// None means this adapter does not supply that owner; no copied transport
    /// response can be turned into a native authority witness.
    fn native_selection_requires_ingress(&self) -> bool {
        false
    }

    async fn native_selection_read(
        &self,
        ingress: &crate::station_claim::AuthenticatedSelectionIngress,
        request_id: uuid::Uuid,
        station: &str,
    ) -> Result<Option<crate::station_claim::NativeSelectionRead>, JobsError> {
        let _ = (ingress, request_id, station);
        Ok(None)
    }

    async fn prepare_native_selection(
        &self,
        ingress: crate::station_claim::AuthenticatedSelectionIngress,
        request_id: uuid::Uuid,
        station: &str,
    ) -> Result<Option<crate::station_claim::NativeAuthorityObservation>, JobsError> {
        let _ = (ingress, request_id, station);
        Ok(None)
    }

    /// Every open packet `scope` admits with its steps as stored, in the
    /// list's order: the one population a station's queue, the station load
    /// and the yard map judge (backlog 527fd56d). It is the record at this
    /// read; an adapter may keep rows between reads only if it proves on
    /// each read that they have not moved. A step read that fails is an
    /// error, never a packet with no steps, which would match no step
    /// clause and drop out of a count in silence.
    async fn open_packets(
        &self,
        scope: &JobScope,
    ) -> Result<Vec<std::sync::Arc<crate::selection_population::Packet>>, JobsError> {
        let filter = JobFilter {
            status: Some(JobStatus::Open),
            scope: scope.clone(),
            ..Default::default()
        };
        let jobs = crate::list_every::list_every(self, &filter, OPEN_PACKETS_PAGE).await?;
        let ids: Vec<_> = jobs.iter().map(|job| job.id).collect();
        let mut by_job = std::collections::HashMap::<_, Vec<_>>::new();
        for step in self.list_steps_for_jobs(&ids).await? {
            by_job.entry(step.job_id).or_default().push(step);
        }
        Ok(jobs
            .into_iter()
            .map(|job| {
                let steps = by_job.remove(&job.id).unwrap_or_default();
                std::sync::Arc::new((job, steps))
            })
            .collect())
    }

    /// Every open packet `scope` admits with its steps, each row with the
    /// version it was read at, so the claim can tell under its locks which
    /// of them moved since (backlog 312c9917). None means this adapter
    /// keeps no row versions: the caller reads the population through the
    /// list, and the claim reads all of it again.
    async fn prepared_population(
        &self,
        scope: &JobScope,
    ) -> Result<Option<crate::selection_population::PreparedPopulation>, JobsError> {
        let _ = scope;
        Ok(None)
    }

    /// Recheck the prepared head/shape under the same intake serialization
    /// boundary as the READY claim, and commit its receipt and state events.
    async fn claim_station_head_at(
        &self,
        context: &crate::station_claim::SelectionContext,
        actor: &str,
        displaceable: &[String],
        stamp: &boss_core::publisher::EventStamp,
        events: &[boss_core::event::Event],
    ) -> Result<crate::station_claim::SelectionResult, JobsError> {
        let _ = (context, actor, displaceable, stamp, events);
        Err(JobsError::Storage(
            "adapter does not support transactional station selection".into(),
        ))
    }

    /// [`Self::claim_step_at`], where a READY step held by one of
    /// `displaceable` is claimable as though nobody held it (backlog
    /// 5d1c0b7a). Materialisation hands every `individual`-audience
    /// step to its declared executor, so a claim FOR someone else —
    /// which only that executor or a `step-assign` holder may make
    /// (design 611fbffd) — met a Ready step already held, and a CAS
    /// admitting only NULL or the new holder refused it on every real
    /// step. The route alone decides who is displaceable (the declared
    /// executor read from the pinned Workflow row, and the caller); the
    /// adapter only admits them. An ACTIVE step is never displaced: it
    /// was claimed, and changes hands only through a release. Both
    /// adapters compare `displaceable` by exact spelling — no alias
    /// admission there, unlike `actor` in the Pg adapter — because a
    /// materialised holder is the Workflow row's own spelling.
    async fn claim_step_displacing_at(
        &self,
        step_id: &StepId,
        actor: &str,
        displaceable: &[String],
        stamp: &boss_core::publisher::EventStamp,
        events: &[boss_core::event::Event],
    ) -> Result<Step, JobsError> {
        self.claim_step_displacing_with_intent_at(step_id, actor, displaceable, None, stamp, events)
            .await
    }

    /// Source qualification of the named claim for design 11c82c25.
    /// `Some` supplies a typed choice from an already authorized claim
    /// caller. Judge it against the committed parent under the claim locks
    /// at the server's claim stamp and record that choice with the stored step.
    /// The named HTTP door supplies `Ordinary` when the caller omits intent.
    /// `None` preserves the legacy adapter contract for other callers.
    async fn claim_step_displacing_with_intent_at(
        &self,
        step_id: &StepId,
        actor: &str,
        displaceable: &[String],
        intent: Option<crate::recovery_hold::ClaimIntent>,
        stamp: &boss_core::publisher::EventStamp,
        events: &[boss_core::event::Event],
    ) -> Result<Step, JobsError> {
        let _ = (step_id, actor, displaceable, intent, stamp, events);
        Err(JobsError::Storage(
            "adapter does not support named claims with typed recovery intent".into(),
        ))
    }

    /// Append one sign-off stamp atomically. Stamps are
    /// append-only and owned by this path — the generic step UPDATE
    /// never writes `sign_offs`, so a concurrent read-modify-write
    /// (dispatcher auto-assign, predicate re-eval) cannot clobber a
    /// stamp that landed between its read and its write.
    ///
    /// The stamp lands only on the shape it signs: under the row's lock,
    /// a row whose `step_shape_hash` is not `stamp.shape_hash` refuses
    /// with [`JobsError::StampOffShape`] and nothing — stamp or events —
    /// is written (backlog 4174c4a9). The sign-off door builds the stamp
    /// from an earlier read, and this is the one place a write between
    /// the two can be seen.
    ///
    /// A stamp carrying a `presence_nonce` already on ANY stamp of the
    /// step — live or voided — refuses with [`JobsError::NonceSpent`],
    /// judged under the same lock (backlog 3977b3d2): a ticket stamps its
    /// step once.
    ///
    /// THE LOG REPRODUCES THE STAMP (backlog f146a13a). The append
    /// records a `jobs.step.updated` built from the row as its own
    /// UPDATE left it, from `event_stamp`, in the same write and BEFORE
    /// the caller's `events` — the rule `merge_step_metadata_at` and the
    /// re-pin already follow. The signed-off marker the door passes is
    /// the fact of the signing; the rebuild replays the state event, so
    /// a stamp no later edit carried is no longer lost by a replay.
    /// `event_stamp.timestamp` is the write's instant (`updated_at`).
    async fn append_sign_off(
        &self,
        step_id: &StepId,
        stamp: &boss_core::job::SignOffStamp,
        event_stamp: &boss_core::publisher::EventStamp,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError>;

    /// Record events on the transactional outbox with NO accompanying
    /// row write — the reliable-delivery path for standalone marker
    /// events (the post-materialization `step.ready.<kind>` pass).
    /// Same delivery guarantees as the in-write recording; its own
    /// small transaction.
    async fn record_events(&self, events: &[boss_core::event::Event]) -> Result<(), JobsError>;

    /// Publish or revert one unheld rule and its audit fact in the same write.
    async fn write_operating_rule(
        &self,
        _name: &str,
        _mutation: crate::operating_rules::Mutation,
        _stamp: &boss_core::publisher::EventStamp,
    ) -> Result<serde_json::Value, crate::operating_rules::WriteError> {
        Err(crate::operating_rules::WriteError::Unavailable)
    }

    async fn save_factory_seat_draft(
        &self,
        _input: &str,
        _stamp: &boss_core::publisher::EventStamp,
    ) -> Result<FactorySeatDraft, SeatDraftError> {
        Err(SeatDraftError::Unavailable)
    }

    async fn read_factory_seat_draft(
        &self,
        _revision: NonZeroU64,
        _digest: &str,
    ) -> Result<FactorySeatDraft, SeatDraftError> {
        Err(SeatDraftError::Unavailable)
    }

    /// The newest published factory seat revision, or the one named.
    async fn read_published_factory_seats(
        &self,
        _revision: Option<NonZeroU64>,
    ) -> Result<FactorySeatDraft, SeatDraftError> {
        Err(SeatDraftError::Unavailable)
    }

    async fn publish_factory_seat_draft(
        &self,
        _revision: NonZeroU64,
        _digest: &str,
        _approval: Option<uuid::Uuid>,
        _stamp: &boss_core::publisher::EventStamp,
    ) -> Result<FactorySeatDraft, SeatDraftError> {
        Err(SeatDraftError::Unavailable)
    }

    /// Atomically retain the first comparison of one immutable observation.
    /// A repeated delivery is not another persistence sample.
    async fn record_estate_comparison_once(
        &self,
        _observation: uuid::Uuid,
        _event: &boss_core::event::Event,
    ) -> Result<bool, JobsError> {
        Err(JobsError::Storage(
            "idempotent estate comparisons are unsupported by this adapter".into(),
        ))
    }

    /// The plugin version a step of `kind` written now is stamped with:
    /// the version of the step plugin active for the kind in THIS
    /// adapter's registry, 0 when none serves it — the same lookup a
    /// step insert applies to a step written at 0.
    ///
    /// A writer stamps the step with this BEFORE it builds the step's
    /// STEP_CREATED, so the event carries what the row stores (backlog
    /// aba364fe, determinism). Both handlers built the event from the
    /// caller's 0 while the Pg insert stamped the row, and the
    /// rebuilder replays the payload: on 2026-09-25 every plugin-served
    /// STEP_CREATED in the live log said 0, and 144 steps with no later
    /// STEP_UPDATED would have rebuilt at 0 from rows at 1 or 3.
    /// Pinned by `tests/a_created_step_replays_at_its_plugin_version_pg.rs`.
    async fn active_step_plugin_version(&self, kind: &str) -> Result<i32, JobsError>;

    /// The one-time repair door for steps whose log says plugin version
    /// 0 while the row holds the stamped one (backlog 5a670a71; the
    /// contract is [`crate::plugin_version_repair`]). Scans every step
    /// whose log-derived version differs from its row, judges each
    /// under the row's lock, and — only when `write` — appends ONE
    /// STEP_UPDATED built from the row for each step whose divergence
    /// is exactly that defect, stamped by `stamp`. Everything else is
    /// listed as refused and left alone.
    ///
    /// Default: refused. An adapter that keeps no event log has no
    /// divergence to find, and an empty report would read as "the log
    /// agrees" — a confident answer to a question it cannot ask.
    async fn repair_step_plugin_versions(
        &self,
        write: bool,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::plugin_version_repair::RepairReport, JobsError> {
        let _ = (write, stamp);
        Err(JobsError::Storage(
            "this adapter keeps no event log, so it cannot compare one with its rows".into(),
        ))
    }

    async fn list_steps(&self, job_id: &JobId) -> Result<Vec<Step>, JobsError>;

    /// Open agent-run headers and building claims from one storage
    /// snapshot. The station feed may request the whole population only.
    /// Adapters without this observation report it as unread.
    async fn open_feed_runs(&self) -> Result<Vec<crate::station_feed::OpenFeedRun>, JobsError> {
        Err(JobsError::Storage(
            "atomic feed run observation is unsupported by this adapter".into(),
        ))
    }

    /// All steps belonging to the distinct requested packets, ordered by
    /// packet id then step order. Missing packets contribute no rows; a
    /// failed read remains an error. Adapters can replace the compatible
    /// per-packet default with one storage read.
    async fn list_steps_for_jobs(&self, job_ids: &[JobId]) -> Result<Vec<Step>, JobsError> {
        let mut ids = job_ids.to_vec();
        ids.sort_by_key(|id| *id.inner().as_uuid());
        ids.dedup();
        let mut steps = Vec::new();
        for id in ids {
            steps.extend(self.list_steps(&id).await?);
        }
        steps.sort_by_key(|step| (*step.job_id.inner().as_uuid(), step.sort_order));
        Ok(steps)
    }

    /// Open, workable steps for an executor — the pull side of the
    /// "human-powered state machine" dispatcher. Returns steps whose
    /// status is `Ready | Active` AND that are either assigned to
    /// `assignee_id` or match a `metadata.authority_role` in `roles`
    /// while unassigned or active. An active peer match is visible to
    /// the workforce. A ready step assigned to a peer is excluded.
    /// Pass no roles for a personal assignment read. Only steps on `Open` Jobs.
    /// `limit` caps the result.
    ///
    /// The default impl scans open Jobs + their steps in Rust — correct
    /// but O(open jobs); the Postgres adapter overrides it with a single
    /// indexed JOIN. Drives the SPA My Day surface and the sim's
    /// workforce loop (which queries as each simulated employee).
    async fn list_assignments(
        &self,
        assignee_id: Option<&str>,
        roles: &[String],
        limit: i64,
    ) -> Result<Vec<AssignmentRow>, JobsError> {
        // Unoptimized fallback: scan open Jobs + their steps and filter
        // in Rust. The Postgres adapter overrides this with one indexed
        // JOIN. Open Jobs only; ordered by (opened_on, sort_order).
        let filter = JobFilter {
            status: Some(JobStatus::Open),
            ..Default::default()
        };
        let (mut jobs, _) = self.list_jobs(&filter, 10_000, 0).await?;
        jobs.sort_by_key(|j| j.opened_on);
        let mut out = Vec::new();
        for job in &jobs {
            for step in self.list_steps(&job.id).await? {
                if !matches!(step.status, StepStatus::Ready | StepStatus::Active) {
                    continue;
                }
                let assignee_match = match (step.assignee_id.as_deref(), assignee_id) {
                    (Some(a), Some(me)) => a == me,
                    _ => false,
                };
                // Role-match applies when the step is either unassigned
                // (claimable) OR already Active (in-progress, owned by the
                // role's workforce — so a worker can re-find and finish a
                // multi-day step it claimed earlier). A Ready step already
                // assigned to someone else is theirs, not poachable.
                let role_eligible =
                    step.assignee_id.is_none() || matches!(step.status, StepStatus::Active);
                let role_match = role_eligible
                    && step
                        .metadata
                        .get("authority_role")
                        .and_then(|v| v.as_str())
                        .is_some_and(|r| roles.iter().any(|x| x == r));
                if assignee_match || role_match {
                    out.push(AssignmentRow::of(job, step));
                    if out.len() >= limit as usize {
                        return Ok(out);
                    }
                }
            }
        }
        Ok(out)
    }

    /// The entire assigned-and-workable backlog in ONE query: every step
    /// of an open Job that is Ready or Active AND already carries an
    /// assignee. The sim workforce pulls this each pass and drives every
    /// assigned step regardless of who assigned it or to whom — which
    /// decouples the executor from assignment policy (the dispatcher, and
    /// later managers, own that) and replaces a per-employee query
    /// fan-out with a single round-trip.
    ///
    /// The default impl scans open Jobs in Rust; the Postgres adapter
    /// overrides it with one indexed JOIN. Ordered by (opened_on,
    /// sort_order) for a stable queue.
    async fn list_assigned_workable(&self, limit: i64) -> Result<Vec<AssignmentRow>, JobsError> {
        let filter = JobFilter {
            status: Some(JobStatus::Open),
            ..Default::default()
        };
        let (mut jobs, _) = self.list_jobs(&filter, 10_000, 0).await?;
        jobs.sort_by_key(|j| j.opened_on);
        let mut out = Vec::new();
        for job in &jobs {
            for step in self.list_steps(&job.id).await? {
                if !matches!(step.status, StepStatus::Ready | StepStatus::Active) {
                    continue;
                }
                if step
                    .assignee_id
                    .as_deref()
                    .filter(|a| !a.is_empty())
                    .is_none()
                {
                    continue;
                }
                out.push(AssignmentRow::of(job, step));
                if out.len() >= limit as usize {
                    return Ok(out);
                }
            }
        }
        Ok(out)
    }

    /// Per-version terminal report for one workflow kind — Tier 1 of
    /// the experiments program (the network-experiments decision in docs/architecture-decisions.md):
    /// the read surface that replaces the ad-hoc SQL the brewery
    /// protocol iterations were measured with. Groups every packet of
    /// `kind` by its PINNED `workflow_version` and reports counts,
    /// closed-outcome distribution, and open→close cycle-time stats.
    ///
    /// `since` keeps packets opened on/after that date; `partition`
    /// partitions like [`JobFilter::partition`] (`None` is every
    /// packet). A kind with no packets reports an empty Vec — absence
    /// is a fact, not an error.
    ///
    /// The default impl is the pure [`terminal_report_from_jobs`]
    /// over `list_jobs` — honest but O(packets of the kind) in Rust;
    /// the Postgres adapter overrides it with one SQL statement.
    async fn workflow_terminal_report(
        &self,
        kind: &str,
        since: Option<chrono::NaiveDate>,
        partition: Option<Partition>,
    ) -> Result<Vec<VersionTerminalReport>, JobsError> {
        let filter = JobFilter {
            kind: Some(kind.to_string()),
            partition,
            ..Default::default()
        };
        let (jobs, _total) = self.list_jobs(&filter, i64::MAX, 0).await?;
        Ok(terminal_report_from_jobs(&jobs, since))
    }

    /// Daily packet inflow and closure for the caller's visible kind and
    /// partition, over an inclusive window. The report retains zero days.
    /// An `opened_by` filter matches only the exact recorded signer.
    async fn job_daily_flow(
        &self,
        kind: &str,
        partition: Option<Partition>,
        scope: &JobScope,
        since: NaiveDate,
        through: NaiveDate,
        opened_by: Option<&str>,
    ) -> Result<Vec<JobFlowDay>, JobsError> {
        let filter = JobFilter {
            kind: Some(kind.to_string()),
            partition,
            scope: scope.clone(),
            ..Default::default()
        };
        let (mut jobs, _) = self.list_jobs(&filter, i64::MAX, 0).await?;
        if let Some(id) = opened_by {
            jobs.retain(|job| job.metadata[crate::opened_by::OPENED_BY_KEY].as_str() == Some(id));
        }
        Ok(job_flow_from_jobs(&jobs, since, through))
    }

    /// The most recently CLOSED packet of `kind` — the newest terminal
    /// a department's readiness read reports per protocol (backlog
    /// 1dffde5d). Newest by `closed_on`, ties broken newest-opened
    /// first; `None` when no packet of the kind has closed. Cancelled
    /// packets are terminal but not closed, so they do not count — the
    /// same line `workflow_terminal_report` draws.
    ///
    /// `department`, when given, keeps only the kind's packets IN that
    /// department by the listing's own rule ([`DepartmentFilter::keeps`]),
    /// so readiness names the newest terminal of the packets the
    /// department's jobs view shows — not a packet of a declaring kind
    /// that names another department (backlog a22311a1). Held on both
    /// adapters by tests/the_adapters_agree_on_a_kinds_newest_terminal_pg.rs.
    ///
    /// The default impl is the pure [`newest_closed_from_jobs`] over
    /// every closed packet of the kind — honest but O(packets); the
    /// Postgres adapter answers with one ordered `LIMIT 1`.
    async fn newest_closed_job(
        &self,
        kind: &str,
        department: Option<&DepartmentFilter>,
    ) -> Result<Option<Job>, JobsError> {
        let filter = JobFilter {
            kind: Some(kind.to_string()),
            status: Some(JobStatus::Closed),
            department: department.cloned(),
            ..Default::default()
        };
        let (jobs, _total) = self.list_jobs(&filter, i64::MAX, 0).await?;
        Ok(newest_closed_from_jobs(jobs))
    }

    /// Every outstanding obligation in `scope` — `ready` / `active`
    /// steps on `open` packets — longest-waiting first. The read
    /// surface behind the queue-age lens (`GET /api/jobs/queue-age`,
    /// packet 2a0b034e); [`QueueAgeRow`] documents what `since` /
    /// `exact` honestly mean.
    ///
    /// Deliberately NO default impl: the wait instant is adapter
    /// storage (`became_ready_at` / `updated_at` columns, the
    /// in-memory write-instant maps), invisible to `Job` / `Step` —
    /// so there is no honest way to derive it from `list_jobs` +
    /// `list_steps`, and a default would have to invent one.
    async fn queue_age(&self, scope: &JobScope) -> Result<Vec<QueueAgeRow>, JobsError>;

    /// THE PACKETS A STATION WINDOW READS (design 7b8ed079, car 1): every
    /// packet in `scope` one of whose steps became ready or completed at
    /// or after `since`, with EVERY one of its steps and each step's
    /// recorded ready flip — what [`crate::station_window`] counts a
    /// station's arrivals and departures from, with nothing replayed.
    ///
    /// The default refuses, for [`Self::queue_age`]'s reason: the ready
    /// flip is adapter storage, invisible to `Step`, so a default would
    /// have to invent it. A refusal is drawn as an unread flow, never as
    /// a station that moved nothing.
    async fn station_window_packets(
        &self,
        _since: DateTime<Utc>,
        _scope: &JobScope,
    ) -> Result<Vec<std::sync::Arc<crate::station_window::WindowPacket>>, JobsError> {
        Err(JobsError::Storage(
            "this store records no step stamps to count a station window from".into(),
        ))
    }

    /// Count steps whose kind matches `step_kind` and whose status is
    /// still non-terminal (pending, ready, active). Used by the Step
    /// UX plugin retire path to surface a blast-radius preview.
    async fn count_in_flight_steps_by_kind(&self, step_kind: &str) -> Result<i64, JobsError>;

    /// Count Jobs pinned to one Workflow ROW — `(kind, version)`,
    /// the pair a Job records at open — whose status is still
    /// non-terminal (anything but closed / cancelled).
    ///
    /// A Job stays pinned to the version it opened under, so this is
    /// the live-work blast radius of retiring that exact row. Boot's
    /// quarantine pass asks before it auto-retires an unviable
    /// Workflow: retiring a row with open Jobs on it would strand
    /// them.
    async fn count_open_jobs_for_workflow(
        &self,
        kind: &str,
        version: i32,
    ) -> Result<i64, JobsError>;

    /// Every Job pinned to one Workflow row — open, closed or
    /// cancelled alike, because a closed packet ran under that text
    /// and its record goes on reading it. Discarding a draft asks this
    /// first and refuses a row any packet is pinned to (backlog
    /// ce8b7d66): an experiment admits packets to its draft candidate,
    /// and `boss job convert --to vN` could move one onto a draft until
    /// it refused draft targets, so a draft is not always pre-history.
    async fn jobs_pinned_to_workflow(
        &self,
        kind: &str,
        version: i32,
    ) -> Result<PinnedJobs, JobsError>;

    /// Group Jobs by kind and return `(kind, count)` pairs, optionally
    /// scoped to a specific status. Used by the operating-model view
    /// to drive the per-phase live counts without pulling the whole
    /// job list over the wire. Returns every kind present in the
    /// table (no zero-fills) — callers map the list into their own
    /// `{kind: count}` shape.
    ///
    /// `scope` is the caller's read scope, applied exactly as
    /// `list_jobs` applies `JobFilter::scope`, so a caller's counts are
    /// the totals the list hands that caller (backlog 19f08bd6 — the
    /// summary counted every packet for any caller, a guest included).
    async fn count_jobs_by_kind(
        &self,
        status: Option<JobStatus>,
        scope: &JobScope,
    ) -> Result<Vec<(String, i64)>, JobsError>;

    /// Every kind's ledger under the caller's `scope`: packets ever,
    /// open packets by the version each is pinned to, and the newest
    /// terminal — what /it/registry reads to show version lag and a
    /// never-run kind (backlogs 112c0535, 5eacf6db). Kinds with no
    /// packet in scope are absent. `scope` is applied exactly as
    /// `list_jobs` applies `JobFilter::scope`.
    ///
    /// The default impl is [`crate::kind_ledger::from_jobs`] over every
    /// packet in scope — the definition, but O(packets); the Postgres
    /// adapter answers with two grouped reads and is pinned equal to it.
    async fn kind_ledger(
        &self,
        scope: &JobScope,
    ) -> Result<Vec<crate::kind_ledger::KindLedger>, JobsError> {
        let filter = JobFilter {
            scope: scope.clone(),
            ..Default::default()
        };
        let (jobs, _total) = self.list_jobs(&filter, i64::MAX, 0).await?;
        Ok(crate::kind_ledger::from_jobs(&jobs))
    }

    // ----- Cross-job dependency resolution (D10) -----

    /// Given a set of step IDs (possibly spanning multiple jobs),
    /// return their current statuses. Used to check whether a blocked
    /// step's dependencies have been satisfied.
    async fn resolve_blockers(
        &self,
        ids: &[StepId],
    ) -> Result<Vec<(StepId, StepStatus)>, JobsError>;

    /// Read the brewery sim_clock state (if the repo's underlying
    /// store has the `sim_clock` table). Returns None for in-
    /// memory adapters or fresh DBs that haven't seeded a
    /// sim_clock row yet. Used by the public landing's
    /// "simulated time" indicator + /workflows live counter so
    /// operators see the sim epoch advancing in real time.
    async fn sim_clock_state(&self) -> Result<Option<SimClockState>, JobsError> {
        Ok(None)
    }

    /// Set the sim_clock's `paused` flag. The brewery-sim daemon
    /// reads this on every tick and stops advancing
    /// `current_sim_date` when paused. Used by the Debug menu's
    /// pause/resume actions; in-memory adapters no-op.
    async fn set_sim_clock_paused(&self, _paused: bool) -> Result<(), JobsError> {
        Ok(())
    }

    /// Restart the sim epoch with a **clean** baseline — drops the
    /// prior loop's audit_log + projection state, replays the
    /// canonical seed bundle, resets the sim_clock to
    /// `epoch_start_date`, unpauses. The daemon's next tick
    /// resumes from `epoch_start_date` against fresh data.
    ///
    /// This is the demo-loop reset: the brewery playground is a
    /// "flea circus" the audience watches, so accumulating state
    /// across loops would poison the visual. The truncate+replay
    /// path is faster than the operator shell script
    /// (`infra/postgres/reset-to-baseline.sh`) since it skips
    /// the DB drop + bootstrap + data-seed steps — typical
    /// runtime is 30-60 seconds vs. 5 minutes.
    ///
    /// In-memory adapters no-op.
    async fn restart_sim_clock_epoch(&self) -> Result<(), JobsError> {
        Ok(())
    }

    // ----- Refused writes -----
    //
    // The denominator for step reliability. A completed step is the
    // only thing the record holds today, and required-at-done
    // validation guarantees every completed step is conformant — so
    // conformance measures 100% and always will. What it cannot see is
    // the attempt that never became a completion. See
    // `crate::refusals` for the classifier and the two readings this
    // is for (unrecovered refusals; distinct actors per error class).

    /// Record a refused step write.
    ///
    /// Recording is a side-channel: it must never turn a refusal the
    /// caller can act on into a 500 it cannot. Callers log the error
    /// and continue.
    async fn record_step_write_refusal(
        &self,
        refusal: &crate::refusals::StepWriteRefusal,
    ) -> Result<(), JobsError> {
        self.record_step_write_refusal_at(refusal, Utc::now()).await
    }

    async fn record_step_write_refusal_at(
        &self,
        refusal: &crate::refusals::StepWriteRefusal,
        now: DateTime<Utc>,
    ) -> Result<(), JobsError>;

    /// Recent refusals, newest first. The read side — without it the
    /// table is a black hole and "let's try it and see how it goes"
    /// has nothing to look at.
    async fn step_write_refusals(
        &self,
        limit: i64,
    ) -> Result<Vec<crate::refusals::RecordedRefusal>, JobsError>;
}

/// Snapshot of the simulated clock for read-side surfaces. All
/// values are derived from clock-api's formula in real time.
#[derive(Debug, Clone, Serialize)]
pub struct SimClockState {
    /// Full sim-time instant. The SPA renders date + HH:MM from
    /// this so the within-day movement of the formula clock is
    /// visible.
    pub now: chrono::DateTime<chrono::Utc>,
    /// Convenience date-only projection for surfaces that only
    /// need the day (appToday()-style consumers).
    pub current_sim_date: chrono::NaiveDate,
    pub epoch_start_date: Option<chrono::NaiveDate>,
    pub epoch_end_date: Option<chrono::NaiveDate>,
    pub paused: bool,
    /// True while the clean-reset path is mid-flight (audit_log
    /// truncate + boss-rebuild-all replay + clock rewind). The
    /// SimClockBadge polls this to render a spinner instead of
    /// the "Restart epoch" button.
    #[serde(default)]
    pub restart_in_progress: bool,
}
