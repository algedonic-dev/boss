//! Shared types for the Job coordination primitive.
//!
//! A Job is a bounded unit of coordinated work — device repair, procurement,
//! sales cycle, marketing campaign, employee onboarding. Jobs decompose into
//! Steps, each owned by a person or team, with optional sign-off gates
//! and cross-job dependency tracking.
//!
//! These types live in boss-core because they are shared vocabulary: every
//! domain crate can reference a JobId or Subject without depending on the
//! boss-jobs service crate.

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::define_id;
use crate::partition::Partition;

// ---------------------------------------------------------------------------
// Identity
// ---------------------------------------------------------------------------

define_id!(JobId);
define_id!(StepId);

// ---------------------------------------------------------------------------
// Enums
// ---------------------------------------------------------------------------

/// What the Job is about — a (kind, id) tuple referencing any
/// identity-bearing entity in the system.
///
/// Wire shape: `{"subject_kind": "<kind>", "id": "..."}`.
///
/// Per the founding-invariant that taxonomies are data, Subject is a
/// (kind, id) pair validated against the boss-subject-kinds registry
/// — not a closed Rust enum. Tenants add a new SubjectKind by
/// registering a row, never by forking core.
///
/// Core owns only the **mechanism** — the (kind, id) shape, `new`,
/// and the kind/id accessors. The **vocabulary** (the five root noun
/// axes and every specialization — `asset`, `account`, `vendor`,
/// `purchase_order`, …) lives in the SubjectKind registry as data,
/// the single source of truth. Tier-1 core names no business noun:
/// callers build kinds with `Subject::new("<kind>", id)`, the kind
/// string being the data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subject {
    #[serde(rename = "subject_kind")]
    pub kind: String,
    pub id: String,
}

impl crate::primitives::Subject for Subject {
    fn kind(&self) -> &str {
        &self.kind
    }
    fn id(&self) -> &str {
        &self.id
    }
}

impl Subject {
    /// Build a Subject of any kind. The kind is data — a string
    /// validated against the SubjectKind registry at write time, not a
    /// closed set core enumerates. There are deliberately no
    /// per-kind constructors: core names no business noun.
    pub fn new(kind: impl Into<String>, id: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            id: id.into(),
        }
    }
}

/// Lifecycle status of a Job.
///
/// Four words: `draft` and `open` are live, `closed` and `cancelled`
/// are terminal. `Blocked` and `PendingSignOff` were retired on
/// 2026-09-24 (backlog 3c3dc8f3): nothing ever set either — a step
/// paused on a dependency is a `Pending` step on an `Open` Job, and
/// completion refuses an unsigned step — and on the day they went,
/// 0 of 16,963 Jobs and 0 of 97,909 `jobs.job.*` audit events (the
/// whole log, 2026-09-16 onward) carried either word. What they did
/// do was render as two status filters that could only ever answer
/// "No jobs match." A retired word now fails to deserialize, and the
/// `jobs.status` CHECK refuses it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum JobStatus {
    Draft,
    Open,
    Closed,
    Cancelled,
}

/// Job priority: a NUMBER 0..=1000, higher drains first (backlog
/// 9ca42fe5, design 67f17da0 D1; David, 2026-10-31). Car 2b-2b-2a
/// deleted the closed four-value enum this type was; the number is now
/// in the type, and the bands over it are `crate::priority`'s registry.
///
/// ANY NUMBER IS ONE (car 2b-2b-2b, 2026-12-08). `TryFrom<u16>` and the
/// wire's reader construct every value in 0..=1000, not only the four
/// consts, and `Debug` prints any other value as `Priority(n)` without
/// panicking (backlog 15137b61: `legacy_word` ended in `unreachable!`,
/// and car 2b-2b-2a's Serialize and Debug both reached it).
///
/// SERVED AS THE NUMBER (D1/D5, 2026-12-13). Every value serialises as
/// its number, the four a word migrated to included, so every read and
/// every new event carries an integer with `priority_band` beside it on
/// a job read. The type still READS a word, because the log spells one in
/// every event before this; the jobs API refuses one in a body
/// (`crate::priority::refuse_old_word`, D4). Since 2026-12-17 it reads a band's name too, as the
/// band's default, so a string writer can move to `critical` or `high`.
/// Prose still spells a legacy const as its word. Since car 2b-2b-2c
/// (2026-12-09) the jobs table stores the number in
/// `priority_number`, which the jobs adapter reads, beside the TEXT
/// `priority` column, which holds the word at or below it
/// (`boss_jobs::priority::stored_word`).
///
/// The consts keep their variant names so the code naming them compiles
/// unchanged; they are temporary (design 67f17da0 D4, an engineering
/// call recorded on the item 2026-12-07) and go in car 2b-2c.
/// `priority::tests::each_legacy_const_is_the_number_its_word_migrates_to`
/// holds each to the registry's migrated number (D6).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Priority(u16);

#[allow(non_upper_case_globals)]
impl Priority {
    pub const Emergency: Priority = Priority(900);
    pub const Urgent: Priority = Priority(800);
    pub const Standard: Priority = Priority(200);
    pub const Scheduled: Priority = Priority(100);

    /// The number itself (D1).
    pub const fn number(self) -> u16 {
        self.0
    }
}

/// Every number 0..=[`crate::priority::MAX`] is a priority; above it is
/// refused, naming the number.
impl TryFrom<u16> for Priority {
    type Error = crate::priority::PriorityError;

    fn try_from(n: u16) -> Result<Self, Self::Error> {
        if n > crate::priority::MAX {
            return Err(crate::priority::PriorityError::OutOfRange(n.to_string()));
        }
        Ok(Priority(n))
    }
}

// The words are matched only in `crate::priority`, the one reader
// (`infra/lint/priority-is-read-through-its-reader.sh`); these impls
// hand the value to it.

/// The number, for every value (design 67f17da0 D5).
impl Serialize for Priority {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u16(self.0)
    }
}

/// A number 0..=MAX, a band's name (its default, D4, 2026-12-17) or a
/// stored word; any other text is refused naming the bands and the words.
impl<'de> Deserialize<'de> for Priority {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(crate::priority::WireVisitor)
    }
}

/// Debug names the variant for a legacy const, as the enum's derive did
/// (the live jobs page's change signature prints `{:?}` of a priority),
/// and `Priority(n)` for any other value.
impl std::fmt::Debug for Priority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match crate::priority::legacy_word(*self) {
            Some(w) => w.fmt(f),
            None => write!(f, "Priority({})", self.0),
        }
    }
}

/// Prose spells a legacy const as its stored word and any other value
/// as its number. The wire carries the number for both.
impl std::fmt::Display for Priority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match crate::priority::word(*self) {
            Some(w) => f.write_str(w),
            None => write!(f, "{}", self.0),
        }
    }
}

/// Status of a single Step line item.
///
/// Five statuses describing one predicate-driven lifecycle. Each
/// Step carries a `ready_when` predicate (declared on its Workflow
/// `StepSpec`); the materializer evaluates it at Job open and the
/// re-evaluator re-checks it on every upstream change. Status is the
/// program counter — which nodes of the Workflow's implicit DAG have
/// fired, which are eligible, which the predicates ruled out.
///
/// ```text
///   pending ─(ready_when true)─▶ ready ─(assigned)─▶ active ─(complete)─▶ completed
///      │
///      └─(ready_when provably false-forever)─▶ skipped
/// ```
///
/// No `Blocked` / `Aborted`: a step paused on a dependency is
/// simply `Pending` until its predicate flips, and an abandoned
/// branch is `Skipped`. Reactions to external state live in
/// dispatcher rules, not in the step lifecycle. See
/// docs/architecture-decisions.md §Jobs, Workflows, Steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum StepStatus {
    /// `ready_when` evaluates false — planned but not yet eligible.
    /// Rendered greyed out.
    #[default]
    Pending,
    /// `ready_when` evaluates true — eligible, awaiting an executor
    /// to pick up the work.
    Ready,
    /// An executor picked up the step; work is in flight.
    Active,
    /// Done successfully. Metadata is committed; downstream
    /// predicates may now re-evaluate. Reaching `Completed` on a
    /// *terminal* step closes the Job with that step's outcome.
    Completed,
    /// `ready_when` is provably unsatisfiable (every upstream step it
    /// references reached a terminal state and the predicate is still
    /// false), or a terminal closed the Job before this step ran.
    /// Rendered struck-through — "not applicable."
    Skipped,
}

// ---------------------------------------------------------------------------
// Aggregates
// ---------------------------------------------------------------------------

