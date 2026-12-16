//! What a refusing gate would have refused, on the log rather than in a
//! process (design 21946380, backlog b0787727; amends rows C and D of
//! design b08725c2).
//!
//! WHY IT EXISTS. The machine gate ([`crate::machine_gate`]) and the
//! policy check's mode (`boss_policy::check_mode`) each earn their
//! `enforce` on a clean window — no would-refuse for 72 hours — and each
//! kept that evidence in a tally in process memory. The boss Deployment
//! is `Recreate` and every train restarts it (26 trains on 2026-09-30),
//! so no tally was ever older than about two hours and the window could
//! never close; an enforce car built on it would either never flip or
//! flip on a reading that watched part of the window. Option (a) of the
//! design, decided 2026-10-01: each would-refuse is a FACT on the log,
//! and the window is a projection over the log.
//!
//! THE GRAIN — one fact per new tally KEY per process, never one per
//! request (Q2 of the design, ratified beside "No per-request events" in
//! docs/architecture-decisions.md). Both gates already key their tallies
//! on a bounded caller shape and spill the rest into an overflow, so the
//! facts are bounded by the key caps times process starts — on a clean
//! estate, none at all:
//!
//! * `<gate>.recording_began` — `{service, mode, since, instance}`, at
//!   every process start and every mode move, `off` included. Silence
//!   alone is never clean: without these a projection cannot tell a
//!   quiet gate from one in `off`, or from a process that never
//!   recorded. `instance` is the process's own id, on every fact it
//!   states. The machine gate's and the actor-role report's (backlog
//!   b13bd730) also carry `roster` — the generation
//!   of the launch record the process was started under and its image's
//!   commit, or why it has none (design 3cc6152a, backlog 14fe115c;
//!   `gate_window::roster_stamp`) — so every watch on the log names the
//!   selection it was kept under, and through `instance` so does every
//!   fact of that process.
//! * `<gate>.recording_ended` — `{instance, lost, unstated, clean}`,
//!   stated at SIGTERM after the queue has drained. A process's watch
//!   joins the next one's only through a CLEAN end; a process that
//!   began and stated none — killed, crashed, or ending while its
//!   database was down — may have lost facts with it, so the window is
//!   clean only from the next process's start (review e4417d48, B1).
//! * `<gate>.facts_lost` — `{count, since}`: facts the queue could not
//!   take, stated once the log takes writes again. Dirties the window.
//! * `<gate>.would_refuse` / `<gate>.refused` — a key's FIRST sighting in
//!   this tally: `would_refuse` while the gate admits it (`report`, or a
//!   degraded `enforce`), `refused` when it did not.
//! * `<gate>.tally_overflowed` — the first sighting past a cap: a
//!   would-refuse that names no one, so a window containing one is never
//!   clean. On the machine gate one per presentation past the whole
//!   tally, and one per source and presentation past a source's share —
//!   including an ASK past its room, which names no asker (design
//!   e3d19d1a q1).
//! * `machine_gate.previous_presented` — a key presenting the `previous`
//!   slot, which every mode admits: what a rotation's revoke drains on
//!   (design point 5), and NOT a would-refuse.
//! * `machine_gate.reader_presented` — a key presenting the probe-reader
//!   credential (design b35c22b4), at its first sighting or past its
//!   source's share: its reads are admitted and its writes refused in
//!   EVERY mode, so `enforce` changes nothing for it and it ends no
//!   clean window. On the log for the reader's own rotation.
//! * `machine_gate.asked` — a key ASKING the gate's accepts route about
//!   one value no slot holds (`machine_gate::asks`; backlog 89fc511e),
//!   at its first sighting. (Past its room an ask is no longer keyed,
//!   and is a `tally_overflowed` — design e3d19d1a q1. A build before
//!   that stated the spill as a KEYLESS `asked` of scope `source`, which
//!   the enforce window reads as the overflow it is — backlog aba44bac.)
//!   A rotation asks
//!   every gate about a value it has just staged, ahead of kubelet's
//!   projection; so may anyone testing a value. Named, so that neither
//!   is invisible, and NOT a would-refuse: an ask is answered `none`
//!   whatever the mode, and a keyed one ends no clean window.
//!
//! TWO HALVES, and neither is the verdict alone (design point 3). The
//! log half is [`window`] over what a [`GateEvidenceLog`] reads back.
//! The LIVE half is each process's tally: a key counted once on the log
//! may keep missing for days inside one process.
//!
//! NO FACT IS FORGIVEN (review e4417d48). A fact the recorder refuses is
//! RETRIED with backoff, never dropped — the live half reads not clean
//! while it waits. A fact the bounded queue cannot take is lost, counted,
//! and stated on the log as `facts_lost` the next time the log takes a
//! write; until then the live half names it, and no tally restart or
//! mode move clears it ([`EvidenceHealth`]). What no live reader can
//! see — a process that dies holding unrecorded facts — shows on the log
//! as a process with no clean end, which breaks the watch. Each degrades
//! to an ERROR line and a not-clean reading, never to silence. The
//! reader that joins the two halves, and the enforce flips that record
//! its answer, are later cars of the design.
//!
//! A THIRD GATE, by the same mechanism (backlog e0bdba74): every
//! service's actor-role report ([`Gate::ActorRole`], `actor_role.*`),
//! whose key is the shape of an observation `enforce` would answer
//! differently ([`actor_role_would_refuse`]). It refuses nothing, so it
//! states no `refused`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::actor::ActorId;
use crate::event::Event;
use crate::machine_gate::Mode;
use crate::port::EventRecorder;
use crate::publisher::EventStamp;

/// The policy tally producer and its health reader derive the same
/// reasons from the same bounded input; strings are never an excuse list.
pub const POLICY_TALLY_KEYS: usize = 1024;
/// How many of the policy tally's keys one source may hold — a
/// sixteenth, as the machine gate's `MAX_KEYS_PER_SOURCE` is of its own
/// (backlog 8a2b216a, the shape 93bcf490 closed there).
pub const POLICY_KEYS_PER_SOURCE: usize = POLICY_TALLY_KEYS / 16;

pub fn policy_tally_reasons(
    mode: Mode,
    rows: usize,
    checks: u64,
    overflow: u64,
    evidence: &EvidenceHealth,
) -> Vec<String> {
    let mut why = Vec::new();
    if mode == Mode::Off {
        why.push("mode `off` records nothing, so its silence is no evidence of anything".into());
    }
    if rows != 0 {
        why.push(format!(
            "{rows} caller shape(s), {checks} check(s), that `enforce` refuses"
        ));
    }
    if overflow != 0 {
        why.push(format!("overflow {overflow}: checks past the tally's bounds ({POLICY_TALLY_KEYS} keys, {POLICY_KEYS_PER_SOURCE} per source), which no row names and may include any — a full tally is never clean"));
    }
    why.extend(evidence.not_clean());
    why
}

/// The actions of an actor-role observation that change nothing: a
/// policy `read`, and the two guard purposes that only choose what a
/// read shows. Every other action — the policy writes, a guard's
/// `admission` and `attribution`, and any door named after this list was
/// written — is a write, so a new door is never read as harmless.
pub const ACTOR_ROLE_READS: [&str; 3] = ["read", "visibility", "selection"];

/// Why `enforce` would answer one actor-role observation differently,
/// or `None` when it would not. ONE definition, for the tally that
/// states a shape's first sighting and for the joined reader that
/// re-judges every live row (`gate_window`): the rule is design
/// abf9eeae's precondition for row H — "zero would-deny for every
/// registered actor and zero unregistered writers" — with two additions
/// in the safe direction, each named by its reason so a reader can tell
/// them apart:
///
/// * `would-deny` — a registered actor whose role of record is refused
///   what its asserted role is allowed. Read from `would_deny`, and from
///   the two answers themselves, because a visibility guard states no
///   `would_deny` and still hides a row.
/// * `would-change-scope` — allowed either way, over a different scope:
///   the request succeeds and returns something else.
/// * `unregistered-writer` — no registry row and not a read
///   ([`ACTOR_ROLE_READS`]): the read-only floor at enforce.
/// * `unjudged` — the comparison could not be made (the registry was
///   unavailable or ambiguous, the row holds no role, policy did not
///   answer for the role of record, the budget ran out). What enforce
///   would have answered is unknown, and no evidence is not a pass.
///
/// `asserted-policy-unavailable` is none of them: the request itself got
/// no answer, so there is no outcome for enforce to change.
pub fn actor_role_would_refuse(
    lookup_status: &str,
    action: &str,
    asserted_allowed: Option<bool>,
    recorded_allowed: Option<bool>,
    would_deny: Option<bool>,
    would_change_scope: Option<bool>,
) -> Option<&'static str> {
    match lookup_status {
        "registered" => {
            if would_deny == Some(true)
                || (asserted_allowed == Some(true) && recorded_allowed == Some(false))
            {
                Some("would-deny")
            } else if would_change_scope == Some(true) {
                Some("would-change-scope")
            } else {
                None
            }
        }
        "unregistered" => (!ACTOR_ROLE_READS.contains(&action)).then_some("unregistered-writer"),
        "asserted-policy-unavailable" => None,
        _ => Some("unjudged"),
    }
}

/// Why a live actor-role tally is not clean — the producer's reasons and
/// the reader's, from one function of the same bounded input.
pub fn actor_role_tally_reasons(
    mode: Mode,
    would_refuse_rows: usize,
    would_refuse_count: u64,
    overflow: u64,
    evidence: &EvidenceHealth,
) -> Vec<String> {
    let mut why = Vec::new();
    if mode == Mode::Off {
        why.push("mode `off` records nothing, so its silence is no evidence of anything".into());
    }
    if would_refuse_rows != 0 {
        why.push(format!(
            "{would_refuse_rows} shape(s), {would_refuse_count} observation(s), that `enforce` answers differently"
        ));
    }
    if overflow != 0 {
        why.push(format!(
            "overflow {overflow}: observations past the tally's bounds, which name no caller and may include any — a full tally is never clean"
        ));
    }
    why.extend(evidence.not_clean());
    why
}

/// Which refusing gate a fact is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Gate {
    /// Every service port's machine-token check (row C, backlog 2710c8fc).
    MachineGate,
    /// The policy check's two open arms (row D, backlog b8e75382).
    PolicyCheck,
    /// Every service's actor-role report: what a request would be
    /// answered if its role were read from the registry instead of
    /// believed from the header (row H, design abf9eeae; backlog
    /// e0bdba74). Report-only: nothing is refused, so it states no
    /// `refused`.
    ActorRole,
}

/// What a fact says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Fact {
    RecordingBegan,
    WouldRefuse,
    Refused,
    TallyOverflowed,
    /// A process stated its end, after its queue drained.
    RecordingEnded,
    /// Facts the queue could not take, stated once the log took writes.
    FactsLost,
    /// The machine gate only.
    PreviousPresented,
    /// The machine gate only: a probe-reader presentation (design
    /// b35c22b4) — reads admitted and writes refused in every mode, so
    /// never a would-refuse.
    ReaderPresented,
    /// The machine gate only: an ASK — one value no slot holds, on a GET
    /// of the accepts route (`machine_gate::asks`; backlog 89fc511e).
    /// Answered and named, and never a would-refuse: it is the question
    /// the route exists for, so a keyed one ends no clean window. One
    /// with no key names no asker and does ([`Gate::dirtied_by`]).
    Asked,
}