/// The coordination envelope — one bounded unit of work.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Job {
    #[serde(default)]
    pub id: JobId,
    pub kind: String,
    /// Workflow version this Job opened under. Server-assigned at
    /// creation to the kind's active version — creation is blocked
    /// against draft/retired kinds, so this is the latest version at
    /// open time. In-flight Jobs stay pinned to it across later
    /// publishes. Default 1 keeps pre-versioning events replaying
    /// clean. Per docs/architecture-decisions.md §Jobs, Workflows, Steps.
    #[serde(default = "default_workflow_version")]
    pub workflow_version: i32,
    pub subject: Subject,
    pub title: String,
    pub owner_id: String,
    pub status: JobStatus,
    pub priority: Priority,
    pub opened_on: NaiveDate,
    /// The instant the packet was admitted — server-stamped at
    /// `POST /api/jobs`, immutable afterwards (the adapters keep it
    /// out of every UPDATE, the same way they keep `partition` out).
    ///
    /// `opened_on` is a DATE, so the finest honest answer it supports
    /// is a whole day; every surface that asks "how long has this been
    /// waiting" — the ops-runner's `oldest_wait_s`, dock wait and gate
    /// duration on the region map, the overdue alarms, the silence
    /// sweep — needs the instant. Until backlog 6c2eba00 that instant
    /// was `metadata.opened_at`, written by whoever filed the packet:
    /// a convention the doors happen to follow, absent on anything
    /// filed by a caller that does not know it. The metadata stamp is
    /// still written for the readers already on it; this is the field
    /// that cannot be absent by accident.
    ///
    /// `None` on packets that predate the column and whose
    /// `jobs.job.created` event the back-fill could not find. An
    /// absent stamp is the honest answer there — a projection of the
    /// log, never an invention (design f2cdff23, question `backfill`).
    #[serde(default)]
    pub opened_at: Option<chrono::DateTime<chrono::Utc>>,
    pub due_on: Option<NaiveDate>,
    pub closed_on: Option<NaiveDate>,
    pub metadata: serde_json::Value,
    pub tags: Vec<String>,
    /// Which company this Job belongs to — real, simulated, or shadow
    /// ([`Partition`]). Decided ONCE at admission (`POST /api/jobs`) —
    /// from an explicit body value or the sim-chain origin of the
    /// creating request — and immutable thereafter: a real operator
    /// can click around a simulated Job all day without making it
    /// real. Every event about the Job (job + step state events and
    /// markers) inherits this as its `_partition` / `_simulated`
    /// payload markers, so the value on the packet — not the
    /// transport context of any later write — is the source of truth.
    ///
    /// On the wire this is TWO keys (`partition` + the legacy
    /// `simulated`, derived as not-real) and reads either, so
    /// pre-flag payloads (old audit_log events, old clients)
    /// deserialize as real and an N-1 client that only knows the bool
    /// still fails closed on a shadow packet. See `partition::wire`.
    #[serde(flatten, with = "crate::partition::wire")]
    pub partition: Partition,
}

impl Job {
    pub fn new(
        kind: impl Into<String>,
        subject: Subject,
        title: impl Into<String>,
        owner_id: impl Into<String>,
        priority: Priority,
        opened_on: NaiveDate,
    ) -> Self {
        Self {
            id: JobId::new(),
            kind: kind.into(),
            workflow_version: default_workflow_version(),
            subject,
            title: title.into(),
            owner_id: owner_id.into(),
            status: JobStatus::Draft,
            priority,
            opened_on,
            // Server-stamped at admission, not by a constructor: a
            // `Job::new` in a sim or replay path has no admission
            // instant to report, and inventing one here would be the
            // habit this field replaces.
            opened_at: None,
            due_on: None,
            closed_on: None,
            metadata: serde_json::Value::Object(serde_json::Map::new()),
            tags: Vec::new(),
            partition: Partition::Real,
        }
    }

    pub fn with_due_on(mut self, due_on: NaiveDate) -> Self {
        self.due_on = Some(due_on);
        self
    }

    /// Override the auto-generated `JobId` with one supplied by
    /// the caller. Used by sim/replay paths that derive IDs from
    /// a seeded RNG so two runs with identical inputs produce
    /// byte-identical output (correctness-protocol property 5).
    /// Production callers that don't need replay determinism
    /// stay on the `Job::new` default.
    pub fn with_id(mut self, id: JobId) -> Self {
        self.id = id;
        self
    }

    /// Set the Workflow version this Job opened under. Production goes
    /// through the create handler, which stamps the kind's active
    /// version; this builder is for sim/replay/test paths that
    /// construct a Job directly.
    pub fn with_workflow_version(mut self, version: i32) -> Self {
        self.workflow_version = version;
        self
    }

    pub fn with_metadata(mut self, metadata: serde_json::Value) -> Self {
        self.metadata = metadata;
        self
    }

    pub fn with_tags(mut self, tags: Vec<String>) -> Self {
        self.tags = tags;
        self
    }

    /// Fix the Job's partition at construction. Sim engines set
    /// `Simulated` so admission fixes the value from the packet
    /// itself, not from per-event stamping.
    pub fn with_partition(mut self, partition: Partition) -> Self {
        self.partition = partition;
        self
    }
}

/// A step-authored completion-contract field (inline authoring —
/// architecture-decisions.md §Step types are property bundles):
/// the same schema language registry bundles carry,
/// declared per step in the Workflow. Validation is the union of the
/// bundle's fields and these.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepField {
    pub name: String,
    pub field_type: String,
    #[serde(default)]
    pub required: bool,
    /// Which party supplies this field's value. `serde(default)` so
    /// every field authored before this existed reads as `Executor` —
    /// required-at-done, exactly the contract it already had.
    #[serde(default)]
    pub filled_by: FilledBy,
    /// For an `array` field: the keys every element must carry, each
    /// with a non-empty string value. Registry data, so a protocol can
    /// state the SHAPE of its structured input and not only its
    /// presence — a design doc's `questions` are `[{anchor, title,
    /// proposal}]`, and eight packets in one session (2026-09-04/05)
    /// were admitted with no `title` on any element and dead-ended at
    /// "nothing to review". Empty (the default) means any element
    /// shape is accepted, which is what every field authored before
    /// this existed already meant.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub item_keys: Vec<String>,
    /// For an `array` field of `{anchor, …}` elements: the name of
    /// another array field on the same step whose every element's
    /// `anchor` must appear as the `anchor` of one element here, checked
    /// required-at-done. Registry data for a cross-field contract: a
    /// design doc's `resolutions` COVER its `questions`, so the review
    /// cannot complete with a question unanswered. Measured 2026-09-11
    /// (0ef658e6): four design packets reached `fold` with their review
    /// completed and ZERO resolutions against 2, 3, 3 and 4 questions —
    /// twelve judgements recorded nowhere — because `resolutions` was
    /// not a declared field and nothing related it to `questions`. None
    /// (the default) means no coverage contract, which is what every
    /// field authored before this existed already meant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub covers: Option<String>,
    /// For an `array` field of `{anchor, …}` elements: the name of
    /// another array field on the same step whose anchors an element
    /// here may BIND, by carrying a key of that same name holding a list
    /// of them. Checked at every write that touches either field (the
    /// step merge door) and again at done: a bound anchor the other
    /// field does not carry is refused, naming it. Registry data for the
    /// relation design 26a89f11 decided — a design question binds the
    /// exhibits it is asked about (`questions` binds `exhibits`), and a
    /// binding to an exhibit nobody attached would render as a question
    /// pointing at nothing. None (the default) means no binding, which is
    /// what every field authored before this existed already meant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binds: Option<String>,
    /// For an `array` field: the most UTF-8 bytes any one STRING value of
    /// an element may hold, checked at every write that touches the field
    /// and again at done. A design exhibit's `html` rides inline in step
    /// metadata up to a bound (design 26a89f11: 256 KB), and a bound
    /// stated nowhere is a bound nobody holds. It measures the string, not
    /// its JSON encoding, so the number an author reads off `ls -l` is the
    /// number the refusal names. None (the default) means unbounded, which
    /// is what every field authored before this existed already meant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_value_max_bytes: Option<u64>,
    /// For an `array` field: keys of which every element must carry
    /// EXACTLY ONE, as a non-empty string — the "one of" twin of
    /// `item_keys`, which names keys an element carries ALL of. Carrying
    /// two is refused at every write that touches the field (a record
    /// that says two things about one element is ambiguous whoever reads
    /// it); carrying none is refused at done, the way a missing item key
    /// is. Registry data for design 26a89f11's second arm: an exhibit is
    /// `{anchor, title}` plus its bytes inline as `html` OR, over the
    /// inline bound, a `file_ref` into the file store — never both, and
    /// never neither. Empty (the default) means no such choice, which is
    /// what every field authored before this existed already meant.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub item_one_of: Vec<String>,
    /// The ONE party that may write this key while the step is open
    /// (design f623e425, David 2026-09-25; backlog 6c9183de). A key a
    /// human signs — an ops-request approve step's `plan`, `verb`,
    /// `host`, `args`, `rendered_plan_sha256` — was writable by anyone
    /// with Update on the step, so the passkey could be asked to sign
    /// content the runner never rendered. A declared writer is a
    /// credential PRINCIPAL (`runner:ops`), and the step doors admit a
    /// change to the key only from a caller the server resolved from a
    /// presented credential for that principal — never from the
    /// self-asserted `x-boss-user` id, which every machine-door caller
    /// can type (`field_writer` holds the rule). Registry data, so a
    /// protocol adopts it by writing a row, never by a branch in the
    /// step handler. None (the default) means any caller the policy
    /// admits, which is what every field authored before this existed
    /// already meant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writer: Option<String>,
    /// For a REQUIRED field: the explicitly declared values of a sibling
    /// enum on the same step for which this field may be absent at done
    /// (design 5415496a Q1, David 2026-11-27; backlog 7c0fd1e3). A
    /// backlog item's `draft-design` requires `design_id`, and a draft
    /// that finds the claim dead has no design to name, so the item sat
    /// there with no honest exit. The exception is versioned registry
    /// data: a row carries it from the version that declares it, and
    /// every older version, which carries none, keeps its unconditional
    /// requirement. An absent sibling, or any value not listed, keeps the
    /// requirement too, so the exception can only be taken by naming it.
    /// The workflow compiler (workflow_lint.rs) refuses one on an
    /// optional field, on itself, or naming a value outside the sibling's
    /// enum. None (the default) means always required when `required`,
    /// which is what every field authored before this existed already
    /// meant — and what an older reader that drops the key enforces, so
    /// a reader behind the row fails closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub optional_when: Option<OptionalWhen>,
}