impl Fact {
    fn name(self) -> &'static str {
        match self {
            Fact::RecordingBegan => "recording_began",
            Fact::WouldRefuse => "would_refuse",
            Fact::Refused => "refused",
            Fact::TallyOverflowed => "tally_overflowed",
            Fact::RecordingEnded => "recording_ended",
            Fact::FactsLost => "facts_lost",
            Fact::PreviousPresented => "previous_presented",
            Fact::ReaderPresented => "reader_presented",
            Fact::Asked => "asked",
        }
    }

    /// A fact that ends a clean window where it stands. A lost fact
    /// could have been any would-refuse, so it is one.
    pub fn dirties(self) -> bool {
        matches!(
            self,
            Fact::WouldRefuse | Fact::Refused | Fact::TallyOverflowed | Fact::FactsLost
        )
    }
}

impl Gate {
    /// Every gate, in [`KINDS`]' order.
    pub const ALL: [Gate; 3] = [Gate::MachineGate, Gate::PolicyCheck, Gate::ActorRole];

    pub fn prefix(self) -> &'static str {
        match self {
            Gate::MachineGate => "machine_gate",
            Gate::PolicyCheck => "policy.check",
            Gate::ActorRole => "actor_role",
        }
    }

    /// The facts this gate states.
    pub fn facts(self) -> &'static [Fact] {
        match self {
            Gate::MachineGate => &[
                Fact::RecordingBegan,
                Fact::WouldRefuse,
                Fact::Refused,
                Fact::TallyOverflowed,
                Fact::RecordingEnded,
                Fact::FactsLost,
                Fact::PreviousPresented,
                Fact::ReaderPresented,
                Fact::Asked,
            ],
            Gate::PolicyCheck => &[
                Fact::RecordingBegan,
                Fact::WouldRefuse,
                Fact::Refused,
                Fact::TallyOverflowed,
                Fact::RecordingEnded,
                Fact::FactsLost,
            ],
            Gate::ActorRole => &[
                Fact::RecordingBegan,
                Fact::WouldRefuse,
                Fact::TallyOverflowed,
                Fact::RecordingEnded,
                Fact::FactsLost,
            ],
        }
    }

    /// The event kind of `fact` on this gate.
    pub fn kind(self, fact: Fact) -> String {
        format!("{}.{}", self.prefix(), fact.name())
    }

    /// Every kind this gate states — the set a [`GateEvidenceLog`] reads.
    pub fn kinds(self) -> Vec<String> {
        self.facts().iter().map(|f| self.kind(*f)).collect()
    }

    /// The fact `kind` names on this gate, if it is one of its kinds.
    pub fn fact_of(self, kind: &str) -> Option<Fact> {
        self.facts().iter().copied().find(|f| self.kind(*f) == kind)
    }

    /// Does this fact end a clean ENFORCE window where it stands? One
    /// definition for the log's [`window`] and the join's retired-epoch
    /// rule (`gate_window`), as [`DrainedSlot::dirtied_by`] is for a drain.
    ///
    /// Every fact that [`Fact::dirties`] — and an `asked` that carries no
    /// key. A keyed ask is the question the route exists for; an ask with
    /// no key names no asker, which is how a build before design e3d19d1a
    /// stated an asker past its source's share (scope `source`), before
    /// that spill became a `tally_overflowed`. The log keeps what earlier
    /// builds said, and during a roll one is still saying it (review
    /// 42836ede of car 10ea15f6, N1; backlog aba44bac). An ask nobody can
    /// place is no evidence that it named its asker, so it counts too —
    /// and a key places it only when its `presented` parses as an ask,
    /// the fail-closed parse [`DrainedSlot::dirtied_by`] holds a
    /// presentation to. Until backlog ebc09e5b any object under `key`
    /// read as a named asker, `{}` included (review 828fae07, nit 2).
    pub fn dirtied_by(self, e: &Event) -> bool {
        match self.fact_of(&e.kind) {
            Some(Fact::Asked) => {
                serde_json::from_value::<crate::machine_gate::Presented>(
                    e.payload
                        .pointer("/key/presented")
                        .cloned()
                        .unwrap_or(Value::Null),
                )
                .ok()
                    != Some(crate::machine_gate::Presented::Asked)
            }
            fact => fact.is_some_and(Fact::dirties),
        }
    }
}

/// Every kind the gates state, as the `event_kinds` migrations declare
/// them — held equal to that migration's rows by a test in boss-events
/// (`every_gate_evidence_kind_is_registered`), because a fact that lives
/// twice gets an equality test (CLAUDE.md §9a).
pub const KINDS: [&str; 20] = [
    "machine_gate.recording_began",
    "machine_gate.would_refuse",
    "machine_gate.refused",
    "machine_gate.tally_overflowed",
    "machine_gate.recording_ended",
    "machine_gate.facts_lost",
    "machine_gate.previous_presented",
    "machine_gate.reader_presented",
    "machine_gate.asked",
    "policy.check.recording_began",
    "policy.check.would_refuse",
    "policy.check.refused",
    "policy.check.tally_overflowed",
    "policy.check.recording_ended",
    "policy.check.facts_lost",
    "actor_role.recording_began",
    "actor_role.would_refuse",
    "actor_role.tally_overflowed",
    "actor_role.recording_ended",
    "actor_role.facts_lost",
];

/// How many facts may wait for the recorder. A process emits at most a
/// tally's keys plus a handful; past this the recorder is not keeping
/// up, and what does not fit is LOST — counted, stated on the log as
/// `facts_lost` once it takes writes, never waited on: the request path
/// never blocks on the log.
///
/// The machine gate's tally is the largest: three rooms of keys (miss,
/// ask and estate previous), plus its spills and
/// overflows — `machine_gate::FACTS_ONE_TALLY_CAN_STATE`. At 2048 this
/// held exactly the two rooms' keys and nothing past them, so a full
/// tally lost its spill and overflow facts (review of car 1dff2293).
/// It now holds a whole tally and a further room of the next one, which
/// a mode move starts while the recorder may still be draining; the
/// machine gate asserts that at compile time.
pub const QUEUE_DEPTH: usize = 4096;

/// The first and the longest wait between attempts at a fact the
/// recorder refuses. Refused, a fact is retried, never dropped: the
/// outbox refuses while its database is down or full (incident
/// d3c0a67c), and a dropped would-refuse is one the log never holds.
const RETRY_FIRST: std::time::Duration = std::time::Duration::from_millis(500);
const RETRY_MAX: std::time::Duration = std::time::Duration::from_secs(30);

/// How often an outage that is still an outage is said again at ERROR.
/// A recorder that refuses is said when it first does, and an outage
/// said once and silent after was read for a day as a recovered one
/// (backlog 06ae925a) — so while a fact still waits, or a loss is still
/// unstated, the line repeats on this interval until the log takes it.
pub const RESAY_EVERY: std::time::Duration = std::time::Duration::from_secs(600);

/// Say an outage once and then again on the interval, counting the
/// occurrences between statements.
#[derive(Debug, Default)]
pub(crate) struct Said {
    last: Option<std::time::Instant>,
    times: u64,
    unsaid: u64,
}

impl Said {
    /// Return the number of suppressed occurrences if a statement is due.
    /// Say it at the start of a spell and again after [`RESAY_EVERY`].
    pub(crate) fn due(&mut self, first: bool, now: std::time::Instant) -> Option<u64> {
        let due = first
            || self
                .last
                .is_none_or(|last| now.saturating_duration_since(last) >= RESAY_EVERY);
        if due {
            self.last = Some(now);
            self.times = self.times.saturating_add(1);
            Some(std::mem::take(&mut self.unsaid))
        } else {
            self.unsaid = self.unsaid.saturating_add(1);
            None
        }
    }

    #[cfg(test)]
    pub(crate) fn counts(&self) -> (u64, u64) {
        (self.times, self.unsaid)
    }
}

/// How long a process given SIGTERM spends draining its queue and
/// stating its end before it exits regardless. Inside the pod's grace
/// period (30 s); a process that runs out states no clean end, which
/// the window reads as a break in the watch.
const END_GRACE: std::time::Duration = std::time::Duration::from_secs(10);

/// How long one attempt to write the end may take before it is
/// abandoned and tried again. The end used to be ONE unbounded write,
/// while the outbox's `pool.begin()` can wait sqlx's 30 s acquire
/// timeout — past [`END_GRACE`], so a stalled acquire meant the watcher
/// exited the process with no end on the log and no reason anywhere:
/// five of ~108 rolls in 120 h, 0 dead letters (backlog 9f1e4063, run
/// fed61605). An abandoned attempt is retried with the SAME event, so
/// one that lands late is refused by the outbox's unique `event_id`
/// rather than stated twice.
const END_ATTEMPT: std::time::Duration = std::time::Duration::from_secs(2);

/// How long after SIGTERM the end may still be tried: the rest of
/// [`END_GRACE`] is left for the losses stated after it and the exit.
const END_BUDGET: std::time::Duration = END_GRACE.saturating_sub(std::time::Duration::from_secs(2));

/// The pause before the end's first retry, doubling to [`END_RETRY_MAX`].
const END_RETRY_FIRST: std::time::Duration = std::time::Duration::from_millis(100);
const END_RETRY_MAX: std::time::Duration = std::time::Duration::from_secs(1);

/// Spawned hand-offs in this process that have not yet stated their end.
/// The LAST one to finish after SIGTERM exits the process: registering a
/// SIGTERM listener replaces the signal's default (terminate), so the
/// process's exit has to be someone's act, and it must wait for every
/// gate the process holds — every service holds two (its machine gate
/// and its actor-role report), the policy service three. Signal
/// disposition is process-wide by nature, so this count is too.
///
/// THE LIBRARY OWNS SIGTERM IN A GATED BINARY (review c49cb4e1, S2): a
/// binary that registered its own SIGTERM shutdown would be cut short by
/// this exit within milliseconds, in silence. No gated binary does
/// today — jobs, assets and ledger shut down on SIGINT — and the pin
/// `a_gated_binary_does_not_listen_for_sigterm` in boss-testing refuses
/// one that starts to, naming this module as the place to change first.
static OPEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// How often a hand-off that has stated its end, while another in the
/// process still drains, states any miss the server answered since.
const LINGER: std::time::Duration = std::time::Duration::from_millis(50);

/// Whether this process's facts reach the log — the live half's account
/// of its own recording. Counts are since the process started, and NO
/// tally restart or mode move resets them: a loss is cleared only by
/// being stated on the log (review e4417d48, B2).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceHealth {
    /// False when the process was mounted with no recorder (a binary
    /// with no database). Its facts reach no log, so its service never
    /// shows as recording in the log half — the coverage the window
    /// requires names it there.
    pub recorder: bool,
    /// This process's id on every fact it states.
    pub instance: String,
    /// Facts the queue could not take since the process started.
    pub lost: u64,
    /// Of those, how many no `facts_lost` on the log states yet.
    pub unstated: u64,
    /// The recorder refuses a fact right now, which is being retried.
    pub retrying: bool,
    /// The latest reason a fact was refused or lost.
    pub last_error: Option<String>,
}

impl EvidenceHealth {
    /// Why this process's recording is not clean, one reason each.
    pub fn not_clean(&self) -> Vec<String> {
        let why = self.last_error.as_deref().unwrap_or("reason unknown");
        let mut out = Vec::new();
        if self.unstated > 0 {
            out.push(format!(
                "{} fact(s) this process stated are not on the log and no facts_lost says so \
                 yet ({why}) — a would-refuse the log does not hold could be any caller",
                self.unstated
            ));
        }
        if self.retrying {
            out.push(format!(
                "the recorder is refusing a fact, which waits for it ({why})"
            ));
        }
        out
    }
}