/// The sibling-enum exception a required [`StepField`] may declare: it is
/// optional at done when the step's `field` holds one of `values`.
/// Strict, because a misspelt key here would silently declare no
/// exception at all — or, read loosely, a different one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OptionalWhen {
    /// The sibling field on the same step, an enum (`a|b|c`).
    pub field: String,
    /// The members of that enum for which the requirement is lifted.
    pub values: Vec<String>,
}

impl OptionalWhen {
    /// Does `metadata` take this exception? Only a string member of the
    /// declared set does: an absent sibling, another value or a
    /// non-string keeps the field required.
    pub fn holds(&self, metadata: &serde_json::Value) -> bool {
        metadata
            .get(self.field.as_str())
            .and_then(|v| v.as_str())
            .is_some_and(|v| self.values.iter().any(|w| w == v))
    }
}

impl StepField {
    /// Start with the same contract as a registry field authored with
    /// only its name and type. A fixture can override the constraints it
    /// exercises without copying every later serde default (caa2acc9 D1).
    pub fn new(name: impl Into<String>, field_type: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            field_type: field_type.into(),
            required: false,
            filled_by: FilledBy::default(),
            item_keys: Vec::new(),
            covers: None,
            binds: None,
            item_value_max_bytes: None,
            item_one_of: Vec::new(),
            writer: None,
            optional_when: None,
        }
    }
}

/// Who supplies a step field's value — the enforcement point follows
/// the party who can actually fix an omission.
///
/// Required-at-done is correct for fields the EXECUTOR fills while
/// doing the work (`scheduled_at`, `decision`): they cannot exist at
/// create, so validating them there would be wrong. It is wrong for
/// fields the FILER must supply for the work to be doable at all (a
/// design review's `markdown`): deferring those to completion detonates
/// the 400 on the executor mid-work — the party least able to fix it.
/// A `Filer` field is validated at admission (job create), where the
/// filer is still on the line; completion validation is unchanged.
///
/// Protocol data, not a code path (§9): which fields a step's filer
/// owes is declared on the Workflow row (`filled_by = "filer"` in the
/// bundle TOML), never matched on kind in core. The default keeps
/// every existing spec byte-for-byte unchanged in meaning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum FilledBy {
    /// Filled in during the work; validated when the step completes.
    /// Today's behaviour, and the default so every field authored
    /// before this existed keeps its current meaning.
    #[default]
    Executor,
    /// Supplied by whoever files the Job; validated at admission so a
    /// missing value refuses the packet before anyone claims it.
    Filer,
}

/// One sign-off stamp (architecture-decisions.md §Step types are
/// property bundles): an authenticated authority's
/// attestation of a step *in its current shape*. Policy-checked at
/// stamp time and recorded as its own audit event; `shape_hash`
/// binds the stamp to the content it attested.
/// How hard a stamp was to produce.
///
/// A stamp already answers WHO attested and WHAT they attested
/// (`shape_hash`). It never answered how strong the evidence was, so
/// "David clicked approve" and "David logged in this morning and
/// something clicked approve" were the same fact.
///
/// David, 2026-08-16: *"Passkey authorization as actor-auth feature
/// for job packets is broadly useful. Let's make sure we design and
/// build it that way."* — so this is a property of a STAMP, not a
/// feature of one workflow. Elevation, a payment release, a deploy
/// sign-off and an incident's closure all want it and none should
/// invent it.
///
/// ORDERED, and the order is the whole contract: a step declares the
/// minimum it will accept and the endpoint refuses anything weaker.
/// Adding a variant means deciding where it sits on that scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Assurance {
    /// An authenticated session said yes. Today's behaviour, and the
    /// default so that every existing stamp and every existing
    /// protocol keeps its current meaning.
    #[default]
    Session,
    /// A fresh WebAuthn assertion proved the actor was present, over a
    /// challenge bound to this step's `shape_hash`. The signature is
    /// itself the binding: it cannot be replayed against a different
    /// step (different challenge) or against an edited one (the hash
    /// moved).
    Presence,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SignOffStamp {
    /// Who stamped — an employee id (stamping is a human act; the
    /// policy-gated external-override path records its own stamp).
    pub authority_id: String,
    /// The required-role this stamp satisfies.
    pub role: String,
    pub stamped_at: chrono::DateTime<chrono::Utc>,
    /// `step_shape_hash` of the step when stamped.
    pub shape_hash: String,
    /// How strong the evidence was. `serde(default)` so every stamp
    /// written before this field existed reads as `Session`, which is
    /// exactly what it was.
    #[serde(default)]
    pub assurance: Assurance,
    /// Presence stamps only: the server nonce folded into the WebAuthn
    /// challenge (`sha256(shape_hash || ":" || nonce)`). Recorded so a
    /// stamp names the exact single-use challenge that produced it —
    /// the audit trail from stamp back to ceremony. Absent on Session
    /// stamps and on every stamp written before presence existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence_nonce: Option<String>,
    /// When the stamp DIED: the instant of the edit that took the shape
    /// it signed off the step (design 87329a13, option C decided
    /// 2026-09-25). A dead stamp stays on the step — it is the record of
    /// what was signed — and never counts again, even if the content
    /// comes back byte for byte: that A-B-A revived a withdrawn passkey
    /// approval (backlog c085256d). Written by the server in the edit's
    /// own write, never by a caller; absent on a live stamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voided_at: Option<chrono::DateTime<chrono::Utc>>,
    /// The `jobs.step.stamps_invalidated` event that voided it — the
    /// event lists this stamp, and the rebuild applies the void from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voided_by_event: Option<uuid::Uuid>,
}

impl SignOffStamp {
    /// Whether `other` is this same stamp — the same act of signing,
    /// told apart by everything the stamp recorded when it was made. A
    /// void is carried from one copy of a stamp to another by this.
    pub fn same_stamp(&self, other: &SignOffStamp) -> bool {
        self.authority_id == other.authority_id
            && self.role == other.role
            && self.stamped_at == other.stamped_at
            && self.shape_hash == other.shape_hash
            && self.presence_nonce == other.presence_nonce
    }
}

/// [`Step::apply_voids`] over a bare list of stamps — for a reader that
/// holds a row's stamps without the rest of its step (the rebuild).
pub fn apply_voids(stamps: &mut [SignOffStamp], from: &[SignOffStamp]) {
    for st in stamps.iter_mut().filter(|st| st.voided_at.is_none()) {
        if let Some(dead) = from
            .iter()
            .find(|d| d.voided_at.is_some() && d.same_stamp(st))
        {
            st.voided_at = dead.voided_at;
            st.voided_by_event = dead.voided_by_event;
        }
    }
}

/// HOW LONG A PRESENCE STAMP CARRIES ITS STEP'S COMPLETION, in hours,
/// counted from the stamp's `stamped_at` on the clock that wrote it.
///
/// Design 1ce67f7e, question `stamp-age`, decided by David 2026-10-07:
/// 72 hours "for now" (the proposal said 24). A step whose approval IS
/// its passkey stamps completes on them with no second ceremony; what a
/// stamp does not have, and the two-minute ticket did, is an end. This
/// is it: an approval given and then forgotten does not complete a step
/// days later. "For now" means it will be revisited, so it is ONE
/// declared value — every reader takes it from here, the refusal prints
/// it, and no second literal exists to fall behind it (CLAUDE.md §9a).
///
/// It bounds COMPLETING the step, nothing else. A consumer that ACTS on
/// an approval keeps its own tighter bound: the ops runner runs an
/// approved plan within ten minutes of the signature (`APPROVAL_TTL_S`,
/// infra/ops/ops-runner.sh), judged on the stamp, whoever completed.
pub const PRESENCE_STAMP_COMPLETES_FOR_HOURS: i64 = 72;

/// How far AHEAD of the clock a stamp may be dated and still be judged
/// by age. An age cannot be read off a stamp dated after `now`: the
/// clock went back (a sim epoch restarted) or two replicas disagree, and
/// without this bound such a stamp would never grow old. Minutes, so
/// ordinary skew between two reads of one clock port refuses nothing.
pub const STAMP_CLOCK_TOLERANCE_MINUTES: i64 = 5;

/// [`Step::stamped_presence`]'s answer.
#[derive(Debug, Clone, PartialEq)]
pub enum StampedPresence<'a> {
    /// The step names no sign-off role, so no stamp can stand for its
    /// completion: the completing request carries the proof itself.
    NoRoles,
    /// Every required role is carried; one stamp per role, in the order
    /// the step requires them — what a completion records it stood on.
    Carried(Vec<&'a SignOffStamp>),
    /// At least one required role is not carried; every such role, in
    /// the order the step requires them.
    Owed(Vec<StampOwed>),
}

/// One required role whose stamps do not carry the step's completion,
/// and the stamp that came closest — named so the refusal can say whose
/// signature is asked for again.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StampOwed {
    pub role: String,
    pub why: StampOwedWhy,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authority_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stamped_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl StampOwed {
    fn of(role: &str, why: StampOwedWhy, stamp: Option<&SignOffStamp>) -> Self {
        Self {
            role: role.to_string(),
            why,
            authority_id: stamp.map(|st| st.authority_id.clone()),
            stamped_at: stamp.map(|st| st.stamped_at),
        }
    }

    /// One sentence a person can act on.
    pub fn sentence(&self) -> String {
        let who = self.authority_id.as_deref().unwrap_or("unknown");
        let when = self
            .stamped_at
            .map(|at| at.to_rfc3339())
            .unwrap_or_default();
        let role = &self.role;
        match self.why {
            StampOwedWhy::NoLiveStamp => format!(
                "role {role} has no live presence stamp over the current content (never \
                 signed, or its stamp died when the content changed)"
            ),
            StampOwedWhy::BelowPresence => format!(
                "role {role} is signed by {who} at {when} on a session, not a passkey: that \
                 stamp does not carry a presence step"
            ),
            StampOwedWhy::TooOld => format!(
                "role {role} was signed by {who} at {when}, more than \
                 {PRESENCE_STAMP_COMPLETES_FOR_HOURS} hours ago: a presence stamp carries its \
                 step's completion for {PRESENCE_STAMP_COMPLETES_FOR_HOURS} hours"
            ),
            StampOwedWhy::DatedAhead => format!(
                "role {role} is signed by {who} at {when}, which is after this service's \
                 clock: a stamp that cannot be dated cannot be aged"
            ),
        }
    }
}

/// Why a required role's stamps do not carry the completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum StampOwedWhy {
    /// No stamp of the role is live: none was written, each was voided,
    /// or each signs a shape the step no longer has.
    NoLiveStamp,
    /// The role's live stamp was written on a session.
    BelowPresence,
    /// The role's newest live presence stamp is older than
    /// [`PRESENCE_STAMP_COMPLETES_FOR_HOURS`].
    TooOld,
    /// The role's newest live presence stamp is dated more than
    /// [`STAMP_CLOCK_TOLERANCE_MINUTES`] after `now`.
    DatedAhead,
}

/// Hash of a step's completion-relevant content — what a sign-off
/// stamp attests. Title + metadata, canonically serialized (sorted
/// keys) so hashing is insertion-order independent. Fields that
/// don't change what is being agreed to (status, assignee, sort
/// order, plugin pin) are deliberately excluded.
///
/// A KEY IS WRITTEN JSON-ENCODED, as a value is (security review of
/// backlog fd7090cc, 2026-09-24). It was written raw, so a key carrying
/// `:` and `,` could spell its neighbours — `{"zz":1,"zzz":2}` and
/// `{"zz:1,zzz":2}` hashed alike, and a stamp over one shape verified on
/// the other. An encoded key ends where its closing quote does.
/// infra/ops/ops-runner.sh computes this same hash in jq and is pinned
/// equal to it by ops_runner_approval_sh.rs (CLAUDE.md §9a). Changing
/// the form re-hashes every step, so a stamp taken on a still-open step
/// before this landed no longer matches and must be taken again. The
/// server never re-judges a completed step's stamps; the ops-runner
/// does, on an approve step, but its approvals expire in ten minutes.
pub fn step_shape_hash(title: &str, metadata: &serde_json::Value) -> String {
    use sha2::{Digest, Sha256};
    let mut buf = Vec::new();
    buf.extend_from_slice(title.as_bytes());
    buf.push(0);
    buf.extend_from_slice(&canonical_json_bytes(metadata));
    let mut h = Sha256::new();
    h.update(&buf);
    hex::encode(h.finalize())
}

/// The existing step-shape encoding, shared with immutable record equality.
/// This is an unambiguous encoding rather than a JSON document: delimiters
/// deliberately retain their historical form so existing shape hashes stay fixed.
pub fn canonical_json_bytes(value: &serde_json::Value) -> Vec<u8> {
    fn canonical(v: &serde_json::Value, out: &mut Vec<u8>) {
        match v {
            serde_json::Value::Object(m) => {
                let mut keys: Vec<_> = m.keys().collect();
                keys.sort();
                out.push(b'{');
                for k in keys {
                    let encoded = serde_json::Value::String(k.clone()).to_string();
                    out.extend_from_slice(encoded.as_bytes());
                    out.push(b':');
                    canonical(&m[k], out);
                    out.push(b',');
                }
                out.push(b'}');
            }
            serde_json::Value::Array(a) => {
                out.push(b'[');
                for x in a {
                    canonical(x, out);
                    out.push(b',');
                }
                out.push(b']');
            }
            other => out.extend_from_slice(other.to_string().as_bytes()),
        }
    }
    let mut buf = Vec::new();
    canonical(value, &mut buf);
    buf
}

/// The key a SLIM listed step carries (`"slim": true`), and the reason
/// [`Step`]'s `Deserialize` refuses one.
///
/// `GET /api/jobs` serves each listed step without `metadata` and
/// `fields` unless the read asks `full=true` (backlog 9b473d4a, the
/// default since ea80b5fd). Both keys default on `Step` — a `POST` body
/// may carry a title alone — so a slim step would otherwise parse as a
/// step that recorded NOTHING, and a typed reader that forgot the flag
/// would read "no receipt", "no plan", "no verdict" where the wire held
/// no answer at all. That is the answers-instead-of-erroring shape
/// CLAUDE.md §Doors names, so the server marks the shape on each slim
/// step and the typed parse refuses it, naming the read that fixes it.
pub const SLIM_STEP_MARKER: &str = "slim";

/// A line item on a Job — one typed unit of work that must be completed.
///
/// `Serialize`/`Deserialize` are derived as `remote = "Self"` so the
/// trait impls below can refuse a [`SLIM_STEP_MARKER`] step before the
/// derived parse runs; the wire shape is exactly the derived one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(remote = "Self")]
pub struct Step {
    #[serde(default)]
    pub id: StepId,
    #[serde(default)]
    pub job_id: JobId,
    #[serde(default = "default_step_kind")]
    pub kind: String,
    pub title: String,
    /// The spec slug this step materialized from — the stable
    /// machine-facing identifier ("build", "gate"), distinct from
    /// `title`, which is rendered display text. Machine callers
    /// (boss-step.sh, deploy scripts) address steps by this; `None`
    /// on steps created outside a Workflow spec or before the column
    /// existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec_slug: Option<String>,
    #[serde(default)]
    pub assignee_id: Option<String>,
    #[serde(default)]
    pub status: StepStatus,
    #[serde(default)]
    pub sort_order: i32,
    /// Upstream steps this step's `ready_when` predicate references,
    /// derived at materialization. Not the gate — the predicate is —
    /// but a denormalized edge list the SPA renders the DAG from and
    /// the re-evaluator keys its dependency index on.
    #[serde(default)]
    pub blocked_by: Vec<StepId>,
    /// Role codes that must each stamp this step in its current shape
    /// before it may complete (the sign-off contract). Materialized from the
    /// step type's bundle (with `@authority_role` resolved to this
    /// step's authority_role). Empty = no sign-offs required.
    #[serde(default)]
    pub sign_offs_required: Vec<String>,
    /// The weakest stamp this step will accept. `None` means "whatever
    /// the StepType's floor says", which is `Session` unless the kind
    /// raises it — so an unset field changes nothing.
    ///
    /// Declared on the step rather than only on the kind because two
    /// `sign-off` steps can want different strengths depending on what
    /// they gate: the same kind approves a stationery order and a
    /// production deploy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assurance_required: Option<Assurance>,
    /// Step-authored completion-contract fields (inline authoring): validated
    /// at completion in union with the step type's bundle fields.
    #[serde(default)]
    pub fields: Vec<StepField>,
    /// Stamps collected so far. A stamp attests the step *in the
    /// shape it had when stamped* (`shape_hash`); completion counts
    /// only [`Step::live_stamps`] — never voided, on the current shape.
    /// The edit that moves the shape voids every live stamp for good
    /// (design 87329a13). Dead stamps stay recorded — they are
    /// provenance, not validity.
    #[serde(default)]
    pub sign_offs: Vec<SignOffStamp>,
    #[serde(default)]
    pub completed_on: Option<NaiveDate>,
    /// Who completed the step: the actor the API signed the completing
    /// write with. Server-stamped at the flip to `completed`, never
    /// client-supplied — a body's value is overwritten — and frozen
    /// with the row afterwards. A human session and a machine actor are
    /// told apart by the id itself (`emp-…` vs `automation:…` vs
    /// `<mode>:<model>`), which is the whole point: a decision a person
    /// made must be distinguishable from a rule copying a field after
    /// the fact (c17871fe). `None` on steps that predate the stamp or
    /// have not completed.
    #[serde(default)]
    pub completed_by: Option<crate::actor::ActorId>,
    /// The instant the step completed, from the same clock that dates
    /// `completed_on`. Same ownership as `completed_by`.
    #[serde(default)]
    pub completed_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default = "default_metadata")]
    pub metadata: serde_json::Value,
    #[serde(default)]
    pub notes: Option<String>,
    /// Plugin version snapshotted at step creation time. Zero means
    /// "no plugin" (the step renders through an in-tree surface) or
    /// "snapshot not taken yet". The writer sets it once on insert by
    /// looking up the active plugin for the step's kind; republishing
    /// the plugin later doesn't retroactively change which bundle a
    /// long-running job's step is pinned against.
    #[serde(default)]
    pub step_plugin_version: i32,
    /// Optional pointer to a child Job when this Step's work
    /// decomposes further. `Some(id)` means "traversal into this
    /// Step descends into that Job's step graph" — the structural
    /// realization of Step-as-Job recursion. Default
    /// `None` for ordinary steps.
    #[serde(default)]
    pub embedded_job: Option<JobId>,
}