struct Inner {
    gate: Gate,
    service: String,
    instance: String,
    tx: Option<tokio::sync::mpsc::Sender<Event>>,
    lost: AtomicU64,
    /// Lost and not yet stated, with the instant of the oldest — under
    /// one lock, so a statement and a new loss cannot pass each other.
    unstated: Mutex<(u64, Option<DateTime<Utc>>)>,
    retrying: std::sync::atomic::AtomicBool,
    last_error: Mutex<Option<String>>,
    said: Mutex<Said>,
    /// What every `recording_began` of this process says about its
    /// launch roster ([`Evidence::state_roster`]); unset, nothing.
    roster: std::sync::OnceLock<Value>,
}

/// One process's hand-off of a gate's facts to the log. Cheap to clone;
/// [`Evidence::emit`] never blocks and never fails the request it
/// describes.
#[derive(Clone)]
pub struct Evidence {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Evidence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Evidence")
            .field("gate", &self.inner.gate)
            .field("service", &self.inner.service)
            .field("health", &self.health())
            .finish()
    }
}

impl Evidence {
    fn with(gate: Gate, service: &str, tx: Option<tokio::sync::mpsc::Sender<Event>>) -> Self {
        Evidence {
            inner: Arc::new(Inner {
                gate,
                service: service.to_string(),
                instance: uuid::Uuid::new_v4().to_string(),
                tx,
                lost: AtomicU64::new(0),
                unstated: Mutex::new((0, None)),
                retrying: std::sync::atomic::AtomicBool::new(false),
                last_error: Mutex::new(None),
                said: Mutex::new(Said::default()),
                roster: std::sync::OnceLock::new(),
            }),
        }
    }

    /// No recorder: facts go to the debug log only, and the health says
    /// `recorder: false`. For a binary with no database and for a gate
    /// built in a test.
    pub fn none(gate: Gate, service: &str) -> Self {
        Self::with(gate, service, None)
    }

    /// Facts handed to the returned receiver — the testable half of
    /// [`Evidence::spawn`].
    pub fn channel(gate: Gate, service: &str) -> (Self, tokio::sync::mpsc::Receiver<Event>) {
        let (tx, rx) = tokio::sync::mpsc::channel(QUEUE_DEPTH);
        (Self::with(gate, service, Some(tx)), rx)
    }

    /// Facts recorded by `recorder` — the outbox, in every binary with a
    /// database — from a task of their own, which ends the process's
    /// watch at SIGTERM: it drains the queue, states `recording_ended`,
    /// and the last such task in the process exits it (within
    /// [`END_GRACE`]). Call it inside the runtime; outside one there is
    /// nothing to drain the queue, so it degrades to [`Evidence::none`]
    /// and says so at ERROR.
    pub fn spawn(gate: Gate, service: &str, recorder: Arc<dyn EventRecorder>) -> Self {
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            tracing::error!(
                service,
                gate = gate.prefix(),
                "gate evidence mounted outside a runtime: its facts reach no log"
            );
            return Self::none(gate, service);
        };
        let (evidence, rx) = Self::channel(gate, service);
        let sink = evidence.clone();
        let open = Open::hold();
        rt.spawn(async move {
            let ended = sink.run(rx, Arc::clone(&recorder), terminated()).await;
            // Done: the last hand-off still open exits the process here.
            drop(open);
            if ended {
                // Another hand-off in this process is still draining,
                // and the server still answers: a miss now is counted as
                // lost, and stated until the process exits.
                loop {
                    tokio::time::sleep(LINGER).await;
                    sink.state_losses(recorder.as_ref()).await;
                }
            }
        });
        evidence
    }

    /// The hand-off's task: record each fact in order, retrying one the
    /// recorder refuses; state any losses once the log takes a write;
    /// and when `shutdown` completes, drain what is queued and state the
    /// end. Answers whether it ended that way (rather than by every
    /// sender dropping, which only a test does).
    pub async fn run<S>(
        &self,
        mut rx: tokio::sync::mpsc::Receiver<Event>,
        recorder: Arc<dyn EventRecorder>,
        shutdown: S,
    ) -> bool
    where
        S: std::future::Future<Output = ()> + Send,
    {
        tokio::pin!(shutdown);
        let mut closing = false;
        // When SIGTERM reached this hand-off: the end's budget runs from
        // here, because the drain spends the same grace.
        let mut closing_at: Option<tokio::time::Instant> = None;
        loop {
            let event = if closing {
                match rx.try_recv() {
                    Ok(e) => e,
                    Err(_) => break,
                }
            } else {
                tokio::select! {
                    biased;
                    e = rx.recv() => match e {
                        Some(e) => e,
                        None => return false,
                    },
                    () = &mut shutdown => {
                        // Closed BEFORE the drain, so a miss the server
                        // answers from here on is counted as lost, not
                        // queued where nobody reads again (review
                        // c49cb4e1, D2).
                        rx.close();
                        closing = true;
                        closing_at.get_or_insert_with(tokio::time::Instant::now);
                        continue;
                    }
                }
            };
            let mut wait = RETRY_FIRST;
            loop {
                match recorder.record(&event).await {
                    Ok(()) => {
                        self.inner.retrying.store(false, Ordering::SeqCst);
                        break;
                    }
                    Err(e) if closing => {
                        self.lose(
                            &event,
                            &format!("the process is ending and the recorder refuses it: {e}"),
                        );
                        break;
                    }
                    Err(e) => {
                        self.refused(&event, &e);
                        tokio::select! {
                            () = tokio::time::sleep(wait) => {}
                            () = &mut shutdown => {
                                rx.close();
                                closing = true;
                                closing_at.get_or_insert_with(tokio::time::Instant::now);
                            }
                        }
                        wait = (wait * 2).min(RETRY_MAX);
                    }
                }
            }
            self.state_losses(recorder.as_ref()).await;
        }
        self.state_losses(recorder.as_ref()).await;
        let since = closing_at.unwrap_or_else(tokio::time::Instant::now);
        self.end(recorder.as_ref(), since + END_BUDGET).await;
        // A miss counted while the end was being written is stated
        // AFTER it, where it dirties the window: the end's `clean` was
        // true only of what it saw.
        self.state_losses(recorder.as_ref()).await;
        true
    }

    pub fn gate(&self) -> Gate {
        self.inner.gate
    }

    pub fn service(&self) -> &str {
        &self.inner.service
    }

    pub fn health(&self) -> EvidenceHealth {
        EvidenceHealth {
            recorder: self.inner.tx.is_some(),
            instance: self.inner.instance.clone(),
            lost: self.inner.lost.load(Ordering::SeqCst),
            unstated: self.unstated().0,
            retrying: self.inner.retrying.load(Ordering::SeqCst),
            last_error: self
                .inner
                .last_error
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        }
    }

    fn unstated(&self) -> std::sync::MutexGuard<'_, (u64, Option<DateTime<Utc>>)> {
        self.inner
            .unstated
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn note_error(&self, why: &str) {
        *self
            .inner
            .last_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(why.to_string());
    }

    /// A fact the recorder refused, about to be tried again.
    fn refused(&self, event: &Event, why: &str) {
        self.refused_at(event, why, std::time::Instant::now());
    }

    /// Said at the outage's first refusal and again every
    /// [`RESAY_EVERY`] while it lasts — never once and then silence.
    fn refused_at(&self, event: &Event, why: &str, now: std::time::Instant) {
        let first = !self.inner.retrying.swap(true, Ordering::SeqCst);
        self.note_error(why);
        if self.say(first, now) {
            tracing::error!(
                kind = %event.kind,
                service = %self.inner.service,
                gate = self.inner.gate.prefix(),
                why,
                "gate evidence refused by the recorder — retrying; the live tally reads not \
                 clean until the log takes it (said again every {RESAY_EVERY:?} while it lasts)"
            );
        }
    }

    fn say(&self, first: bool, now: std::time::Instant) -> bool {
        self.inner
            .said
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .due(first, now)
            .is_some()
    }

    /// How many times this process has said, at ERROR, that its recorder
    /// refuses a fact or that a loss is still unstated.
    pub fn outage_statements(&self) -> u64 {
        self.inner
            .said
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .times
    }

    /// A fact that will never reach the log: counted, and owed to it as
    /// a `facts_lost`.
    fn lose(&self, event: &Event, why: &str) {
        self.note_error(why);
        self.inner.lost.fetch_add(1, Ordering::SeqCst);
        let mut unstated = self.unstated();
        unstated.0 += 1;
        unstated.1.get_or_insert(event.timestamp);
        drop(unstated);
        // The line is the record until the log takes the loss: degrade
        // to it, never to silence.
        tracing::error!(
            kind = %event.kind,
            service = %self.inner.service,
            payload = %event.payload,
            why,
            "gate evidence LOST — the live tally reads not clean until a facts_lost is on the log"
        );
    }

    /// The event for `fact`, stamped with this service, its automation
    /// actor and this process's instance.
    fn event(&self, fact: Fact, fields: Value) -> Event {
        let mut payload = fields;
        if let Value::Object(map) = &mut payload {
            map.insert("service".into(), json!(self.inner.service));
            map.insert("instance".into(), json!(self.inner.instance));
        }
        // The record stamp every live emit takes: wall time, and the
        // service's own automation actor.
        EventStamp::new(
            self.inner.service.clone(),
            ActorId::Automation(self.inner.service.clone()),
        )
        .event(&self.inner.gate.kind(fact), payload)
    }

    /// State every loss not yet on the log as one `facts_lost`. The
    /// count leaves the live half only once the log holds it.
    async fn state_losses(&self, recorder: &dyn EventRecorder) {
        let (count, since) = *self.unstated();
        if count == 0 {
            return;
        }
        let fact = self.event(Fact::FactsLost, json!({ "count": count, "since": since }));
        match recorder.record(&fact).await {
            Ok(()) => {
                let mut unstated = self.unstated();
                unstated.0 -= count;
                if unstated.0 == 0 {
                    unstated.1 = None;
                }
            }
            Err(e) => {
                self.note_error(&format!("stating {count} lost fact(s): {e}"));
                // `lose` said each loss once; while the log still will
                // not take the statement, say that on the interval too.
                if self.say(false, std::time::Instant::now()) {
                    tracing::error!(
                        service = %self.inner.service,
                        gate = self.inner.gate.prefix(),
                        error = %e,
                        "gate evidence: {count} lost fact(s) are still not stated on the log"
                    );
                }
            }
        }
    }

    /// `recording_ended`: clean only when nothing this process stated is
    /// missing from the log without a `facts_lost` saying so. Each
    /// attempt is bounded by [`END_ATTEMPT`] and retried with backoff
    /// until `deadline` (backlog 9f1e4063); the end always gets one whole
    /// attempt, however much of the budget the drain spent. When none
    /// lands, the reason — every attempt, how it ended, after how long —
    /// is said at ERROR and kept as the health's `last_error`.
    async fn end(&self, recorder: &dyn EventRecorder, deadline: tokio::time::Instant) {
        let health = self.health();
        let fact = self.event(
            Fact::RecordingEnded,
            json!({
                "lost": health.lost,
                "unstated": health.unstated,
                "clean": health.unstated == 0,
            }),
        );
        let began = tokio::time::Instant::now();
        let deadline = deadline.max(began + END_ATTEMPT);
        let mut tried: Vec<String> = Vec::new();
        let mut wait = END_RETRY_FIRST;
        loop {
            let start = tokio::time::Instant::now();
            let bound = END_ATTEMPT.min(deadline.saturating_duration_since(start));
            let n = tried.len() + 1;
            match tokio::time::timeout(bound, recorder.record(&fact)).await {
                Ok(Ok(())) => {
                    if !tried.is_empty() {
                        tracing::warn!(
                            service = %self.inner.service,
                            gate = self.inner.gate.prefix(),
                            "gate evidence: this process's end is on the log on attempt {n}, \
                             {:?} after it was first tried: {}",
                            began.elapsed(),
                            tried.join("; ")
                        );
                    }
                    return;
                }
                Ok(Err(e)) => tried.push(format!(
                    "attempt {n} refused after {:?}: {e}",
                    start.elapsed()
                )),
                Err(_) => tried.push(format!("attempt {n} timed out after {bound:?}")),
            }
            if tokio::time::Instant::now() + wait >= deadline {
                break;
            }
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(END_RETRY_MAX);
        }
        let why = format!(
            "this process's end is NOT on the log, so its watch reads broken: {} attempt(s) \
             over {:?}, inside the {END_BUDGET:?} the end has after SIGTERM — {} (a timed-out \
             attempt may still have landed; a later refusal for a duplicate event_id {} says it did)",
            tried.len(),
            began.elapsed(),
            tried.join("; "),
            fact.id
        );
        self.note_error(&why);
        tracing::error!(
            service = %self.inner.service,
            gate = self.inner.gate.prefix(),
            instance = %self.inner.instance,
            "gate evidence: {why}"
        );
    }

    /// State `fact` with `fields` (an object), stamped with this
    /// service, its automation actor and this process's instance.
    pub fn emit(&self, fact: Fact, fields: Value) {
        let event = self.event(fact, fields);
        let Some(tx) = &self.inner.tx else {
            tracing::debug!(kind = %event.kind, payload = %event.payload, "gate evidence (no recorder)");
            return;
        };
        if let Err(e) = tx.try_send(event) {
            let (why, event) = match e {
                tokio::sync::mpsc::error::TrySendError::Full(ev) => {
                    ("the queue to the recorder is full", ev)
                }
                tokio::sync::mpsc::error::TrySendError::Closed(ev) => {
                    ("the recorder's task has stopped", ev)
                }
            };
            self.lose(&event, why);
        }
    }

    /// What this process says about the launch roster it was started
    /// under, stated on EVERY `recording_began` from here on — the
    /// start and each mode move (design 3cc6152a; backlog 14fe115c).
    /// The stamp is `gate_window::roster_stamp`'s: a generation, or why
    /// there is none. Set once, where the gate is mounted, before the
    /// first start is stated; a second call changes nothing, because a
    /// process is launched under one record.
    pub fn state_roster(&self, stamp: Value) {
        let _ = self.inner.roster.set(stamp);
    }

    /// `<gate>.recording_began`: the gate records in `mode` from `since`.
    pub fn recording_began(&self, mode: Mode, since: DateTime<Utc>) {
        let mut fields = json!({ "mode": mode, "since": since });
        if let Some(stamp) = self.inner.roster.get() {
            fields[crate::gate_window::ROSTER_FIELD] = stamp.clone();
        }
        self.emit(Fact::RecordingBegan, fields);
    }
}