impl Serialize for Step {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        // The derived (inherent) serializer: the wire shape is unchanged.
        Step::serialize(self, serializer)
    }
}

impl<'de> Deserialize<'de> for Step {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let value = serde_json::Value::deserialize(deserializer)?;
        if value.get(SLIM_STEP_MARKER).is_some() {
            return Err(D::Error::custom(
                "a slim listed step (no metadata, no fields) is not a Step: \
                 read the list with full=true, or GET /api/jobs/{id}",
            ));
        }
        Step::deserialize(value).map_err(D::Error::custom)
    }
}

fn default_workflow_version() -> i32 {
    1
}

fn default_step_kind() -> String {
    "generic".to_string()
}

fn default_metadata() -> serde_json::Value {
    serde_json::Value::Object(serde_json::Map::new())
}

impl Step {
    pub fn new(
        job_id: JobId,
        kind: impl Into<String>,
        title: impl Into<String>,
        sort_order: i32,
    ) -> Self {
        Self {
            id: StepId::new(),
            job_id,
            kind: kind.into(),
            title: title.into(),
            spec_slug: None,
            assignee_id: None,
            // New Steps default to Pending (ready_when not yet
            // satisfied). The re-evaluator promotes Pending → Ready
            // when the step's predicate first evaluates true. See the
            // `StepStatus` doc comment.
            status: StepStatus::Pending,
            sort_order,
            blocked_by: Vec::new(),
            sign_offs_required: Vec::new(),
            assurance_required: None,
            sign_offs: Vec::new(),
            fields: Vec::new(),
            completed_on: None,
            completed_by: None,
            completed_at: None,
            metadata: serde_json::Value::Object(serde_json::Map::new()),
            notes: None,
            step_plugin_version: 0,
            embedded_job: None,
        }
    }

    pub fn with_assignee(mut self, assignee_id: impl Into<String>) -> Self {
        self.assignee_id = Some(assignee_id.into());
        self
    }

    pub fn with_sign_offs_required(mut self, roles: Vec<String>) -> Self {
        self.sign_offs_required = roles;
        self
    }

    /// [`step_shape_hash`] of this step as it stands.
    pub fn shape_hash(&self) -> String {
        step_shape_hash(&self.title, &self.metadata)
    }

    /// THE ONE RULE for which stamps count (design 87329a13): a stamp is
    /// live when it was never voided AND it attests the step's current
    /// shape. The completion's sign-off contract, the 409 that names the
    /// roles still owed, and the sign-off door's idempotent re-stamp all
    /// read this, and nothing else decides it — one fact read in three
    /// places was three chances to disagree (CLAUDE.md §9a).
    ///
    /// The void is what the shape compare alone could not say. Until
    /// 2026-09-25 a stamp counted whenever its hash matched, so content
    /// taken off the step and put back (A-B-A) revived a withdrawn
    /// approval (backlog c085256d).
    pub fn live_stamps(&self) -> impl Iterator<Item = &SignOffStamp> {
        let current = self.shape_hash();
        self.sign_offs
            .iter()
            .filter(move |st| st.voided_at.is_none() && st.shape_hash == current)
    }

    /// Every required role that holds no live stamp, in the order the
    /// step requires them — the 409's `missing_or_stale_roles`.
    pub fn roles_without_a_live_stamp(&self) -> Vec<&str> {
        self.sign_offs_required
            .iter()
            .filter(|role| !self.live_stamps().any(|st| &st.role == *role))
            .map(String::as_str)
            .collect()
    }

    /// True when every required role holds a live stamp.
    pub fn sign_offs_satisfied(&self) -> bool {
        self.roles_without_a_live_stamp().is_empty()
    }

    /// WHETHER THIS STEP'S STAMPS CARRY ITS COMPLETION AT PRESENCE
    /// (design 1ce67f7e, decided 2026-10-07): every role the step
    /// requires holds a LIVE stamp ([`Step::live_stamps`], the one rule)
    /// that a passkey produced, and the newest such stamp of each role is
    /// no older than [`PRESENCE_STAMP_COMPLETES_FOR_HOURS`] at `now`.
    ///
    /// `now` is the clock the stamps were written with — the service's
    /// clock port, the sim clock on a simulated instance — never the
    /// wall clock beside it: an age is a difference, and it means
    /// something only between two reads of one clock.
    ///
    /// THREE ANSWERS, NEVER TWO. A step that names no role has no stamp
    /// to stand on, and "every role of none" is vacuously true: answered
    /// as a boolean, the presence step with no sign-off roles — the shape
    /// packet d5efbb3c was completed in with no ceremony (backlog
    /// 148549c5) — would read as carried. [`StampedPresence::NoRoles`]
    /// is its own arm so no caller can take it for a pass.
    ///
    /// The stamps' ASSURANCE is read off each stamp, not assumed from the
    /// step: `assurance_required` is not in the shape hash, and a re-pin
    /// re-projects it onto an open step (`repin.rs`), so a step can come
    /// to require presence while holding a live stamp a session wrote.
    pub fn stamped_presence(&self, now: chrono::DateTime<chrono::Utc>) -> StampedPresence<'_> {
        if self.sign_offs_required.is_empty() {
            return StampedPresence::NoRoles;
        }
        let mut carried = Vec::new();
        let mut owed = Vec::new();
        for role in &self.sign_offs_required {
            match self.presence_stamp_of(role, now) {
                Ok(st) => carried.push(st),
                Err(short) => owed.push(short),
            }
        }
        if owed.is_empty() {
            StampedPresence::Carried(carried)
        } else {
            StampedPresence::Owed(owed)
        }
    }

    /// The stamp that carries `role` at presence, or what the role owes —
    /// the per-role half of [`Step::stamped_presence`], and the one place
    /// liveness, assurance and age are read together.
    ///
    /// The role is carried by its newest live presence stamp that can be
    /// DATED inside the window: a signature renewed after its
    /// predecessor aged out is the role's word now, and the older stamp
    /// beside it is history. When none is inside the window the role's
    /// newest presence stamp is the one named, so the refusal says whose
    /// signature is asked for again.
    pub fn presence_stamp_of(
        &self,
        role: &str,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<&SignOffStamp, StampOwed> {
        let oldest = now - chrono::Duration::hours(PRESENCE_STAMP_COMPLETES_FOR_HOURS);
        let latest = now + chrono::Duration::minutes(STAMP_CLOCK_TOLERANCE_MINUTES);
        let live = || self.live_stamps().filter(|st| st.role == role);
        let by_passkey = || live().filter(|st| st.assurance >= Assurance::Presence);
        if let Some(st) = by_passkey()
            .filter(|st| st.stamped_at >= oldest && st.stamped_at <= latest)
            .max_by_key(|st| st.stamped_at)
        {
            return Ok(st);
        }
        Err(match by_passkey().max_by_key(|st| st.stamped_at) {
            Some(st) if st.stamped_at > latest => {
                StampOwed::of(role, StampOwedWhy::DatedAhead, Some(st))
            }
            Some(st) => StampOwed::of(role, StampOwedWhy::TooOld, Some(st)),
            None => match live().max_by_key(|st| st.stamped_at) {
                Some(weak) => StampOwed::of(role, StampOwedWhy::BelowPresence, Some(weak)),
                None => StampOwed::of(role, StampOwedWhy::NoLiveStamp, None),
            },
        })
    }

    /// A STAMP DIES WHEN THE SHAPE IT SIGNED LEAVES THE STEP (design
    /// 87329a13, option C). Called by every write that can move a
    /// step's content, with the shape the step had before it: when the
    /// shape moved, every stamp not already dead is voided — marked
    /// `voided_at` / `voided_by_event`, never removed — and copies of
    /// the stamps it voided are returned for the event that records it.
    /// An unmoved shape voids nothing.
    ///
    /// EVERY stamp still alive, not only those on `shape_before`. Under
    /// this rule a live stamp is always on the current shape, so the two
    /// are the same set — except for a stamp written before the rule,
    /// which a past edit left stale without killing. Voiding it too is
    /// what that edit would have done, and leaving it alive would let a
    /// later edit back to its shape revive it.
    pub fn void_stamps_if_moved(
        &mut self,
        shape_before: &str,
        at: chrono::DateTime<chrono::Utc>,
        by_event: uuid::Uuid,
    ) -> Vec<SignOffStamp> {
        if self.shape_hash() == shape_before {
            return Vec::new();
        }
        self.sign_offs
            .iter_mut()
            .filter(|st| st.voided_at.is_none())
            .map(|st| {
                st.voided_at = Some(at);
                st.voided_by_event = Some(by_event);
                st.clone()
            })
            .collect()
    }

    /// Carry the voids `from` records onto this step's copies of the same
    /// stamps. A void only ever lands; one this step already records is
    /// kept as it is, and nothing is added, removed or revived — so a
    /// write carrying a stale copy of the stamps cannot bring a dead one
    /// back, and a replayed event cannot move a void it did not make.
    pub fn apply_voids(&mut self, from: &[SignOffStamp]) {
        apply_voids(&mut self.sign_offs, from);
    }

    pub fn with_blocked_by(mut self, blocked_by: Vec<StepId>) -> Self {
        self.blocked_by = blocked_by;
        self
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_id_unique() {
        let a = JobId::new();
        let b = JobId::new();
        assert_ne!(a, b);
    }

    #[test]
    fn step_id_unique() {
        let a = StepId::new();
        let b = StepId::new();
        assert_ne!(a, b);
    }

    #[test]
    fn job_serde_round_trip() {
        let job = Job::new(
            "test-kind",
            Subject::new("asset", "sys-001"),
            "Test job",
            "emp-42",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 4, 16).unwrap(),
        );
        let json = serde_json::to_string(&job).unwrap();
        let back: Job = serde_json::from_str(&json).unwrap();
        assert_eq!(job, back);
    }

    /// `opened_at` is a FIELD, not a filer habit (backlog 6c2eba00,
    /// design f2cdff23). It is server-stamped at admission, so
    /// `Job::new` leaves it absent; and it is `#[serde(default)]`, so
    /// every `jobs.job.created` payload written before the promotion
    /// still deserializes — a rebuild over an old slice must not fail,
    /// and must not invent an instant nobody observed.
    #[test]
    fn job_opened_at_is_absent_until_something_stamps_it() {
        let mut job = Job::new(
            "test-kind",
            Subject::new("asset", "sys-001"),
            "Test job",
            "emp-42",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 4, 16).unwrap(),
        );
        assert_eq!(job.opened_at, None, "Job::new must not invent an instant");

        let at = "2026-09-20T17:40:16.732718729Z"
            .parse::<chrono::DateTime<chrono::Utc>>()
            .unwrap();
        job.opened_at = Some(at);
        let v = serde_json::to_value(&job).unwrap();
        assert!(v.get("opened_at").is_some(), "the stamp rides the wire");
        let back: Job = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(back.opened_at, Some(at), "sub-second resolution survives");

        let mut pre = v;
        pre.as_object_mut().unwrap().remove("opened_at");
        let back: Job = serde_json::from_value(pre).unwrap();
        assert_eq!(back.opened_at, None);
    }

    #[test]
    fn job_partition_defaults_real_for_pre_flag_payloads() {
        // Old audit_log payloads (and old clients) predate both the
        // `simulated` field and the `partition` one. The wire reader
        // must admit them as real Jobs — a rebuild over a pre-flag
        // slice must not fail, and must not invent a simulated
        // company.
        let job = Job::new(
            "test-kind",
            Subject::new("asset", "sys-001"),
            "Test job",
            "emp-42",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 4, 16).unwrap(),
        );
        let mut v = serde_json::to_value(&job).unwrap();
        v.as_object_mut().unwrap().remove("simulated");
        v.as_object_mut().unwrap().remove("partition");
        let back: Job = serde_json::from_value(v).unwrap();
        assert_eq!(back.partition, Partition::Real);

        // And the builder fixes it at construction for sim engines.
        assert_eq!(
            job.with_partition(Partition::Simulated).partition,
            Partition::Simulated
        );
    }

    #[test]
    fn job_wire_carries_partition_and_the_derived_legacy_bool() {
        // Expand/contract (packet 508cc38c): `simulated` stays on the
        // wire for N-1 readers, derived as not-real — so a client that
        // only knows the bool fails closed on a shadow packet — and an
        // N-1 body that sends only `simulated: true` reads as the
        // simulated company.
        let job = Job::new(
            "test-kind",
            Subject::new("asset", "sys-001"),
            "Test job",
            "emp-42",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 4, 16).unwrap(),
        )
        .with_partition(Partition::Shadow);
        let v = serde_json::to_value(&job).unwrap();
        assert_eq!(v["partition"], "shadow");
        assert_eq!(v["simulated"], true);
        let back: Job = serde_json::from_value(v).unwrap();
        assert_eq!(back, job);

        let mut legacy = serde_json::to_value(&job).unwrap();
        legacy.as_object_mut().unwrap().remove("partition");
        legacy["simulated"] = serde_json::Value::Bool(true);
        let back: Job = serde_json::from_value(legacy).unwrap();
        assert_eq!(back.partition, Partition::Simulated);
    }

    #[test]
    fn step_serde_round_trip() {
        let job_id = JobId::new();
        let step = Step::new(job_id, "generic", "QA passed", 3)
            .with_assignee("emp-10")
            .with_sign_offs_required(vec!["qa-lead".into()]);
        let json = serde_json::to_string(&step).unwrap();
        let back: Step = serde_json::from_str(&json).unwrap();
        assert_eq!(step, back);
    }

    /// A slim listed step is not a Step (backlog ea80b5fd). `metadata`
    /// and `fields` both default, so without this refusal a row read off
    /// `GET /api/jobs` without `full=true` parsed as a step that
    /// recorded nothing — an answer where the read held no answer.
    #[test]
    fn a_slim_listed_step_refuses_a_typed_parse_and_names_full() {
        let step = Step::new(JobId::new(), "task", "execute", 0);
        let mut slim = serde_json::to_value(&step).unwrap();
        let o = slim.as_object_mut().unwrap();
        o.remove("metadata");
        o.remove("fields");
        o.insert(SLIM_STEP_MARKER.into(), serde_json::Value::Bool(true));
        let err = serde_json::from_value::<Step>(slim)
            .expect_err("a slim step must not parse as a Step")
            .to_string();
        assert!(
            err.contains("full=true"),
            "names the read that fixes it: {err}"
        );

        // Everything a writer sends still parses: a whole step, and the
        // bare body `POST /api/jobs/{id}/steps` takes (a title alone).
        let whole = serde_json::to_value(&step).unwrap();
        assert_eq!(serde_json::from_value::<Step>(whole).unwrap(), step);
        let bare: Step = serde_json::from_value(serde_json::json!({"title": "t"})).unwrap();
        assert_eq!(bare.metadata, serde_json::json!({}));
    }

    #[test]
    fn subject_serializes_with_tag() {
        // Subject is uniformly (kind, id). Wire shape is
        // `{"subject_kind": "<kind>", "id": "..."}` regardless of
        // whether the kind is a platform kind or tenant-defined.
        let s = Subject::new("asset", "SN-001");
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains(r#""subject_kind":"asset""#));
        assert!(json.contains(r#""id":"SN-001""#));

        let s = Subject::new("asset", "A-1");
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains(r#""subject_kind":"asset""#));
        assert!(json.contains(r#""id":"A-1""#));
    }

    #[test]
    fn job_status_kebab_case() {
        for (s, wire) in [
            (JobStatus::Draft, r#""draft""#),
            (JobStatus::Open, r#""open""#),
            (JobStatus::Closed, r#""closed""#),
            (JobStatus::Cancelled, r#""cancelled""#),
        ] {
            let json = serde_json::to_string(&s).unwrap();
            assert_eq!(json, wire);
            let back: JobStatus = serde_json::from_str(&json).unwrap();
            assert_eq!(back, s);
        }
    }

    /// `blocked` and `pending-sign-off` were retired (backlog 3c3dc8f3):
    /// no Job and no `jobs.job.*` event ever held either. A retired word
    /// must be REFUSED where it arrives — a query parameter answers 400
    /// naming the four live statuses — never read as some other status,
    /// because a filter that silently widens or narrows is a wrong
    /// answer that looks like a result.
    #[test]
    fn a_retired_job_status_is_refused_not_read_as_another() {
        for retired in [r#""blocked""#, r#""pending-sign-off""#] {
            let parsed = serde_json::from_str::<JobStatus>(retired);
            assert!(parsed.is_err(), "{retired} still parses: {parsed:?}");
        }
    }

    #[test]
    fn a_priority_serializes_as_its_number() {
        let p = Priority::Emergency;
        let json = serde_json::to_string(&p).unwrap();
        assert_eq!(json, "900");
    }

    #[test]
    fn step_status_kebab_case() {
        let s = StepStatus::Active;
        let json = serde_json::to_string(&s).unwrap();
        assert_eq!(json, r#""active""#);
    }

    #[test]
    fn job_new_defaults() {
        let job = Job::new(
            "test-kind",
            Subject::new("account", "acc-001"),
            "Test job",
            "emp-1",
            Priority::Urgent,
            NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
        );
        assert_eq!(job.status, JobStatus::Draft);
        assert_eq!(job.metadata, serde_json::json!({}));
        assert!(job.tags.is_empty());
        assert!(job.due_on.is_none());
        assert!(job.closed_on.is_none());
    }

    #[test]
    fn step_new_defaults() {
        let step = Step::new(JobId::new(), "generic", "Do the thing", 0);
        assert_eq!(step.status, StepStatus::Pending);
        assert!(step.sign_offs_required.is_empty());
        assert!(step.sign_offs.is_empty());
        assert!(step.assignee_id.is_none());
        assert!(step.blocked_by.is_empty());
        assert_eq!(step.metadata, serde_json::json!({}));
    }

    #[test]
    fn step_field_constructor_matches_legacy_serde_defaults() {
        for (name, field_type) in [
            ("scheduled_at", "date-time"),
            ("questions", "array"),
            ("région", "tenant-choice"),
        ] {
            let legacy: StepField =
                serde_json::from_value(serde_json::json!({"name":name,"field_type":field_type}))
                    .unwrap();
            let created = StepField::new(name, field_type);
            assert_eq!(created, legacy);
            assert_eq!(
                serde_json::to_value(created).unwrap(),
                serde_json::to_value(legacy).unwrap()
            );
        }
        let created = StepField::new(String::from("owned"), String::from("string"));
        assert_eq!(created.name, "owned");
        assert_eq!(created.field_type, "string");
    }

    #[test]
    fn step_field_constructor_base_keeps_explicit_protocol_constraints() {
        let declared = StepField {
            required: true,
            filled_by: FilledBy::Filer,
            item_keys: vec!["anchor".into(), "title".into()],
            covers: Some("questions".into()),
            binds: Some("exhibits".into()),
            item_value_max_bytes: Some(262_144),
            item_one_of: vec!["html".into(), "file_ref".into()],
            writer: Some("runner:ops".into()),
            ..StepField::new("resolutions", "array")
        };
        let legacy: StepField = serde_json::from_value(serde_json::json!({
            "name":"resolutions", "field_type":"array", "required":true, "filled_by":"filer",
            "item_keys":["anchor","title"], "covers":"questions", "binds":"exhibits",
            "item_value_max_bytes":262144, "item_one_of":["html","file_ref"], "writer":"runner:ops"
        }))
        .unwrap();
        assert_eq!(declared, legacy);
        assert_eq!(
            serde_json::to_value(declared).unwrap(),
            serde_json::to_value(legacy).unwrap()
        );
    }

    #[test]
    fn step_field_filled_by_defaults_to_executor_when_absent() {
        // Every StepField written before `filled_by` existed — TOML
        // seeds, JSON registry rows, STEP_CREATED payloads in the
        // audit log — reads as Executor: required-at-done, today's
        // contract, unchanged.
        let f: StepField = serde_json::from_value(serde_json::json!({
            "name": "scheduled_at",
            "field_type": "date-time",
            "required": true,
        }))
        .unwrap();
        assert_eq!(f.filled_by, FilledBy::Executor);
        assert_eq!(FilledBy::default(), FilledBy::Executor);
    }

    /// `writer` (design f623e425): absent reads as no declared writer —
    /// every field authored before it keeps its meaning and its bytes —
    /// and a declared one survives the round trip the registry row and
    /// the STEP_CREATED payload both take.
    #[test]
    fn step_field_writer_is_absent_by_default_and_round_trips() {
        let f: StepField = serde_json::from_value(serde_json::json!({
            "name": "plan",
            "field_type": "string",
        }))
        .unwrap();
        assert_eq!(f.writer, None);
        assert!(serde_json::to_value(&f).unwrap().get("writer").is_none());

        let declared = StepField {
            writer: Some("runner:ops".into()),
            ..f
        };
        let json = serde_json::to_value(&declared).unwrap();
        assert_eq!(json["writer"], serde_json::json!("runner:ops"));
        let back: StepField = serde_json::from_value(json).unwrap();
        assert_eq!(back, declared);
    }

    #[test]
    fn step_field_filled_by_round_trips_kebab_case() {
        let f = StepField {
            required: true,
            filled_by: FilledBy::Filer,
            ..StepField::new("markdown", "string")
        };
        let json = serde_json::to_value(&f).unwrap();
        assert_eq!(json["filled_by"], serde_json::json!("filer"));
        let back: StepField = serde_json::from_value(json).unwrap();
        assert_eq!(back, f);

        // And the default serializes explicitly, so a registry row
        // says what it means rather than leaning on a reader's
        // default.
        let exec = StepField {
            filled_by: FilledBy::Executor,
            item_keys: Vec::new(),
            covers: None,
            binds: None,
            item_value_max_bytes: None,
            item_one_of: Vec::new(),
            ..f
        };
        let json = serde_json::to_value(&exec).unwrap();
        assert_eq!(json["filled_by"], serde_json::json!("executor"));
    }

    /// `binds` and `item_value_max_bytes` (design 26a89f11, exhibits)
    /// default to absent — every field authored before them reads as
    /// unbound and unbounded — and round-trip when a protocol states
    /// them, so a registry row carries the contract it was authored with.
    #[test]
    fn step_field_binds_and_value_bound_default_absent_and_round_trip() {
        let bare: StepField = serde_json::from_value(serde_json::json!({
            "name": "questions",
            "field_type": "array",
        }))
        .unwrap();
        assert_eq!(bare.binds, None);
        assert_eq!(bare.item_value_max_bytes, None);
        assert!(bare.item_one_of.is_empty());
        let json = serde_json::to_value(&bare).unwrap();
        assert!(json.get("binds").is_none() && json.get("item_value_max_bytes").is_none());
        assert!(json.get("item_one_of").is_none());

        let stated: StepField = serde_json::from_value(serde_json::json!({
            "name": "exhibits",
            "field_type": "array",
            "binds": "other",
            "item_value_max_bytes": 262144,
            "item_one_of": ["html", "file_ref"],
        }))
        .unwrap();
        assert_eq!(stated.binds.as_deref(), Some("other"));
        assert_eq!(stated.item_value_max_bytes, Some(262_144));
        assert_eq!(stated.item_one_of, vec!["html", "file_ref"]);
        let back: StepField =
            serde_json::from_value(serde_json::to_value(&stated).unwrap()).unwrap();
        assert_eq!(back, stated);
    }

    fn stamped_step(meta: serde_json::Value) -> Step {
        let mut s = Step::new(JobId::new(), "sign-off", "Approve", 0)
            .with_sign_offs_required(vec!["cto".into()]);
        s.metadata = meta;
        s.sign_offs.push(SignOffStamp {
            authority_id: "emp-a".into(),
            role: "cto".into(),
            stamped_at: chrono::Utc::now(),
            shape_hash: s.shape_hash(),
            assurance: Assurance::Presence,
            presence_nonce: Some("n1".into()),
            voided_at: None,
            voided_by_event: None,
        });
        s
    }

    // ---- a stamped presence step completes on its stamps (1ce67f7e) ----

    fn at(now: chrono::DateTime<chrono::Utc>, minutes_ago: i64) -> chrono::DateTime<chrono::Utc> {
        now - chrono::Duration::minutes(minutes_ago)
    }

    fn why(s: &Step, now: chrono::DateTime<chrono::Utc>) -> Vec<(String, StampOwedWhy)> {
        match s.stamped_presence(now) {
            StampedPresence::Owed(owed) => owed.into_iter().map(|o| (o.role, o.why)).collect(),
            other => panic!("expected Owed, got {other:?}"),
        }
    }

    #[test]
    fn a_step_with_no_roles_is_never_carried_by_stamps() {
        let now = chrono::Utc::now();
        let mut s = stamped_step(serde_json::json!({"plan": "x"}));
        s.sign_offs_required.clear();
        assert_eq!(
            s.stamped_presence(now),
            StampedPresence::NoRoles,
            "no role asked for the stamp it holds, so it stands for nothing"
        );
    }

    #[test]
    fn every_required_role_must_hold_a_live_passkey_stamp() {
        let now = chrono::Utc::now();
        let s = stamped_step(serde_json::json!({"plan": "x"}));
        match s.stamped_presence(now) {
            StampedPresence::Carried(stamps) => {
                assert_eq!(stamps.len(), 1);
                assert_eq!(stamps[0].role, "cto");
            }
            other => panic!("expected Carried, got {other:?}"),
        }

        // A second required role nobody signed.
        let mut two = s.clone();
        two.sign_offs_required.push("cfo".into());
        assert_eq!(
            why(&two, now),
            vec![("cfo".to_string(), StampOwedWhy::NoLiveStamp)]
        );

        // The content moved: the stamp signs another shape.
        let mut moved = s.clone();
        moved.metadata = serde_json::json!({"plan": "y"});
        assert_eq!(
            why(&moved, now),
            vec![("cto".to_string(), StampOwedWhy::NoLiveStamp)]
        );

        // Voided, on this very shape.
        let mut voided = s.clone();
        voided.sign_offs[0].voided_at = Some(now);
        assert_eq!(
            why(&voided, now),
            vec![("cto".to_string(), StampOwedWhy::NoLiveStamp)]
        );

        // Live, and written on a session.
        let mut weak = s.clone();
        weak.sign_offs[0].assurance = Assurance::Session;
        assert_eq!(
            why(&weak, now),
            vec![("cto".to_string(), StampOwedWhy::BelowPresence)]
        );

        // A stamp of a role the step does not require carries nothing.
        let mut other = s.clone();
        other.sign_offs[0].role = "cfo".into();
        assert_eq!(
            why(&other, now),
            vec![("cto".to_string(), StampOwedWhy::NoLiveStamp)]
        );
    }

    #[test]
    fn a_stamp_carries_for_the_declared_hours_and_not_a_minute_more() {
        let now = chrono::Utc::now();
        let bound = PRESENCE_STAMP_COMPLETES_FOR_HOURS * 60;
        let aged = |minutes: i64| {
            let mut s = stamped_step(serde_json::json!({"plan": "x"}));
            s.sign_offs[0].stamped_at = at(now, minutes);
            s
        };
        assert!(matches!(
            aged(bound).stamped_presence(now),
            StampedPresence::Carried(_)
        ));
        assert_eq!(
            why(&aged(bound + 1), now),
            vec![("cto".to_string(), StampOwedWhy::TooOld)]
        );
        // The unit: 71 and 73 HOURS sit either side of it.
        assert!(matches!(
            aged(71 * 60).stamped_presence(now),
            StampedPresence::Carried(_)
        ));
        assert_eq!(why(&aged(73 * 60), now)[0].1, StampOwedWhy::TooOld);
        // Dated after the clock, past the tolerance and inside it.
        assert_eq!(
            why(&aged(-(STAMP_CLOCK_TOLERANCE_MINUTES + 1)), now)[0].1,
            StampOwedWhy::DatedAhead
        );
        assert!(matches!(
            aged(-STAMP_CLOCK_TOLERANCE_MINUTES).stamped_presence(now),
            StampedPresence::Carried(_)
        ));
    }

    #[test]
    fn a_renewed_signature_carries_the_role_beside_the_aged_one() {
        let now = chrono::Utc::now();
        let mut s = stamped_step(serde_json::json!({"plan": "x"}));
        s.sign_offs[0].stamped_at = at(now, 80 * 60);
        let mut fresh = s.sign_offs[0].clone();
        fresh.stamped_at = at(now, 5);
        fresh.presence_nonce = Some("n2".into());
        s.sign_offs.push(fresh);
        match s.stamped_presence(now) {
            StampedPresence::Carried(stamps) => {
                assert_eq!(stamps[0].presence_nonce.as_deref(), Some("n2"));
            }
            other => panic!("expected Carried, got {other:?}"),
        }
        // A fresh stamp that is DEAD does not rescue the aged one.
        s.sign_offs[1].voided_at = Some(now);
        assert_eq!(why(&s, now)[0].1, StampOwedWhy::TooOld);
        // Nor does a fresh one a session wrote.
        s.sign_offs[1].voided_at = None;
        s.sign_offs[1].assurance = Assurance::Session;
        assert_eq!(why(&s, now)[0].1, StampOwedWhy::TooOld);
    }

    #[test]
    fn the_refusal_sentence_names_the_role_the_signer_and_the_instant() {
        let now = chrono::Utc::now();
        let mut s = stamped_step(serde_json::json!({"plan": "x"}));
        s.sign_offs[0].stamped_at = at(now, 80 * 60);
        let StampedPresence::Owed(owed) = s.stamped_presence(now) else {
            panic!("expected Owed");
        };
        let said = owed[0].sentence();
        assert!(said.contains("role cto"), "{said}");
        assert!(said.contains("emp-a"), "{said}");
        assert!(
            said.contains(&s.sign_offs[0].stamped_at.to_rfc3339()),
            "{said}"
        );
        assert!(said.contains("72 hours"), "{said}");
    }

    /// A-B-A (backlog c085256d, design 87329a13): the stamp dies when X
    /// leaves the step and stays dead when X comes back — the shape
    /// compare alone said it counted again.
    #[test]
    fn a_stamp_voided_by_a_shape_change_stays_dead_when_the_shape_returns() {
        let x = serde_json::json!({"decision": "approved"});
        let mut s = stamped_step(x.clone());
        assert!(s.sign_offs_satisfied());
        let before = s.shape_hash();
        s.metadata = serde_json::json!({"decision": "changes-requested"});
        let event = uuid::Uuid::new_v4();
        let at = chrono::Utc::now();
        let voided = s.void_stamps_if_moved(&before, at, event);
        assert_eq!(voided.len(), 1);
        assert_eq!(voided[0].voided_by_event, Some(event));
        assert_eq!(s.sign_offs[0].voided_at, Some(at));
        s.metadata = x;
        assert_eq!(s.shape_hash(), before, "back on the signed shape");
        assert!(!s.sign_offs_satisfied(), "a dead stamp does not count");
        assert_eq!(s.roles_without_a_live_stamp(), vec!["cto"]);
        assert_eq!(s.live_stamps().count(), 0);
    }

    /// An unmoved shape voids nothing, and a second move re-voids nothing
    /// already dead — the first void is the one on record.
    #[test]
    fn only_a_moved_shape_voids_and_a_void_is_written_once() {
        let mut s = stamped_step(serde_json::json!({"k": 1}));
        let same = s.shape_hash();
        assert!(
            s.void_stamps_if_moved(&same, chrono::Utc::now(), uuid::Uuid::new_v4())
                .is_empty()
        );
        let first = uuid::Uuid::new_v4();
        s.metadata = serde_json::json!({"k": 2});
        assert_eq!(
            s.void_stamps_if_moved(&same, chrono::Utc::now(), first)
                .len(),
            1
        );
        let moved = s.shape_hash();
        s.metadata = serde_json::json!({"k": 3});
        assert!(
            s.void_stamps_if_moved(&moved, chrono::Utc::now(), uuid::Uuid::new_v4())
                .is_empty(),
            "nothing left alive to void"
        );
        assert_eq!(s.sign_offs[0].voided_by_event, Some(first));
    }

    /// A stamp written before the rule, stale but never voided (its shape
    /// is neither the old nor the new one), dies at the next move too —
    /// otherwise an edit back to ITS shape would revive it.
    #[test]
    fn a_stale_stamp_from_before_the_rule_dies_at_the_next_move() {
        let mut s = stamped_step(serde_json::json!({"k": 1}));
        s.metadata = serde_json::json!({"k": 2});
        let before = s.shape_hash();
        s.metadata = serde_json::json!({"k": 3});
        let voided = s.void_stamps_if_moved(&before, chrono::Utc::now(), uuid::Uuid::new_v4());
        assert_eq!(voided.len(), 1, "{voided:?}");
        s.metadata = serde_json::json!({"k": 1});
        assert!(!s.sign_offs_satisfied());
    }

    /// Voids carry by identity and only ever land: a copy of the stamps
    /// that predates the void cannot lift it, and an unrelated stamp is
    /// untouched.
    #[test]
    fn apply_voids_lands_a_void_and_never_lifts_one() {
        let mut row = stamped_step(serde_json::json!({"k": 1}));
        let mut other = row.sign_offs[0].clone();
        other.authority_id = "emp-b".into();
        row.sign_offs.push(other);
        let stale_copy = row.sign_offs.clone();

        let mut dead = row.sign_offs[0].clone();
        dead.voided_at = Some(chrono::Utc::now());
        dead.voided_by_event = Some(uuid::Uuid::new_v4());
        row.apply_voids(std::slice::from_ref(&dead));
        assert_eq!(row.sign_offs[0].voided_at, dead.voided_at);
        assert!(
            row.sign_offs[1].voided_at.is_none(),
            "another signer's stamp"
        );

        row.apply_voids(&stale_copy);
        assert_eq!(
            row.sign_offs[0].voided_at, dead.voided_at,
            "a live copy lifts nothing"
        );
    }

    /// A stamp written before the fields existed reads as live.
    #[test]
    fn a_stamp_without_void_fields_reads_as_live_and_serializes_without_them() {
        let st: SignOffStamp = serde_json::from_value(serde_json::json!({
            "authority_id": "emp-a", "role": "cto",
            "stamped_at": "2026-09-25T07:00:00Z", "shape_hash": "h"
        }))
        .unwrap();
        assert!(st.voided_at.is_none() && st.voided_by_event.is_none());
        let back = serde_json::to_value(&st).unwrap();
        assert!(back.get("voided_at").is_none() && back.get("voided_by_event").is_none());
    }

    #[test]
    fn shape_hash_is_key_order_independent() {
        let a = serde_json::json!({"qty": 5, "sku": "X"});
        let b = serde_json::json!({"sku": "X", "qty": 5});
        assert_eq!(step_shape_hash("t", &a), step_shape_hash("t", &b));
    }

    #[test]
    fn shape_hash_changes_with_content() {
        let a = serde_json::json!({"qty": 5});
        let b = serde_json::json!({"qty": 6});
        assert_ne!(step_shape_hash("t", &a), step_shape_hash("t", &b));
        assert_ne!(step_shape_hash("t", &a), step_shape_hash("u", &a));
    }

    /// A KEY IS ENCODED, SO NO TWO SHAPES SHARE A CANONICAL FORM
    /// (security review of fd7090cc, 2026-09-24). Keys were written raw,
    /// `key:value,`, so a key carrying `:` and `,` could spell a
    /// neighbour: `{"zz":1,"zzz":2}` and `{"zz:1,zzz":2}` both became
    /// `{zz:1,zzz:2,}`, and a sign-off stamp over one shape verified on
    /// the other. infra/ops/ops-runner.sh recomputes this hash in jq and
    /// is pinned equal to it by ops_runner_approval_sh.rs.
    #[test]
    fn shape_hash_keys_cannot_collide_with_a_neighbouring_key() {
        let a = serde_json::json!({"zz": 1, "zzz": 2});
        let b = serde_json::json!({"zz:1,zzz": 2});
        assert_ne!(step_shape_hash("t", &a), step_shape_hash("t", &b));
    }

    #[test]
    fn cross_job_blocked_by() {
        let job_a = JobId::new();
        let job_b = JobId::new();
        let step_a = Step::new(job_a, "generic", "Step A", 0);
        let step_b = Step::new(job_b, "generic", "Step B", 0).with_blocked_by(vec![step_a.id]);
        assert_eq!(step_b.blocked_by.len(), 1);
        assert_eq!(step_b.blocked_by[0], step_a.id);
    }
}