/// Whether this process has had SIGTERM — set by the watcher thread,
/// read by every hand-off in whatever runtime it runs.
static TERM: std::sync::OnceLock<tokio::sync::watch::Sender<bool>> = std::sync::OnceLock::new();

fn term() -> &'static tokio::sync::watch::Sender<bool> {
    TERM.get_or_init(|| tokio::sync::watch::channel(false).0)
}

/// One open hand-off, counted in [`OPEN`] for as long as it lives —
/// however its task ends: finished, panicked, or cancelled by its
/// runtime dropping. Dropped after SIGTERM as the last one open, it
/// exits the process; so a hand-off that is gone never leaves SIGTERM
/// waiting on it (review c49cb4e1, S4).
struct Open;

/// Keep a service's owned work inside the gate-evidence termination lifecycle.
/// Hold before mounting gates or serving requests. After shutdown is requested,
/// close admission and join actual work before calling [`Self::finish`]. The
/// existing emergency [`END_GRACE`] still applies; this is not a longer budget.
pub struct ShutdownGuard {
    _open: Open,
}

impl ShutdownGuard {
    pub fn hold() -> Self {
        Self {
            _open: Open::hold(),
        }
    }

    /// Observe the process's one termination watcher, or an ordinary interrupt.
    /// Registering another termination listener races the last evidence drain.
    pub async fn requested(&self) {
        let interrupt = async {
            if let Err(error) = tokio::signal::ctrl_c().await {
                tracing::warn!(%error, "process interrupt signal unavailable");
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            () = interrupt => {},
            () = terminated() => {},
        }
    }

    /// Release joined service work, retaining the runtime for evidence still
    /// draining on termination. The last hand-off (or existing grace watchdog)
    /// owns exit 143; returning early would cancel that hand-off's actual task.
    pub async fn finish(self) {
        let terminating = *term().borrow();
        drop(self);
        if terminating {
            std::future::pending::<()>().await;
        }
    }
}

impl Open {
    fn hold() -> Self {
        watch_for_sigterm();
        OPEN.fetch_add(1, Ordering::SeqCst);
        Open
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        if OPEN.fetch_sub(1, Ordering::SeqCst) == 1 && *term().borrow() {
            // 128 + SIGTERM: what the default disposition the watcher
            // replaced would have left.
            std::process::exit(143);
        }
    }
}

/// Starts, once per process, the thread that owns SIGTERM: on its own
/// runtime, so it outlives any runtime a hand-off ran in. At SIGTERM it
/// tells every hand-off to end; it exits the process at once when none
/// is open, else after [`END_GRACE`] whatever is still draining. Where
/// no listener can be registered SIGTERM keeps its default, and the
/// process ends stating no end — which the window reads as a break,
/// loud, never clean.
fn watch_for_sigterm() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        #[cfg(unix)]
        let spawned = std::thread::Builder::new()
            .name("gate-evidence-sigterm".into())
            .spawn(|| {
                use tokio::signal::unix::{SignalKind, signal};
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        tracing::error!(error = %e, "gate evidence cannot watch for SIGTERM");
                        return;
                    }
                };
                rt.block_on(async {
                    let mut sigterm = match signal(SignalKind::terminate()) {
                        Ok(s) => s,
                        Err(e) => {
                            tracing::error!(
                                error = %e,
                                "gate evidence cannot listen for SIGTERM: this process will end \
                                 stating no end, and its watch will read broken"
                            );
                            return;
                        }
                    };
                    sigterm.recv().await;
                    term().send_replace(true);
                    if OPEN.load(Ordering::SeqCst) == 0 {
                        std::process::exit(143);
                    }
                    tokio::time::sleep(END_GRACE).await;
                    tracing::error!(
                        "gate evidence did not state its end within {END_GRACE:?} of SIGTERM; \
                         exiting anyway — this process's watch reads broken"
                    );
                    std::process::exit(143);
                });
            });
        #[cfg(unix)]
        if let Err(e) = spawned {
            tracing::error!(error = %e, "gate evidence cannot start its SIGTERM watcher");
        }
    });
}

/// Completes once this process has had SIGTERM.
async fn terminated() {
    let mut told = term().subscribe();
    if told.wait_for(|t| *t).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// The port the log half reads: the facts one gate stated.
#[async_trait]
pub trait GateEvidenceLog: Send + Sync {
    /// Every fact at or after `from`, plus each service's latest start
    /// before `from` and the facts of that opening epoch. An old first
    /// sighting may have an unknown final usage time inside the window;
    /// retaining the epoch prevents a restart from erasing it. Sorted by
    /// timestamp then immutable id. A count or byte bound refuses the
    /// complete read rather than returning a prefix as clean evidence.
    async fn facts(&self, gate: Gate, from: DateTime<Utc>) -> Result<Vec<Event>, String>;
}

/// A read either conserves the whole bounded population or refuses.
/// A limit is never permission to call a truncated clean subset complete.
pub const MAX_WINDOW_FACTS: usize = 65_536;
pub const MAX_WINDOW_FACT_BYTES: usize = 8 * 1024 * 1024;

/// Incremental complete-read accounting, shared by the log adapters.
/// Crossing either bound refuses the entire answer, never its tail.
#[derive(Default)]
pub struct FactReadBound {
    count: usize,
    bytes: usize,
}

impl FactReadBound {
    pub fn observe(&mut self, event: &Event) -> Result<(), String> {
        self.count += 1;
        let bytes = serde_json::to_vec(event)
            .map_err(|e| format!("gate fact cannot be encoded: {e}"))?
            .len();
        self.bytes = self.bytes.saturating_add(bytes);
        if self.count > MAX_WINDOW_FACTS || self.bytes > MAX_WINDOW_FACT_BYTES {
            return Err(format!(
                "gate evidence exceeds complete-read bounds ({MAX_WINDOW_FACTS} facts, {MAX_WINDOW_FACT_BYTES} bytes)"
            ));
        }
        Ok(())
    }
}

/// The log as a list of events — the double every reader's test asks.
#[derive(Clone, Debug, Default)]
pub struct InMemoryGateEvidence {
    events: Vec<Event>,
}

impl InMemoryGateEvidence {
    pub fn new(events: Vec<Event>) -> Self {
        InMemoryGateEvidence { events }
    }
}

fn service_of(e: &Event) -> Option<&str> {
    e.payload.get("service").and_then(Value::as_str)
}

#[async_trait]
impl GateEvidenceLog for InMemoryGateEvidence {
    async fn facts(&self, gate: Gate, from: DateTime<Utc>) -> Result<Vec<Event>, String> {
        let began = gate.kind(Fact::RecordingBegan);
        let order = |a: &Event, b: &Event| (a.timestamp, a.id).cmp(&(b.timestamp, b.id));
        let mut out: Vec<Event> = self
            .events
            .iter()
            .filter(|e| e.timestamp >= from && gate.fact_of(&e.kind).is_some())
            .cloned()
            .collect();
        let mut before: std::collections::BTreeMap<Option<&str>, &Event> = Default::default();
        for e in self
            .events
            .iter()
            .filter(|e| e.timestamp < from && e.kind == began)
        {
            let slot = before.entry(service_of(e)).or_insert(e);
            if order(e, slot).is_gt() {
                *slot = e;
            }
        }
        // The opening epoch's first sightings may precede the read, while
        // their unrecorded final use overlaps it. Preserve that uncertainty.
        out.extend(
            self.events
                .iter()
                .filter(|event| {
                    event.timestamp < from
                        && event.kind != began
                        && gate.fact_of(&event.kind).is_some()
                        && before
                            .get(&service_of(event))
                            .is_some_and(|start| event.timestamp >= start.timestamp)
                })
                .cloned(),
        );
        out.extend(before.into_values().cloned());
        out.sort_by(order);
        let mut bound = FactReadBound::default();
        for event in &out {
            bound.observe(event)?;
        }
        Ok(out)
    }
}

/// One service's watch over the window, as the log states it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Coverage {
    pub service: String,
    /// Since when the log shows this service recording, without a break,
    /// in a mode other than `off`; `None` when it does not reach now.
    pub recording_since: Option<DateTime<Utc>>,
    /// Why it does not, when it does not.
    pub gap: Option<String>,
    /// Why the watch starts where it does, when the log holds an
    /// earlier one it does not join: a process that stated no clean end,
    /// a stretch of `off`, an unreadable start.
    pub started_after: Option<String>,
}

/// A fact that ended a clean window: who would have been (or was)
/// refused, as the log names them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Dirty {
    pub at: DateTime<Utc>,
    pub kind: String,
    pub payload: Value,
}

/// The LOG half of a gate's clean window. Never the verdict alone: a
/// key is stated once per process, so a caller that keeps missing
/// inside one long-lived process is named here once, and only that
/// process's live tally says it is still missing (design point 3).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Window {
    pub gate: Gate,
    /// The earliest instant read: nothing before it is judged, so the
    /// window is clean at most since here.
    pub from: DateTime<Utc>,
    pub now: DateTime<Utc>,
    /// Since when the log holds no would-refuse, no refusal and no
    /// overflow for this gate, with every service named recording
    /// throughout; `None` when some service's watch does not reach now.
    pub log_clean_since: Option<DateTime<Utc>>,
    /// Every would-refuse, refusal and overflow read, oldest first.
    pub dirty: Vec<Dirty>,
    pub coverage: Vec<Coverage>,
    /// Why the log half is not clean now — empty when it is.
    pub not_clean: Vec<String>,
}

impl Window {
    /// How long the log half has been clean at `now`.
    pub fn clean_for(&self) -> Option<Duration> {
        self.log_clean_since.map(|s| self.now - s)
    }
}

/// The mode a `recording_began` names, from when, and by which process;
/// `None` when the payload is not one — which the window reads as a
/// break, never as a watch.
fn began_of(e: &Event) -> Option<(Mode, DateTime<Utc>, &str)> {
    let mode = serde_json::from_value(e.payload.get("mode")?.clone()).ok()?;
    let since = serde_json::from_value(e.payload.get("since")?.clone()).ok()?;
    let instance = e.payload.get("instance")?.as_str()?;
    Some((mode, since, instance))
}

/// The longest stretch between one process's clean end and the next
/// start that a restart explains: the `Recreate` roll — the old pod
/// gone, the image pulled, the new one booted — measured in minutes
/// (boss.yaml calls it "a two-minute outage"). A wider stretch is a
/// break: a process may have lived in it with nothing on the log, its
/// start refused by a full disk and its end never written (review
/// c49cb4e1, D1). A whole-pod outage longer than this only shortens
/// the window, which is the safe direction.
pub const MAX_RESTART_GAP: Duration = Duration::minutes(10);

/// One service's unbroken watch, read newest first: the live process's
/// starts and mode moves, then each earlier process's, joined only
/// across a CLEAN `recording_ended` (review e4417d48, B1) and never
/// across `off` or an unreadable start.
fn coverage_of(gate: Gate, service: &str, facts: &[Event]) -> Coverage {
    let began_kind = gate.kind(Fact::RecordingBegan);
    let ended_kind = gate.kind(Fact::RecordingEnded);
    // A watch is read from facts the service itself stated — its source
    // — never from a payload that only names it (review c49cb4e1).
    let mine = |e: &&Event| service_of(e) == Some(service) && e.source == service;
    let mut began: Vec<&Event> = facts
        .iter()
        .filter(|e| e.kind == began_kind)
        .filter(mine)
        .collect();
    began.sort_by_key(|e| (e.timestamp, e.id));
    // Each process's end: clean only if every end it stated says so, and
    // when it was stated (the latest).
    let mut ends: std::collections::HashMap<&str, (bool, DateTime<Utc>)> = Default::default();
    for e in facts.iter().filter(|e| e.kind == ended_kind).filter(mine) {
        let instance = e
            .payload
            .get("instance")
            .and_then(Value::as_str)
            .unwrap_or("");
        let clean = e.payload.get("clean").and_then(Value::as_bool) == Some(true);
        let slot = ends.entry(instance).or_insert((true, e.timestamp));
        *slot = (slot.0 && clean, slot.1.max(e.timestamp));
    }
    let mut since = None;
    let mut gap = Some(format!(
        "no `{began_kind}` from `{service}` on the log: it has never recorded here"
    ));
    let mut started_after = None;
    let mut current: Option<&str> = None;
    for e in began.iter().rev() {
        let Some((mode, at, instance)) = began_of(e) else {
            let why = format!("`{service}`'s `{began_kind}` {} is unreadable", e.id);
            if since.is_none() {
                gap = Some(why);
            } else {
                started_after = Some(why);
            }
            break;
        };
        match current {
            None if ends.contains_key(instance) => {
                gap = Some(format!(
                    "`{service}`'s latest process `{instance}` stated its end and none has \
                     begun since: nothing is recording"
                ));
                break;
            }
            Some(cur) if cur != instance => match (ends.get(instance), since) {
                (Some((true, end)), Some(next)) if next - *end <= MAX_RESTART_GAP => {}
                (Some((true, end)), Some(next)) => {
                    started_after = Some(format!(
                        "`{service}` stated nothing from process `{instance}`'s clean end at \
                         {end} until the next start at {next}, a gap longer than a restart \
                         ({MAX_RESTART_GAP}) — a process may have lived in it with nothing on \
                         the log — so the watch starts with the next start"
                    ));
                    break;
                }
                _ => {
                    started_after = Some(format!(
                        "process `{instance}` of `{service}` (recording since {at}) stated no \
                         clean end — it may have died holding facts the log never took — so \
                         the watch starts with the process after it"
                    ));
                    break;
                }
            },
            _ => {}
        }
        if mode == Mode::Off {
            let why = format!("`{service}` recorded in `off` from {at}: off watches nothing");
            if since.is_none() {
                gap = Some(why);
            } else {
                started_after = Some(why);
            }
            break;
        }
        since = Some(at);
        gap = None;
        current = Some(instance);
    }
    Coverage {
        service: service.to_string(),
        recording_since: since,
        gap,
        started_after,
    }
}

/// The log half of `gate`'s window at `now`, from `facts` as a
/// [`GateEvidenceLog`] answers them for `from`, for the gated `services`
/// a reader holds the gate to. A pure function of the log.
pub fn window(
    gate: Gate,
    services: &[&str],
    from: DateTime<Utc>,
    now: DateTime<Utc>,
    facts: &[Event],
) -> Window {
    window_selected(gate, services, from, now, facts, |e| gate.dirtied_by(e))
}

/// Which of a machine gate's two slot sets a drain waits out the
/// `previous` of: the estate token's, or the probe-reader credential's
/// (design b35c22b4; backlog d26515c5). A rotation blanks `previous` only
/// once nothing has presented it for a whole window, and the two sets
/// state that presentation differently: the estate's is its own fact,
/// `previous_presented`; the reader's is a `reader_presented` whose key
/// names the slot, because a probe-reader read is one fact whichever of
/// its slots it matched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrainedSlot {
    Estate,
    Reader,
}

impl DrainedSlot {
    /// What a tally row or a fact's key names a presentation of this
    /// set's `previous`.
    pub fn presented(self) -> crate::machine_gate::Presented {
        match self {
            DrainedSlot::Estate => crate::machine_gate::Presented::Previous,
            DrainedSlot::Reader => crate::machine_gate::Presented::ReaderPrevious,
        }
    }

    /// Does this fact leave the drain unproven? One definition for the
    /// log's window and for the join's retired-epoch rule, which held it
    /// as two copies of one match while there was one set to drain.
    ///
    /// A `reader_presented` counts against the reader's drain when its
    /// key (or, past a source's share, the fact itself) names
    /// `reader.previous` — and when it names nothing readable, because a
    /// presentation nobody can place may be the old value: no evidence is
    /// not a pass. It never counts against the estate's drain, and a
    /// `previous_presented` never counts against the reader's.
    pub(crate) fn dirtied_by(self, gate: Gate, e: &Event) -> bool {
        use crate::machine_gate::Presented;
        let stated = |v: Option<&Value>| {
            serde_json::from_value::<Presented>(v.cloned().unwrap_or(Value::Null)).ok()
        };
        match gate.fact_of(&e.kind) {
            Some(Fact::FactsLost) => true,
            Some(Fact::PreviousPresented) => self == DrainedSlot::Estate,
            Some(Fact::ReaderPresented) => {
                self == DrainedSlot::Reader
                    && stated(
                        e.payload
                            .pointer("/key/presented")
                            .or_else(|| e.payload.get("presented")),
                    )
                    .is_none_or(|p| p == self.presented())
            }
            Some(Fact::TallyOverflowed) => {
                let known_scope = match e.payload.get("scope").and_then(Value::as_str) {
                    Some("tally") => true,
                    Some("source") => e
                        .payload
                        .get("source")
                        .and_then(Value::as_str)
                        .is_some_and(|source| !source.is_empty()),
                    _ => false,
                };
                !known_scope
                    || stated(e.payload.get("presented")).is_none_or(|p| p == self.presented())
            }
            _ => false,
        }
    }
}

/// A previous-slot drain shares recording coverage with enforcement, but
/// an unrelated token miss cannot say that the previous value is used:
/// only the facts that say `drained`'s `previous` was presented, or that
/// one may be hidden, end it. For [`DrainedSlot::Estate`] this is the
/// `previous_window` it replaced, fact for fact.
pub fn drain_window(
    drained: DrainedSlot,
    services: &[&str],
    from: DateTime<Utc>,
    now: DateTime<Utc>,
    facts: &[Event],
) -> Window {
    let gate = Gate::MachineGate;
    window_selected(gate, services, from, now, facts, |e| {
        drained.dirtied_by(gate, e)
    })
}

/// Findings are the policy alarm's output, while lost facts still
/// prevent it from establishing a complete watch for recovery.
pub fn policy_watch_window(
    services: &[&str],
    from: DateTime<Utc>,
    now: DateTime<Utc>,
    facts: &[Event],
) -> Window {
    window_selected(Gate::PolicyCheck, services, from, now, facts, |event| {
        Gate::PolicyCheck.fact_of(&event.kind) == Some(Fact::FactsLost)
    })
}

fn window_selected(
    gate: Gate,
    services: &[&str],
    from: DateTime<Utc>,
    now: DateTime<Utc>,
    facts: &[Event],
    selected: impl Fn(&Event) -> bool,
) -> Window {
    let dirty: Vec<Dirty> = facts
        .iter()
        .filter(|e| e.timestamp >= from && selected(e))
        .map(|e| Dirty {
            at: e.timestamp,
            kind: e.kind.clone(),
            payload: e.payload.clone(),
        })
        .collect();
    let coverage: Vec<Coverage> = services
        .iter()
        .map(|service| coverage_of(gate, service, facts))
        .collect();

    // A watch that does not reach now is the only thing that leaves NO
    // clean instant. A dirtying fact does not: it moves the instant to
    // just after itself, and `dirty` names it.
    let mut not_clean: Vec<String> = coverage.iter().filter_map(|c| c.gap.clone()).collect();
    if services.is_empty() {
        not_clean.push("no service was named, so nothing was shown to be watched".to_string());
    }
    let log_clean_since = not_clean.is_empty().then(|| {
        // The latest of: the read's own start, every service's watch,
        // and the instant after the latest dirtying fact.
        let watched = coverage.iter().filter_map(|c| c.recording_since).max();
        let after_dirty = dirty.iter().map(|d| d.at + Duration::microseconds(1)).max();
        [from]
            .into_iter()
            .chain(watched)
            .chain(after_dirty)
            .max()
            .unwrap_or(from)
    });
    Window {
        gate,
        from,
        now,
        log_clean_since,
        dirty,
        coverage,
        not_clean,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn a_throttled_line_is_due_first_then_once_per_interval_with_its_count() {
        use std::time::{Duration, Instant};

        let t0 = Instant::now();
        let mut said = Said::default();
        assert_eq!(said.due(false, t0), Some(0));
        assert_eq!(said.due(false, t0 + Duration::from_secs(1)), None);
        assert_eq!(said.due(false, t0 + Duration::from_secs(2)), None);
        assert_eq!(said.due(false, t0 + RESAY_EVERY), Some(2));
        assert_eq!(
            said.due(false, t0 + RESAY_EVERY + Duration::from_secs(1)),
            None
        );
        assert_eq!(said.counts(), (2, 1));
    }

    fn at(h: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 1, h, 0, 0).unwrap()
    }

    /// Backlog ebc09e5b (review 828fae07, nit 2). An ask is clean only
    /// when its key places it AS an ask: any object under `key` — `{}`,
    /// or a key presenting something else — used to read as a named
    /// asker. The same fail-closed parse `DrainedSlot::dirtied_by` holds
    /// a presentation to.
    #[test]
    fn an_ask_is_clean_only_when_its_key_parses_as_asked() {
        let gate = Gate::MachineGate;
        let asked = |payload: Value| Event::new("policy", gate.kind(Fact::Asked), payload, at(1));
        assert!(
            !gate.dirtied_by(&asked(json!({"key":{"peer":"10.20.0.66","user":"u",
            "method":"GET","route":"/api/machine-gate/accepts","presented":"asked"}})))
        );
        for key in [
            json!({}),
            json!({"presented":"previous"}),
            json!({"presented":"not-a-presentation"}),
            json!({"presented":null}),
            json!("asked"),
        ] {
            assert!(
                gate.dirtied_by(&asked(json!({ "key": key }))),
                "an ask whose key does not parse as asked names no asker: {key}"
            );
        }
        assert!(gate.dirtied_by(&asked(json!({"scope":"source","presented":"asked"}))));
    }

    #[tokio::test]
    async fn an_over_bound_fact_population_is_unavailable_not_a_clean_subset() {
        let records = (0..65_537)
            .map(|_| Event::new("policy", "policy.check.recording_began", json!({}), at(1)))
            .collect();
        let read = InMemoryGateEvidence::new(records)
            .facts(Gate::PolicyCheck, at(0))
            .await;
        assert!(
            read.is_err(),
            "an incomplete bounded population must never answer as complete"
        );
    }

    #[tokio::test]
    async fn an_over_byte_bound_population_is_unavailable_even_with_one_record() {
        let records = vec![Event::new(
            "policy",
            "policy.check.would_refuse",
            json!({"oversized": "x".repeat(8 * 1024 * 1024)}),
            at(1),
        )];
        assert!(
            InMemoryGateEvidence::new(records)
                .facts(Gate::PolicyCheck, at(0))
                .await
                .is_err()
        );
    }

    fn fact(gate: Gate, fact: Fact, service: &str, when: DateTime<Utc>, fields: Value) -> Event {
        let mut payload = fields;
        payload["service"] = json!(service);
        Event::new(service, gate.kind(fact), payload, when)
    }

    /// A start or mode move of the one process `p1` — the fixture most
    /// cases need, where every move is inside one process's life.
    fn began(service: &str, mode: Mode, since: DateTime<Utc>) -> Event {
        began_by(service, mode, since, "p1")
    }

    fn began_by(service: &str, mode: Mode, since: DateTime<Utc>, instance: &str) -> Event {
        fact(
            Gate::MachineGate,
            Fact::RecordingBegan,
            service,
            since,
            json!({"mode": mode, "since": since, "instance": instance}),
        )
    }

    /// Review e4417d48, B1: process `a` began recording at 01:00 and
    /// left no clean end — it may have lost a would-refuse while its
    /// database was down and then died with it. Process `b` began at
    /// 03:00. The log holds two `report` starts and nothing else, and
    /// chained as one watch they read clean since 01:00 over the loss.
    /// A process that stated no clean end ends the watch: clean from
    /// the next process's start, and never across it.
    #[test]
    fn a_process_that_stated_no_clean_end_breaks_the_watch() {
        let facts = vec![
            began_by("jobs", Mode::Report, at(1), "a"),
            began_by("jobs", Mode::Report, at(3), "b"),
        ];
        let w = window(Gate::MachineGate, &["jobs"], at(0), at(9), &facts);
        assert_eq!(w.log_clean_since, Some(at(3)), "{w:?}");
        assert!(
            w.coverage[0]
                .started_after
                .as_deref()
                .is_some_and(|s| s.contains("`a`") && s.contains("no clean end")),
            "{w:?}"
        );

        // A CLEAN end joins the two processes into one watch; an end
        // that says it is not clean does not.
        let mut joined = facts.clone();
        joined.push(ended("jobs", at(3) - Duration::minutes(2), "a", true));
        let w = window(Gate::MachineGate, &["jobs"], at(0), at(9), &joined);
        assert_eq!(w.log_clean_since, Some(at(1)), "{w:?}");
        let mut broken = facts.clone();
        broken.push(ended("jobs", at(3) - Duration::minutes(2), "a", false));
        let w = window(Gate::MachineGate, &["jobs"], at(0), at(9), &broken);
        assert_eq!(w.log_clean_since, Some(at(3)), "{w:?}");

        // The latest process ended and none began after it: nothing is
        // recording now, so there is no clean instant at all.
        let mut stopped = facts;
        stopped.push(ended("jobs", at(5), "b", true));
        let w = window(Gate::MachineGate, &["jobs"], at(0), at(9), &stopped);
        assert_eq!(w.log_clean_since, None, "{w:?}");
        assert!(w.not_clean[0].contains("nothing is recording"), "{w:?}");
    }

    /// Review c49cb4e1, D1: `a` ends clean at 02:00; `b` starts while
    /// the outbox refuses every insert, tallies a would-refuse, and is
    /// stopped with nothing landed; `c` starts at 05:00. The log holds
    /// a's start and clean end and c's start — and nothing of `b`. A
    /// clean end joins the next start only across a gap a restart can
    /// explain; a wider one is a break, since a process may have lived
    /// in it with nothing on the log.
    #[test]
    fn a_clean_end_joins_only_a_start_a_restart_away() {
        let facts = vec![
            began_by("jobs", Mode::Report, at(1), "a"),
            ended("jobs", at(2), "a", true),
            began_by("jobs", Mode::Report, at(5), "c"),
        ];
        let w = window(Gate::MachineGate, &["jobs"], at(0), at(9), &facts);
        assert_eq!(w.log_clean_since, Some(at(5)), "{w:?}");
        assert!(
            w.coverage[0]
                .started_after
                .as_deref()
                .is_some_and(|s| s.contains("longer than a restart")),
            "{w:?}"
        );

        // A restart's dark window joins.
        let next = at(2) + Duration::minutes(3);
        let facts = vec![
            began_by("jobs", Mode::Report, at(1), "a"),
            ended("jobs", at(2), "a", true),
            began_by("jobs", Mode::Report, next, "c"),
        ];
        let w = window(Gate::MachineGate, &["jobs"], at(0), at(9), &facts);
        assert_eq!(w.log_clean_since, Some(at(1)), "{w:?}");
    }

    /// Review c49cb4e1: the window reads a service's watch from facts
    /// that service stated — the event's source — and not from a
    /// payload that only claims it.
    #[test]
    fn a_start_another_source_claims_is_not_a_watch() {
        let mut claimed = began_by("jobs", Mode::Report, at(1), "a");
        claimed.source = "intruder".into();
        let w = window(Gate::MachineGate, &["jobs"], at(0), at(9), &[claimed]);
        assert_eq!(w.log_clean_since, None, "{w:?}");
        assert!(w.not_clean[0].contains("never recorded"), "{w:?}");
    }

    fn ended(service: &str, when: DateTime<Utc>, instance: &str, clean: bool) -> Event {
        fact(
            Gate::MachineGate,
            Fact::RecordingEnded,
            service,
            when,
            json!({"instance": instance, "clean": clean}),
        )
    }

    /// A recorder that refuses its first `fail` writes and takes every
    /// one after, keeping what it took.
    struct Flaky {
        fail: AtomicU64,
        took: Mutex<Vec<Event>>,
    }

    impl Flaky {
        fn failing(fail: u64) -> Arc<Self> {
            Arc::new(Flaky {
                fail: AtomicU64::new(fail),
                took: Mutex::new(Vec::new()),
            })
        }

        fn took(&self) -> Vec<Event> {
            self.took.lock().unwrap().clone()
        }

        fn kinds(&self) -> Vec<String> {
            self.took().into_iter().map(|e| e.kind).collect()
        }
    }

    #[async_trait]
    impl EventRecorder for Flaky {
        async fn record(&self, e: &Event) -> Result<(), String> {
            if self.fail.load(Ordering::SeqCst) > 0 {
                self.fail.fetch_sub(1, Ordering::SeqCst);
                return Err("the database is down".into());
            }
            self.took.lock().unwrap().push(e.clone());
            Ok(())
        }
    }

    /// Backlog 06ae925a: a failure said once and silent after reads as
    /// a recovery. The first refusal of an outage is said, a refusal
    /// seconds later is not, and one an interval later is — and a new
    /// outage after a recovery is said at once.
    #[test]
    fn a_recorder_that_refuses_is_said_at_once_and_again_on_an_interval() {
        let evidence = Evidence::none(Gate::ActorRole, "jobs");
        let event = evidence.event(Fact::WouldRefuse, json!({}));
        let t0 = std::time::Instant::now();
        evidence.refused_at(&event, "the database is down", t0);
        assert_eq!(evidence.outage_statements(), 1);
        evidence.refused_at(&event, "the database is down", t0 + RETRY_MAX);
        assert_eq!(evidence.outage_statements(), 1, "not once per retry");
        evidence.refused_at(&event, "the database is down", t0 + RESAY_EVERY);
        assert_eq!(
            evidence.outage_statements(),
            2,
            "said again on the interval"
        );
        evidence.refused_at(
            &event,
            "the database is down",
            t0 + RESAY_EVERY * 2 - RETRY_MAX,
        );
        assert_eq!(evidence.outage_statements(), 2);
        evidence.refused_at(&event, "the database is down", t0 + RESAY_EVERY * 2);
        assert_eq!(evidence.outage_statements(), 3);
        // The log took a write: the next refusal opens a new outage.
        evidence.inner.retrying.store(false, Ordering::SeqCst);
        evidence.refused_at(&event, "down again", t0 + RESAY_EVERY * 2 + RETRY_MAX);
        assert_eq!(evidence.outage_statements(), 4);
        assert!(evidence.health().retrying);
    }

    /// Wait up to ten seconds for `ready`.
    async fn until(ready: impl Fn() -> bool) {
        for _ in 0..1000 {
            if ready() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("not within ten seconds");
    }

    /// The hand-off's task over `recorder`, with a shutdown the test
    /// sends: what `spawn` runs, minus the process's SIGTERM and exit.
    fn running(
        evidence: &Evidence,
        rx: tokio::sync::mpsc::Receiver<Event>,
        recorder: Arc<Flaky>,
    ) -> (
        tokio::sync::oneshot::Sender<()>,
        tokio::task::JoinHandle<bool>,
    ) {
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let ev = evidence.clone();
        let task = tokio::spawn(async move {
            ev.run(rx, recorder as Arc<dyn EventRecorder>, async {
                let _ = stopped.await;
            })
            .await
        });
        (stop, task)
    }

    /// Review e4417d48, B1 repair 1: a fact the recorder refuses — the
    /// outbox while its disk is full (incident d3c0a67c) — is RETRIED
    /// until the log takes it, never dropped; while it waits the live
    /// half reads not clean, and once taken it reads clean again.
    #[tokio::test]
    async fn a_refused_fact_is_retried_until_the_log_takes_it() {
        let (evidence, rx) = Evidence::channel(Gate::MachineGate, "jobs");
        let flaky = Flaky::failing(2);
        let (stop, task) = running(&evidence, rx, Arc::clone(&flaky));
        evidence.emit(Fact::WouldRefuse, json!({"mode": "report"}));
        until(|| evidence.health().retrying).await;
        assert!(
            evidence
                .health()
                .not_clean()
                .iter()
                .any(|w| w.contains("refusing")),
            "{:?}",
            evidence.health()
        );
        until(|| flaky.took().len() == 1).await;
        let h = evidence.health();
        assert_eq!((h.lost, h.unstated, h.retrying), (0, 0, false), "{h:?}");
        assert!(h.not_clean().is_empty());

        // SIGTERM: the queue is empty, so the end is clean.
        stop.send(()).unwrap();
        assert!(task.await.unwrap(), "ended by its shutdown");
        assert_eq!(
            flaky.kinds(),
            vec!["machine_gate.would_refuse", "machine_gate.recording_ended"]
        );
        let end = &flaky.took()[1];
        assert_eq!(end.payload["clean"], true);
        assert_eq!(end.payload["instance"], json!(h.instance));
    }

    /// Design 3cc6152a (backlog 14fe115c): the selection a process was
    /// launched under is on the log with its start, and with every later
    /// mode move of the same process — never on any other fact, and not
    /// at all from a process that was handed none.
    #[tokio::test]
    async fn every_start_states_the_roster_the_process_was_launched_under() {
        let stamp = json!({"generation": "sha256:fixture", "commit": "abc123"});
        let (evidence, mut rx) = Evidence::channel(Gate::MachineGate, "jobs");
        evidence.state_roster(stamp.clone());
        // A process is launched under one record: a later stamp is not it.
        evidence.state_roster(json!({"generation": "sha256:another"}));
        evidence.recording_began(Mode::Report, at(1));
        evidence.emit(Fact::WouldRefuse, json!({"mode": "report"}));
        evidence.recording_began(Mode::Off, at(2));
        let began = rx.try_recv().unwrap();
        let miss = rx.try_recv().unwrap();
        let moved = rx.try_recv().unwrap();
        assert_eq!(began.payload["roster"], stamp, "{}", began.payload);
        assert_eq!(moved.payload["roster"], stamp, "{}", moved.payload);
        assert!(miss.payload.get("roster").is_none(), "{}", miss.payload);
        assert_eq!(began.payload["instance"], moved.payload["instance"]);

        let (bare, mut rx) = Evidence::channel(Gate::PolicyCheck, "policy");
        bare.recording_began(Mode::Report, at(1));
        let began = rx.try_recv().unwrap();
        assert!(began.payload.get("roster").is_none(), "{}", began.payload);
    }

    /// Review e4417d48, B1 repair 2: a fact the full queue could not take
    /// is lost — counted, named by the live half, and owed to the log.
    /// Once the log takes a write the loss is stated as `facts_lost`,
    /// which dirties the window; only then does the live half let it go.
    #[tokio::test]
    async fn a_lost_fact_is_stated_on_the_log_and_dirties_the_window() {
        let (evidence, rx) = Evidence::channel(Gate::MachineGate, "jobs");
        evidence.recording_began(Mode::Report, at(1));
        for _ in 0..QUEUE_DEPTH {
            evidence.emit(Fact::WouldRefuse, json!({"mode": "report"}));
        }
        let h = evidence.health();
        assert_eq!((h.lost, h.unstated), (1, 1), "{h:?}");
        assert!(h.not_clean()[0].contains("not on the log"), "{h:?}");

        let flaky = Flaky::failing(0);
        let (stop, task) = running(&evidence, rx, Arc::clone(&flaky));
        until(|| evidence.health().unstated == 0).await;
        let h = evidence.health();
        assert_eq!(h.lost, 1, "the count since the process started stays");
        assert!(h.not_clean().is_empty(), "{h:?}");
        let took = flaky.took();
        let lost = took
            .iter()
            .find(|e| e.kind == "machine_gate.facts_lost")
            .expect("the loss is on the log");
        assert_eq!(lost.payload["count"], 1);

        let w = window(Gate::MachineGate, &["jobs"], at(0), lost.timestamp, &took);
        assert!(
            w.dirty.iter().any(|d| d.kind == "machine_gate.facts_lost"),
            "{w:?}"
        );
        assert!(w.log_clean_since.is_some_and(|s| s > lost.timestamp));

        stop.send(()).unwrap();
        assert!(task.await.unwrap());
        assert_eq!(
            flaky.took().last().map(|e| e.payload["clean"].clone()),
            Some(json!(true)),
            "a loss stated on the log leaves a clean end"
        );
    }

    /// Review c49cb4e1, D2: the server keeps answering after SIGTERM, so
    /// a request can miss while the end itself is being written. That
    /// would-refuse must not go into a queue nobody reads again: it is
    /// counted as lost, and stated on the log AFTER the end — where it
    /// dirties the window — so the end's "clean" cannot hide it.
    #[tokio::test]
    async fn a_miss_while_the_end_is_written_is_stated_after_it() {
        /// Takes every write, and while it writes the end, the server
        /// answers one more miss.
        struct MissesDuringTheEnd {
            evidence: std::sync::OnceLock<Evidence>,
            took: Mutex<Vec<Event>>,
        }
        #[async_trait]
        impl EventRecorder for MissesDuringTheEnd {
            async fn record(&self, e: &Event) -> Result<(), String> {
                if e.kind == "machine_gate.recording_ended"
                    && let Some(ev) = self.evidence.get()
                {
                    ev.emit(Fact::WouldRefuse, json!({"mode": "report"}));
                }
                self.took.lock().unwrap().push(e.clone());
                Ok(())
            }
        }
        let (evidence, rx) = Evidence::channel(Gate::MachineGate, "jobs");
        let recorder = Arc::new(MissesDuringTheEnd {
            evidence: std::sync::OnceLock::new(),
            took: Mutex::new(Vec::new()),
        });
        let _ = recorder.evidence.set(evidence.clone());
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let ev = evidence.clone();
        let rec = Arc::clone(&recorder) as Arc<dyn EventRecorder>;
        let task = tokio::spawn(async move {
            ev.run(rx, rec, async {
                let _ = stopped.await;
            })
            .await
        });
        stop.send(()).unwrap();
        assert!(task.await.unwrap());
        let kinds: Vec<String> = recorder
            .took
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.kind.clone())
            .collect();
        assert_eq!(
            kinds,
            vec!["machine_gate.recording_ended", "machine_gate.facts_lost"],
            "the miss is on the log after the end"
        );
        let h = evidence.health();
        assert_eq!((h.lost, h.unstated), (1, 0), "{h:?}");
    }

    /// SIGTERM while the database is down (review e4417d48, N1): what is
    /// still queued is tried once and LOST, counted rather than dropped
    /// in silence, and the process's end cannot be stated — so the log
    /// shows a process with no clean end, which breaks the watch.
    // Paused: the end now retries a refusal for its whole budget.
    #[tokio::test(start_paused = true)]
    async fn an_end_while_the_log_refuses_states_no_clean_end() {
        let (evidence, rx) = Evidence::channel(Gate::MachineGate, "jobs");
        let down = Flaky::failing(u64::MAX);
        evidence.emit(Fact::WouldRefuse, json!({"mode": "report"}));
        evidence.emit(Fact::WouldRefuse, json!({"mode": "report"}));
        let (stop, task) = running(&evidence, rx, Arc::clone(&down));
        until(|| evidence.health().retrying).await;
        stop.send(()).unwrap();
        assert!(task.await.unwrap());
        let h = evidence.health();
        assert_eq!((h.lost, h.unstated), (2, 2), "{h:?}");
        assert!(down.took().is_empty(), "no end reached the log");
    }

    /// A recorder whose first `stall` writes never answer — the outbox's
    /// `pool.begin()` waiting out sqlx's 30 s acquire timeout, past the
    /// 10 s [`END_GRACE`] — and which takes every write after.
    struct Stalls {
        stall: AtomicU64,
        took: Mutex<Vec<Event>>,
    }

    impl Stalls {
        fn first(stall: u64) -> Arc<Self> {
            Arc::new(Stalls {
                stall: AtomicU64::new(stall),
                took: Mutex::new(Vec::new()),
            })
        }
    }

    #[async_trait]
    impl EventRecorder for Stalls {
        async fn record(&self, e: &Event) -> Result<(), String> {
            if self.stall.load(Ordering::SeqCst) > 0 {
                self.stall.fetch_sub(1, Ordering::SeqCst);
                std::future::pending::<()>().await;
            }
            self.took.lock().unwrap().push(e.clone());
            Ok(())
        }
    }

    /// SIGTERM over `recorder`: how long, on the paused clock, the
    /// hand-off took to finish, or `None` when it was still running at
    /// [`END_GRACE`] — where the SIGTERM watcher exits the process.
    async fn end_within_grace(
        evidence: &Evidence,
        rx: tokio::sync::mpsc::Receiver<Event>,
        recorder: Arc<Stalls>,
    ) -> Option<std::time::Duration> {
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let ev = evidence.clone();
        let task = tokio::spawn(async move {
            ev.run(rx, recorder as Arc<dyn EventRecorder>, async {
                let _ = stopped.await;
            })
            .await
        });
        let t0 = tokio::time::Instant::now();
        stop.send(()).unwrap();
        match tokio::time::timeout(END_GRACE, task).await {
            Ok(ended) => {
                assert!(ended.unwrap(), "ended by its shutdown");
                Some(t0.elapsed())
            }
            Err(_) => None,
        }
    }

    /// Backlog 9f1e4063: five of ~108 rolls in 120 h dropped a gate's end
    /// with no dead letter — written once, unbounded, while the outbox's
    /// acquire can wait 30 s. One stalled attempt is now abandoned at its
    /// bound and the end retried, inside the grace SIGTERM leaves.
    #[tokio::test(start_paused = true)]
    async fn an_end_whose_first_write_stalls_is_retried_and_stated() {
        let (evidence, rx) = Evidence::channel(Gate::ActorRole, "jobs");
        let stalls = Stalls::first(1);
        let took = end_within_grace(&evidence, rx, Arc::clone(&stalls))
            .await
            .expect("the end is stated before the SIGTERM watcher exits the process");
        assert!(took < END_GRACE, "{took:?}");
        let ends = stalls.took.lock().unwrap().clone();
        assert_eq!(
            ends.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(),
            vec!["actor_role.recording_ended"],
            "one end, on the retry"
        );
        assert_eq!(ends[0].payload["clean"], true, "nothing was lost");
    }

    /// The other half of 9f1e4063: a recorder that never answers inside
    /// the grace states no end — never a clean one it could not write —
    /// and the hand-off finishes before the watcher's exit, saying WHY:
    /// every attempt, how it ended, and after how long.
    #[tokio::test(start_paused = true)]
    async fn an_end_that_stalls_past_the_grace_is_not_stated_and_says_why() {
        let (evidence, rx) = Evidence::channel(Gate::MachineGate, "jobs");
        let stalls = Stalls::first(u64::MAX);
        let took = end_within_grace(&evidence, rx, Arc::clone(&stalls))
            .await
            .expect("the hand-off gives up inside the grace, so its reason is said");
        assert!(took < END_GRACE, "{took:?}");
        assert!(stalls.took.lock().unwrap().is_empty(), "no end on the log");
        let why = evidence.health().last_error.unwrap_or_default();
        assert!(why.contains("end is NOT on the log"), "{why}");
        assert!(
            why.contains(&format!("attempt 1 timed out after {END_ATTEMPT:?}")),
            "{why}"
        );
        assert!(why.contains("attempt 2 timed out"), "{why}");
    }

    fn missed(service: &str, when: DateTime<Utc>) -> Event {
        fact(
            Gate::MachineGate,
            Fact::WouldRefuse,
            service,
            when,
            json!({"mode": "report", "key": {"peer": "10.20.0.9", "presented": "none"}}),
        )
    }

    /// The migration's rows are `KINDS`; `KINDS` is every kind each gate
    /// states, so the one list a test holds the registry to is the list
    /// the gates emit from.
    #[test]
    fn kinds_are_every_kind_each_gate_states() {
        let stated: Vec<String> = Gate::ALL.into_iter().flat_map(Gate::kinds).collect();
        assert_eq!(stated, KINDS.map(String::from).to_vec());
        // The report-only gate states no refusal of its own.
        assert_eq!(Gate::ActorRole.fact_of("actor_role.refused"), None);
        assert_eq!(
            Gate::ActorRole.fact_of("actor_role.would_refuse"),
            Some(Fact::WouldRefuse)
        );
        assert_eq!(
            Gate::PolicyCheck.fact_of("policy.check.would_refuse"),
            Some(Fact::WouldRefuse)
        );
        assert_eq!(Gate::PolicyCheck.fact_of("machine_gate.refused"), None);
        assert!(!Fact::PreviousPresented.dirties() && !Fact::RecordingBegan.dirties());
        // An ask is the machine gate's alone, and ends no clean window
        // (backlog 89fc511e).
        assert!(!Fact::Asked.dirties());
        assert!(Gate::MachineGate.facts().contains(&Fact::Asked));
        assert!(!Gate::PolicyCheck.facts().contains(&Fact::Asked));
    }

    /// The LOG half of 89fc511e: a window holding nothing but a watch
    /// and an `asked` is clean, and the same window with the fact main
    /// stated for that ask — a `would_refuse` — is not.
    #[test]
    fn an_asked_fact_ends_no_clean_window_on_the_log() {
        let gate = Gate::MachineGate;
        let t = |minutes: i64| Utc::now() - Duration::hours(80) + Duration::minutes(minutes);
        let fact = |fact: Fact, at: DateTime<Utc>, payload: Value| {
            Event::new("things", gate.kind(fact), payload, at)
        };
        let began = fact(
            Fact::RecordingBegan,
            t(0),
            json!({"service": "things", "mode": "report", "since": t(0), "instance": "p1"}),
        );
        let key = |presented: &str| {
            json!({"service": "things", "mode": "report", "recording_since": t(0), "instance": "p1",
                   "key": {"peer": "127.0.0.1", "user": "automation:dispatcher", "method": "GET",
                           "route": "/api/machine-gate/accepts", "presented": presented}})
        };
        let from = Utc::now() - Duration::hours(72);
        let now = Utc::now();
        let seen = from + Duration::hours(1);
        let asked = [began.clone(), fact(Fact::Asked, seen, key("asked"))];
        let v = window(gate, &["things"], from, now, &asked);
        assert!(v.dirty.is_empty(), "{v:?}");
        assert!(v.not_clean.is_empty(), "{v:?}");
        assert!(
            v.log_clean_since.is_some_and(|since| since < seen),
            "clean from before the ask, through it: {v:?}"
        );

        let missed = [began, fact(Fact::WouldRefuse, seen, key("mismatch"))];
        let v = window(gate, &["things"], from, now, &missed);
        assert_eq!(v.dirty.len(), 1, "the control: {v:?}");
        assert!(
            v.log_clean_since.is_none_or(|since| since > seen),
            "the control: clean only since after the miss: {v:?}"
        );
    }

    /// A fact names its service, carries the service's automation actor,
    /// and is sourced from the service: who stated it is on the record.
    #[tokio::test]
    async fn a_fact_names_its_service_and_actor() {
        let (evidence, mut rx) = Evidence::channel(Gate::PolicyCheck, "policy");
        evidence.emit(Fact::WouldRefuse, json!({"mode": "report"}));
        let e = rx.recv().await.unwrap();
        assert_eq!(e.kind, "policy.check.would_refuse");
        assert_eq!(e.source, "policy");
        assert_eq!(e.payload["service"], "policy");
        assert_eq!(e.payload["instance"], json!(evidence.health().instance));
        assert_eq!(
            e.payload["_actor"],
            json!(ActorId::Automation("policy".into()))
        );
        let h = evidence.health();
        assert!(h.recorder && h.lost == 0 && !h.retrying && h.not_clean().is_empty());
    }

    /// A fact the queue cannot take is COUNTED, never waited on and never
    /// dropped in silence: a full queue, a stopped task. A process with
    /// no recorder says so and counts nothing — its absence shows in the
    /// log half's coverage instead.
    #[tokio::test]
    async fn a_fact_the_queue_cannot_take_is_counted() {
        let none = Evidence::none(Gate::MachineGate, "simulator");
        none.recording_began(Mode::Report, at(1));
        let h = none.health();
        assert!(
            !h.recorder && h.lost == 0 && h.not_clean().is_empty(),
            "{h:?}"
        );

        let (full, _held) = Evidence::channel(Gate::MachineGate, "jobs");
        for _ in 0..=QUEUE_DEPTH {
            full.emit(Fact::WouldRefuse, json!({}));
        }
        let h = full.health();
        assert_eq!((h.lost, h.unstated), (1, 1), "{h:?}");
        assert!(h.last_error.as_deref().unwrap().contains("full"));
        assert!(h.not_clean()[0].starts_with("1 fact"), "{h:?}");

        let (closed, rx) = Evidence::channel(Gate::MachineGate, "jobs");
        drop(rx);
        closed.emit(Fact::WouldRefuse, json!({}));
        assert_eq!(closed.health().lost, 1);
    }

    /// Every service named must be recording, in a mode that watches,
    /// from before the window opened to now; one that never recorded,
    /// whose latest word is `off`, or whose latest fact is unreadable
    /// leaves no clean instant at all.
    #[test]
    fn the_window_needs_every_named_service_watching() {
        let facts = vec![
            began("jobs", Mode::Report, at(1)),
            began("people", Mode::Report, at(1)),
            began("people", Mode::Off, at(5)),
        ];
        let w = window(
            Gate::MachineGate,
            &["jobs", "people", "ledger"],
            at(2),
            at(9),
            &facts,
        );
        assert_eq!(w.log_clean_since, None, "{w:?}");
        assert_eq!(w.coverage[0].recording_since, Some(at(1)));
        assert!(w.coverage[1].gap.as_deref().unwrap().contains("`off`"));
        assert!(
            w.coverage[2]
                .gap
                .as_deref()
                .unwrap()
                .contains("never recorded")
        );
        assert_eq!(w.not_clean.len(), 2, "{:?}", w.not_clean);

        let mut unreadable = began("jobs", Mode::Report, at(6));
        unreadable.payload["mode"] = json!("sideways");
        let w = window(
            Gate::MachineGate,
            &["jobs"],
            at(2),
            at(9),
            &[began("jobs", Mode::Report, at(1)), unreadable],
        );
        assert_eq!(w.log_clean_since, None);
        assert!(w.not_clean[0].contains("unreadable"), "{:?}", w.not_clean);

        let w = window(Gate::MachineGate, &[], at(2), at(9), &facts);
        assert_eq!(w.log_clean_since, None, "naming nobody proves nothing");
    }

    /// The window is clean from the latest of: the read's start, the
    /// moment the last service began watching, and just after the
    /// latest would-refuse — which is named, with whom it names. A
    /// restart in `report` or a move to `enforce` keeps the watch; a
    /// stretch of `off` restarts it.
    #[test]
    fn the_window_is_clean_from_after_the_latest_would_refuse() {
        let facts = vec![
            began("jobs", Mode::Report, at(1)),
            began("jobs", Mode::Report, at(3)),
            began("jobs", Mode::Enforce, at(4)),
            began("people", Mode::Report, at(1)),
            began("people", Mode::Off, at(2)),
            began("people", Mode::Report, at(3)),
        ];
        let w = window(Gate::MachineGate, &["jobs", "people"], at(0), at(9), &facts);
        assert_eq!(w.coverage[0].recording_since, Some(at(1)));
        assert_eq!(
            w.coverage[1].recording_since,
            Some(at(3)),
            "off breaks the watch"
        );
        assert_eq!(w.log_clean_since, Some(at(3)));
        assert_eq!(w.clean_for(), Some(Duration::hours(6)));
        assert!(w.dirty.is_empty() && w.not_clean.is_empty(), "{w:?}");

        let mut more = facts.clone();
        more.push(missed("jobs", at(5)));
        more.push(fact(
            Gate::MachineGate,
            Fact::PreviousPresented,
            "jobs",
            at(7),
            json!({}),
        ));
        let w = window(Gate::MachineGate, &["jobs", "people"], at(0), at(9), &more);
        assert_eq!(
            w.log_clean_since,
            Some(at(5) + Duration::microseconds(1)),
            "a previous presentation is admitted in every mode and dirties nothing"
        );
        assert_eq!(w.dirty.len(), 1);
        assert_eq!(w.dirty[0].payload["key"]["peer"], "10.20.0.9");
        assert!(
            w.not_clean.is_empty(),
            "a past would-refuse shortens the window"
        );

        // Read from after it, the would-refuse is history the read does
        // not reach, and the window is clean from the read's start.
        let w = window(Gate::MachineGate, &["jobs", "people"], at(6), at(9), &more);
        assert_eq!(w.log_clean_since, Some(at(6)));
    }

    /// The double answers the port's contract on its own: the facts at
    /// or after the read's start, each service's newest
    /// `recording_began` before it, oldest first — and nothing of the
    /// other gate. The shared suite in boss-events holds the Postgres
    /// adapter to the same answers.
    #[tokio::test]
    async fn the_double_reads_the_window_and_the_mode_it_opened_in() {
        let log = InMemoryGateEvidence::new(vec![
            began("jobs", Mode::Off, at(1)),
            began("jobs", Mode::Report, at(2)),
            missed("jobs", at(1)),
            missed("jobs", at(4)),
            fact(
                Gate::PolicyCheck,
                Fact::WouldRefuse,
                "policy",
                at(5),
                json!({}),
            ),
        ]);
        let got = log.facts(Gate::MachineGate, at(3)).await.unwrap();
        let shape: Vec<(String, DateTime<Utc>)> =
            got.iter().map(|e| (e.kind.clone(), e.timestamp)).collect();
        assert_eq!(
            shape,
            vec![
                ("machine_gate.recording_began".to_string(), at(2)),
                ("machine_gate.would_refuse".to_string(), at(4)),
            ]
        );
    }
}
