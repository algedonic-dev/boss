//! The record a hand-release leaves on a step, and the one question the
//! dispatcher asks of it: who was the step taken FROM?
//!
//! WHY (backlog ff0f0ff5, found by review 7adb1d44 of car b2a077eb). The
//! capability pick chooses among the agents serving a step's
//! `(role, model)` by the configured strategy over the step id; live is
//! `Spread`, `stable_hash(step_id) % n`. `boss step release` leaves the
//! step `ready` and unassigned, the dispatcher re-nominates any such
//! step, and the hash names the same agent every time — so a step its
//! holder handed back to the pool went straight back to that holder,
//! and handing it to the other agent needed `boss step nominate`, which
//! loses the race to the re-nomination when it runs after the release.
//!
//! THE RULE RIDES THE STEP, NOT AN AGENT'S MEMORY. The release already
//! writes one evidence object under [`KEY`] (`why`, `by`, `at`,
//! `from_run`); it now also writes [`FROM`], the holder the step was
//! taken from, and the dispatcher reads it through [`released_from`] to
//! leave that agent out of the pick while another agent serves the same
//! pair. One spelling here; two writers — `boss step release` and a
//! page's Release (`apps/web/src/steps/holder.ts`, pinned equal to
//! [`KEY`] and [`FROM`] by holder.test.ts) — and one reader (§9a).
//!
//! `from`, NOT `by`. `by` is whoever ran the verb, and a coordinator
//! releasing another agent's step is the ordinary case of that: the
//! agent the step must not bounce back to is the one that HELD it.

use boss_core::job::{Step, StepStatus};
use serde_json::Value;

/// Where a hand-release's evidence lands on the freed step —
/// deliberately not the clock rule's `reclaimed`, so a reader can tell
/// which one freed the step.
pub const KEY: &str = "released";

/// The field of the [`KEY`] object naming the actor the step was held
/// by when it was released.
pub const FROM: &str = "from";

/// The field of the [`KEY`] object naming the LAST agent run the step
/// was taken from ([`last_run`]): the run it named at this release, else
/// the one the release before kept. A restarted run reads it to know
/// which run it follows (`crate::gate_handoff::restarted_from`, backlog
/// a99dd722), and a car's review step its reviewer of record
/// (`crate::car_release::reviewer_of_record`).
pub const FROM_RUN: &str = "from_run";

/// PURE: the last agent run a step stood on, read off its metadata — the
/// run it names now (`crate::agent_runs::EDGE_KEY`), else the one its
/// release record kept ([`FROM_RUN`]); `None` when no run was ever
/// released from it.
///
/// WHAT A RELEASE WRITES IS WHAT THIS READS (backlog 6d28de49), so no
/// release changes the answer. [`KEY`] is one record each release
/// replaces whole, and a nomination handed back unclaimed names no run of
/// its own: written `null`, it erased the run before it. On 2026-12-11
/// that happened to car 360f2842. Its CHANGES verdict still stood at an
/// unchanged head, `reviewer_of_record` answered nobody, and the review
/// was alarmed as unanswered while the list of cars owed a repair left it
/// out. Two writers, `boss step release` (with every verb that shares its
/// patch) and a page's Release (`apps/web/src/steps/holder.ts`).
///
/// The run alone decides nothing: its verdict names the head it read,
/// and every reader compares that with the head the car stands at.
pub fn last_run(metadata: &Value) -> Option<&str> {
    fn named(run: Option<&Value>) -> Option<&str> {
        run?.as_str().map(str::trim).filter(|run| !run.is_empty())
    }
    named(metadata.get(crate::agent_runs::EDGE_KEY))
        .or_else(|| named(metadata.get(KEY)?.get(FROM_RUN)))
}

/// The field of the [`KEY`] object a station pull's own hand-back sets,
/// `true`, when `boss dispatch` claimed the step through the pull and a
/// door judged after that claim refused it ON A FACT ABOUT THE STEP OR
/// ITS PACKET (backlog 68d70af5) — the edit level, a decided review, a
/// car that carries it. Those doors read what the station selector
/// cannot, so the selector offered the same head again and every next
/// pull was a claim, a refusal and a release of one step: a seat pulled
/// nothing at all. A verdict on the caller (urgent-first) or a failed
/// read sets nothing, since the next seat may run the step (review
/// 487bd417 B1).
pub const PULL_REFUSED: &str = "pull_refused";

/// How long a step a pull refused sits out of every station pull, from
/// the release's own `at`. A window, not "until something changes",
/// because nothing the selector reads changes when the cause is fixed —
/// an edit level, a review verdict, the caller's urgent work — and a
/// step passed over for good would starve in silence. Six hours turns a
/// refusal on every pull into at most four a day.
pub const PASS_OVER_HOURS: i64 = 6;

/// PURE: until when station pulls pass this READY step over, or `None`
/// when they take it as any other (backlog 68d70af5). One predicate for
/// both selectors and their commit-time revalidation (§9a).
///
/// Passed over only when the step's last release was a pull's refused
/// hand-back ([`PULL_REFUSED`]), dated `at` no later than `now`, and
/// `now` is inside the window. A NOMINATION RE-ADMITS IT: a step with an
/// assignee was handed to someone after the release, which is a fresh
/// fact the refusal did not judge. So does any later release, which
/// writes [`KEY`] afresh, and ANY CLAIM — a named `boss dispatch`, a
/// later pull — which takes the marker off in its own write
/// ([`without_pull_refusal`]), so a step a writer other than a release
/// returns to READY (`returned_refused`, `reclaimed`) competes at once
/// (review 487bd417 B2). An unreadable or future `at` passes nothing
/// over: the record narrows the pull only when it can say for how long.
/// `at` is the hand-back's host clock and `now` the server's, so under
/// a host clock ahead of the server the window starts and ends late by
/// that skew (review 487bd417 N3; seconds on the NTP-synced estate).
pub fn passed_over_until(
    assignee: Option<&str>,
    metadata: &Value,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<chrono::DateTime<chrono::Utc>> {
    if assignee.is_some_and(|holder| !holder.trim().is_empty()) {
        return None;
    }
    let released = metadata.get(KEY)?;
    if released.get(PULL_REFUSED).and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let at = released
        .get("at")
        .and_then(Value::as_str)
        .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())?
        .with_timezone(&chrono::Utc);
    let until = at + chrono::TimeDelta::hours(PASS_OVER_HOURS);
    (at <= now && now < until).then_some(until)
}

/// PURE: `metadata` as a claim leaves it — the release's record kept,
/// its [`PULL_REFUSED`] marker gone (review 487bd417 B2). A claim is the
/// fresh fact the pull's refusal did not judge; the marker outliving it
/// hid a step returned to READY by any writer but a release. Both
/// adapters' claim writes and the route's event take it off, as they do
/// `held_for_resources` (`crate::held_for_resources::without`).
pub fn without_pull_refusal(metadata: &Value) -> Value {
    let mut metadata = metadata.clone();
    if let Some(released) = metadata.get_mut(KEY).and_then(Value::as_object_mut) {
        released.remove(PULL_REFUSED);
    }
    metadata
}

/// The jobs API's conditional matchmaking refusal, shared with the
/// dispatcher so a settled nomination cannot become a retry loop.
pub const AUTOMATIC_ASSIGNMENT_SUPERSEDED: &str = "automatic_assignment_superseded";

/// The actor a released step was taken from, read off the step's
/// metadata: `released.from`, trimmed, or `None` when the step was
/// never hand-released or the release predates the field.
pub fn released_from(metadata: &Value) -> Option<&str> {
    metadata
        .get(KEY)?
        .get(FROM)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// WHETHER `run` IS A NEWER RUN HOLDING A STEP ITS ENDED RUN LEFT
/// (backlog dd49f300; item 740b25b2, review f0961f0e F1). A re-dispatch
/// files its run before it writes the step's edge, so for a moment the
/// edge still names `ended` while an open run of `run_kind` names the
/// same `packet` and step — and that run is working it. `slug` is the
/// step's own; `None` matches a run naming any step of the packet.
///
/// ONE READING, TWO READERS (CLAUDE.md §9a). The run-close release keeps
/// such a claim (guard 5 of `jobs.reclaim_abandoned_step`) and
/// `GET /api/claims` names the run as what holds it (`replaced-by-run`);
/// when they read it differently, the read calls a kept claim a leftover,
/// which is what review f0961f0e reproduced. `run` is a packet as the
/// jobs API answers it: `id`, `kind`, `status`, `metadata`.
pub fn replaces_run(
    run: &Value,
    run_kind: &str,
    ended: &str,
    packet: &str,
    slug: Option<&str>,
) -> bool {
    let text = |pointer: &str| run.pointer(pointer).and_then(Value::as_str);
    text("/kind") == Some(run_kind)
        && text("/status") == Some("open")
        && text("/metadata/packet") == Some(packet)
        && slug.is_none_or(|s| text("/metadata/step") == Some(s))
        && text("/id").is_some_and(|id| id != ended)
}

/// The closed-run release's record (`jobs.reclaim_abandoned_step`,
/// `ended = "closed"`).
pub const RELEASED_ON_RUN_CLOSE: &str = "released_on_run_close";

/// The dead-run reclaim's record, when its rule names no other key.
pub const RECLAIMED: &str = "reclaimed";

/// The refused-run return's record: the key the rule
/// `a-refused-run-returns-its-step-to-its-station` names.
pub const RETURNED_REFUSED: &str = "returned_refused";

/// The urgent watch's record of a claim nothing executed
/// (`jobs.urgent_item_watch`).
pub const RELEASED_UNRUN: &str = "released_unrun";

/// The record of a hold its step's executor declaration refuses
/// (`jobs.release_executor_refused`).
pub const EXECUTOR_REFUSED: &str = "executor_refused";

/// EVERY RECORD THAT CAN SAY A CLAIM ENDED, beside the hand release
/// ([`KEY`]): where each writer that takes a step from `active` back to
/// `ready` says so on the step. One list for both readers (backlog
/// 6b33e3d6): the jobs API read only [`KEY`] and the CHANGES return only
/// the reclaim rules' four, so a build the urgent watch had freed kept
/// its used nomination, and the builder of its returned car was not
/// nominated (0cb49cfc, 106a015f, 8493ca22 and db3f4df8 on 2026-12-14).
/// Held to the writers by
/// `every_door_that_hands_a_step_back_says_so_where_the_reader_looks`
/// (boss-testing) and, for the keys that are rule data,
/// `every_record_a_reclaim_rule_writes_can_spend_a_nomination`.
pub const CLAIM_ENDED_RECORDS: [&str; 7] = [
    RELEASED_ON_RUN_CLOSE,
    RECLAIMED,
    RETURNED_REFUSED,
    RELEASED_UNRUN,
    EXECUTOR_REFUSED,
    crate::station_queue::RETURNED_FOR_RED,
    crate::station_queue::RETURNED_FOR_CHANGES,
];

/// The longest return a writer may send: a run's bounded account
/// (2000 characters of report beside its few facts) with room to spare.
const MAX_RETURN_BYTES: usize = 32 * 1024;

/// The claim an ended run left, and what its step says once it is given
/// back: the body of `POST /api/jobs/{id}/steps/{step_id}/return-claim`
/// (backlog ea0b576b; design a0951d90 Q2, Q3).
///
/// ONE COMMIT. The edge comes off, the record of why goes on, the step
/// goes `ready` and what the claim held is freed in one row write. It was
/// two, the metadata merge and then the status PUT, and a writer stopped
/// between them left a step active, held, and naming no run. Every rule
/// that returns a step finds it by that name, so nothing offered it again.
///
/// FENCED on the run the step names and the acquisition it holds
/// ([`crate::flow_resources::EXIT_CLAIM_KEY`]). The writer decides that
/// the run has ended; this decides only whether the step is still the
/// claim that writer read. A declared wait is untouched: it keeps its
/// reason, and the next offer judges it afresh (design a0951d90 Q2).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimReturn {
    /// The run the step names as its executor.
    pub run: String,
    /// Where the record goes, one of [`CLAIM_ENDED_RECORDS`].
    pub record_key: String,
    /// Why the claim ended. Its [`FROM_RUN`] is `run`.
    pub record: Value,
    /// The nominee it goes back to; nobody when absent.
    #[serde(default)]
    pub assignee_id: Option<String>,
    /// The acquisition the step held when the writer read it, if any.
    #[serde(default)]
    pub resource_claim_id: Option<String>,
}

/// What the step as read says to a [`ClaimReturn`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReturnJudged<'a> {
    /// It is still the claim the return names.
    Held,
    /// This run's claim was given back before; the record that says so.
    AlreadyReturned(&'a Value),
    /// It is another claim, or none, and nothing here ended this one.
    Moved,
}

impl ClaimReturn {
    /// Whether it says why under a key every reader of an ended claim looks
    /// at, of the run it names, at a size a step can carry.
    pub fn valid(&self) -> bool {
        CLAIM_ENDED_RECORDS.contains(&self.record_key.as_str())
            && self.record.get(FROM_RUN).and_then(Value::as_str) == Some(&self.run)
            && self.record.to_string().len() <= MAX_RETURN_BYTES
    }

    /// Judge the step as the write's own read of it stands: whether it is
    /// `active`, and its metadata.
    pub fn judge<'a>(&self, active: bool, metadata: &'a Value) -> ReturnJudged<'a> {
        let named = metadata.get(crate::agent_runs::EDGE_KEY);
        if named.and_then(Value::as_str) == Some(&self.run) {
            return if active {
                ReturnJudged::Held
            } else {
                ReturnJudged::Moved
            };
        }
        metadata
            .get(&self.record_key)
            .filter(|record| record.get(FROM_RUN).and_then(Value::as_str) == Some(&self.run))
            .map_or(ReturnJudged::Moved, ReturnJudged::AlreadyReturned)
    }

    /// The step-metadata keys the return writes; `null` takes one off.
    pub fn metadata(&self) -> serde_json::Map<String, Value> {
        serde_json::Map::from_iter([
            (crate::agent_runs::EDGE_KEY.to_string(), Value::Null),
            (self.record_key.clone(), self.record.clone()),
        ])
    }
}

/// Where a review's return says why (`jobs.return_stranded_review`).
pub const RETURNED_TO_STATION: &str = "returned_to_station";

/// The lapse every such return records beside it (design efb0e44d D3).
pub const LAPSED: &str = "lapsed";

/// A review going back to its station, `ready` and nobody's: the other
/// body `return-claim` takes (review a966ff88 F1 of car bed7275c).
///
/// NOT A [`ClaimReturn`], WHICH TAKES THE RUN EDGE OFF. On a held car's
/// review that edge names the reviewer whose verdict the release door
/// reads, so this one keeps it. It takes the nomination off instead: the
/// step is offered to every eligible seat, and a claim's end needs no
/// record of its own once no nomination stands behind it.
///
/// ONE COMMIT, over the step the writer judged. It was a judged merge and
/// then a status PUT judged on nothing, so a step another seat took or a
/// hand named between them lost its new holder.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewReturn {
    /// The step as the writer read it, every fact stated.
    pub judged: ReviewJudged,
    /// The record under [`RETURNED_TO_STATION`].
    pub returned_to_station: Value,
    /// The record under [`LAPSED`].
    pub lapsed: Value,
}

/// EVERY FACT OF THE STEP A REVIEW'S RETURN IS JUDGED ON, as one read of it
/// gave them: the one list, which the writer sends
/// (`jobs.return_stranded_review`) and the door reads again off the row its
/// write is fenced to (review a3ecf73f F2 of car bed7275c). The writer used
/// to send whichever keys it chose beside the body, and the door compared
/// those, so a fact left out was never found to have moved.
///
/// So each is a named field, none has a default, and no other is taken. One
/// the step did not carry is sent as `null`; one left out is refused by its
/// name before the step is read. A fact the return comes to rest on is
/// added here, and both sides then carry it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewJudged {
    /// `active`, a claim, or `ready`, a nomination nobody took.
    pub status: StepStatus,
    /// Who held it or was named to it, as stored.
    pub holder: String,
    /// The nomination, and when it was made.
    pub nomination_requested: Value,
    /// The run whose close and verdict were read.
    pub agent_run: Value,
    /// The mark a verdict published on that run since leaves on the step,
    /// the run's own id unchanged ([`crate::detached_verdict::MARK`]).
    pub verdict_marked: Value,
    /// The head it is held at, which a repair's green moves.
    pub hold_sha: Value,
    /// Whether it is held at all: a release lifts it.
    pub hold: Value,
    /// Whom its release is reserved to, whom no fresh review answers
    /// ([`crate::car_release::review_reserved`]).
    pub releaser: Value,
    pub operator_stop: Value,
    /// The last return's note. It alone tells a claim from the same
    /// holder's next one after a bare assignment, which keeps the run edge
    /// and records no nomination.
    pub returned_to_station: Value,
    /// The acquisition it held of a pool ([`crate::flow_resources`]), which
    /// the return frees.
    pub resource_claim_id: Value,
}

impl ReviewJudged {
    /// The facts of a step in `status`, held by `holder`, carrying
    /// `metadata`. A key stored as `null` reads as one it does not carry.
    pub fn read(status: StepStatus, holder: Option<&str>, metadata: &Value) -> Self {
        let fact = |key: &str| metadata.get(key).cloned().unwrap_or(Value::Null);
        Self {
            status,
            holder: holder.unwrap_or_default().to_string(),
            nomination_requested: fact(crate::human_only::NOMINATION_KEY),
            agent_run: fact(crate::agent_runs::EDGE_KEY),
            verdict_marked: fact(crate::detached_verdict::MARK),
            hold_sha: fact(crate::car::HOLD_SHA),
            hold: fact("hold"),
            releaser: fact(crate::car::RELEASER),
            operator_stop: fact(crate::car::OPERATOR_STOP),
            returned_to_station: fact(RETURNED_TO_STATION),
            resource_claim_id: crate::flow_resources::held_claim_id(metadata).into(),
        }
    }

    /// The facts `step` no longer reads as judged, by name.
    fn moved_on(&self, step: &Step) -> Vec<String> {
        let now = Self::read(step.status, step.assignee_id.as_deref(), &step.metadata);
        let (judged, now) = (serde_json::json!(self), serde_json::json!(now));
        judged
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(fact, read)| now.get(*fact) != Some(*read))
            .map(|(fact, _)| fact.clone())
            .collect()
    }
}

/// The body of `return-claim`. An API that knows only the first refuses
/// the second whole (422), so nothing of it lands there.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(untagged)]
pub enum StepReturn {
    Claim(ClaimReturn),
    Review(Box<ReviewReturn>),
}

/// Read as a [`ClaimReturn`] when it names any field of one, else as a
/// [`ReviewReturn`], so a refusal names the field that is missing or
/// wrong. Untagged, serde answers only that no variant matched.
impl<'de> serde::Deserialize<'de> for StepReturn {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        fn read<T: serde::de::DeserializeOwned, E: serde::de::Error>(raw: &str) -> Result<T, E> {
            serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(raw))
                .map_err(E::custom)
        }
        let raw = Box::<serde_json::value::RawValue>::deserialize(deserializer)?;
        let fields: serde_json::Map<String, Value> = read(raw.get())?;
        if ["run", "record_key", "record"]
            .iter()
            .any(|field| fields.contains_key(*field))
        {
            read(raw.get()).map(Self::Claim)
        } else {
            read(raw.get()).map(Self::Review)
        }
    }
}

impl StepReturn {
    /// Why the body is no return at all, or `None`.
    pub fn refusal(&self) -> Option<&'static str> {
        match self {
            Self::Claim(claim) => (!claim.valid()).then_some("invalid claim return"),
            Self::Review(review) => {
                let records = [&review.returned_to_station, &review.lapsed];
                if !matches!(review.judged.status, StepStatus::Active | StepStatus::Ready) {
                    Some("a review goes back from `judged.status` active or ready")
                } else if review.judged.holder.trim().is_empty() {
                    Some("`judged.holder` names nobody, so there is nothing to return")
                } else if !records.iter().all(|record| record.is_object()) {
                    Some("`returned_to_station` and `lapsed` are each a record")
                } else if records.iter().map(|r| r.to_string().len()).sum::<usize>()
                    > MAX_RETURN_BYTES
                {
                    Some("`returned_to_station` and `lapsed` are larger than a step may carry")
                } else {
                    None
                }
            }
        }
    }

    /// Whether it may be asked of `step` at all: a review's return, only of
    /// a car's review step, the one the claim door keeps the car's latest
    /// editor off ([`crate::eligibility::is_car_review`]).
    pub fn may_be_asked_of(&self, workflow: Option<&str>, step: &Step) -> bool {
        match self {
            Self::Claim(_) => true,
            Self::Review(_) => {
                workflow.is_some_and(|kind| crate::eligibility::is_car_review(kind, step))
            }
        }
    }

    /// Judge the step as the write's own read of it stands.
    pub fn judge<'a>(&self, step: &'a Step) -> ReturnJudged<'a> {
        match self {
            Self::Claim(claim) => claim.judge(step.status == StepStatus::Active, &step.metadata),
            Self::Review(review) if review.judged.moved_on(step).is_empty() => ReturnJudged::Held,
            Self::Review(_) => ReturnJudged::Moved,
        }
    }

    /// The step-metadata keys the return writes; `null` takes one off.
    pub fn metadata(&self) -> serde_json::Map<String, Value> {
        match self {
            Self::Claim(claim) => claim.metadata(),
            Self::Review(review) => serde_json::Map::from_iter([
                (
                    RETURNED_TO_STATION.to_string(),
                    review.returned_to_station.clone(),
                ),
                (LAPSED.to_string(), review.lapsed.clone()),
                (crate::human_only::NOMINATION_KEY.to_string(), Value::Null),
            ]),
        }
    }

    /// The nominee the step goes back to; a review goes to nobody.
    pub fn assignee_id(&self) -> Option<&str> {
        match self {
            Self::Claim(claim) => claim.assignee_id.as_deref(),
            Self::Review(_) => None,
        }
    }

    /// The acquisition it frees.
    pub fn resource_claim_id(&self) -> Option<&str> {
        match self {
            Self::Claim(claim) => claim.resource_claim_id.as_deref(),
            Self::Review(review) => review.judged.resource_claim_id.as_str(),
        }
    }

    /// What `step` is not, when [`ReturnJudged::Moved`].
    pub fn moved(&self, step: &Step) -> String {
        match self {
            Self::Claim(claim) => {
                format!("the step is not the claim run {} held", claim.run)
            }
            Self::Review(review) => format!(
                "the step no longer reads as this return judged it: {}",
                review.judged.moved_on(step).join(", ")
            ),
        }
    }
}

/// On a record that released no claim, when the claim named by the record
/// it replaced under the same key ended (the dock red's note).
pub const CLAIM_ENDED_AT: &str = "claim_ended_at";

/// On a closed-run release, the nominee the step was handed back to.
pub const RETURNED_TO: &str = "returned_to";

/// PURE: when the claim `record`, one of [`CLAIM_ENDED_RECORDS`], speaks
/// of ended, or `None` when it shows none did (backlog 36ff8331). A
/// record counts only when it names the claim it released:
///
/// - the reclaim handler's, by its run (`from_run`);
/// - the urgent watch's, by its holder (`from_assignee`), because a claim
///   that never had a run names none;
/// - the CHANGES and dock red notes, by the holder they took the build
///   from (`released`), `null` when the build was already waiting; what
///   the dock red's note carries of the record it replaced is then the
///   answer ([`CLAIM_ENDED_AT`]);
/// - the executor refusal's, by what the step was (`status_was`): it also
///   takes back a hold nobody had claimed, whose `from_run` is then a
///   stale edge.
pub fn claim_ended_at(record: &Value) -> Option<&str> {
    let named = |key: &str| {
        record
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
    };
    let ended_one = match named("status_was") {
        Some(was) => was == "active",
        None => [FROM_RUN, "from_assignee", "released"]
            .iter()
            .any(|claim| named(claim).is_some()),
    };
    named(if ended_one { "at" } else { CLAIM_ENDED_AT })
}

/// The actor a step's nomination — the record `boss step nominate`
/// leaves beside the assignee it PUTs, under `nomination_key` — still
/// names, or `None` when there is none, it names nobody, or it is USED:
/// a hand release ([`KEY`]) or the end of a claim
/// ([`CLAIM_ENDED_RECORDS`], read by [`claim_ended_at`]) came after it.
///
/// THE KEY IS THE CALLER'S SPELLING, NOT A CONSTANT HERE (review
/// b729d875 of car a1707620, B2), so this reading follows whichever home
/// the API's own constant has (`human_only::NOMINATION_KEY`).
///
/// ONE READING, THREE READERS (CLAUDE.md §9a; items 740b25b2, 6b33e3d6).
/// The jobs API refuses an automatic assignment to anyone but this actor
/// (`http/steps.rs`, [`AUTOMATIC_ASSIGNMENT_SUPERSEDED`]), the
/// dispatcher's run-close release hands a step back to it, and the
/// CHANGES return leaves it on the build instead of nominating the car's
/// builder. Read differently, a step is left to nobody while one of them
/// keeps everyone else off it: 00fa31bf and dbcc0fed on 2026-12-03, and
/// 37 waiting builds on 2026-12-14.
///
/// TWO NOMINATIONS A CLAIM'S END DOES NOT USE, so neither is lost:
///
/// - one the release itself honoured: it handed the step back to the
///   nominee and says so ([`RETURNED_TO`]), so the next slice goes back
///   to it too (74515a2c, 2026-12-14);
/// - one that ASKS A PERSON for their act (`human_only::asks_a_person`):
///   an agent's run that claimed the step and closed did not answer it
///   (c8dd1293, 2026-12-14: the owner's key, asked 12-13, an agent's
///   claim ended 12-14). A hand release still ends it.
///
/// An undated nomination or record cannot be ordered, so the nomination
/// stands: dropping an intent is the act that needs a record. The actor
/// is returned as recorded, untrimmed, because the API compares it to the
/// assignee exactly.
pub fn standing_nomination<'a>(metadata: &'a Value, nomination_key: &str) -> Option<&'a str> {
    let requested = metadata.get(nomination_key)?;
    let actor = requested
        .get("assignee_id")?
        .as_str()
        .filter(|id| !id.trim().is_empty())?;
    let date = |at: &str| chrono::DateTime::parse_from_rfc3339(at).ok();
    let at = |record: &'a Value| record.get("at").and_then(Value::as_str);
    let Some(nominated) = at(requested).and_then(date) else {
        return Some(actor);
    };
    let after = |ended: &str| date(ended).is_some_and(|ended| nominated < ended);
    if metadata.get(KEY).and_then(at).is_some_and(after) {
        return None;
    }
    let asked = crate::human_only::asks_a_person(metadata) == Some(actor.trim());
    let used = !asked
        && CLAIM_ENDED_RECORDS
            .iter()
            .filter_map(|key| metadata.get(*key))
            .filter(|record| record.get(RETURNED_TO).and_then(Value::as_str) != Some(actor))
            .filter_map(claim_ended_at)
            .any(after);
    (!used).then_some(actor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The step's own run first, then the one its release kept; blank,
    /// absent and malformed name nobody. Writing the answer back into a
    /// fresh release record, which names no run on the step, changes
    /// nothing — however many times the step is handed back.
    #[test]
    fn a_release_never_changes_the_last_run() {
        for (metadata, last) in [
            (json!({"agent_run": "a"}), Some("a")),
            (
                json!({"agent_run": "b", "released": {"from_run": "a"}}),
                Some("b"),
            ),
            (
                json!({"agent_run": null, "released": {"from_run": "a"}}),
                Some("a"),
            ),
            (
                json!({"agent_run": " ", "released": {"from_run": " a "}}),
                Some("a"),
            ),
            (json!({"released": {"from_run": null}}), None),
            (json!({"released": {"from_run": " "}}), None),
            (json!({"released": "freed"}), None),
            (json!({"agent_run": 7, "released": {"why": "w"}}), None),
            (json!({}), None),
            (Value::Null, None),
        ] {
            assert_eq!(last_run(&metadata), last, "{metadata}");
            let mut step = metadata.clone();
            for _ in 0..2 {
                let kept = last_run(&step).map(str::to_string);
                step = json!({"agent_run": null, KEY: {"why": "again", FROM_RUN: kept}});
                assert_eq!(last_run(&step), last, "released over {metadata}");
            }
        }
    }

    /// The jobs API's spelling of the nomination record, as a caller
    /// hands it in.
    const NOMINATION: &str = "nomination_requested";

    /// The one reading the release and the claims read share (review
    /// f0961f0e F1): an OPEN run of the kind, naming the packet and the
    /// step, other than the run that ended. Each leg refuses alone.
    #[test]
    fn a_newer_run_replaces_the_ended_one_only_on_its_own_step() {
        let run = |id: &str, kind: &str, status: &str, step: &str| {
            json!({ "id": id, "kind": kind, "status": status,
                    "metadata": { "packet": "p-1", "step": step } })
        };
        let newer = run("r-new", "agent-run", "open", "build");
        assert!(replaces_run(
            &newer,
            "agent-run",
            "r-old",
            "p-1",
            Some("build")
        ));
        assert!(
            replaces_run(&newer, "agent-run", "r-old", "p-1", None),
            "no slug: any step of the packet"
        );
        assert!(
            !replaces_run(&newer, "agent-run", "r-old", "p-2", Some("build")),
            "another packet"
        );
        assert!(
            !replaces_run(&newer, "agent-run", "r-old", "p-1", Some("review")),
            "another step"
        );
        assert!(
            !replaces_run(&newer, "agent-run", "r-new", "p-1", Some("build")),
            "the ended run itself"
        );
        assert!(
            !replaces_run(
                &run("r-new", "agent-run", "closed", "build"),
                "agent-run",
                "r-old",
                "p-1",
                Some("build")
            ),
            "closed"
        );
        assert!(
            !replaces_run(
                &run("r-new", "gate-run", "open", "build"),
                "agent-run",
                "r-old",
                "p-1",
                Some("build")
            ),
            "another kind"
        );
    }

    #[test]
    fn the_holder_a_step_was_released_from_is_read_off_its_metadata() {
        let md = json!({
            "authority_role": "platform-admin",
            KEY: { "why": "handing it to the other agent", "by": "agent-claude",
                   "at": "2026-10-20T09:40:00Z", "from_run": null,
                   FROM: "agent-claude-b" },
        });
        assert_eq!(released_from(&md), Some("agent-claude-b"));
        // `by` is the verb's caller, never the holder: a release that
        // predates `from` names nobody to leave out.
        let legacy = json!({ KEY: { "why": "w", "by": "agent-claude" } });
        assert_eq!(released_from(&legacy), None);
        assert_eq!(released_from(&json!({})), None);
        assert_eq!(released_from(&json!({ KEY: { FROM: "  " } })), None);
        assert_eq!(released_from(&json!({ KEY: { FROM: null } })), None);
    }

    /// A claim takes the marker off and keeps the rest of the release;
    /// metadata it cannot read as a release is left as it is.
    #[test]
    fn a_claim_leaves_the_release_without_its_pass_over() {
        let marked = json!({ "note": 1, KEY: { "why": "w", "at": "t", PULL_REFUSED: true } });
        assert_eq!(
            without_pull_refusal(&marked),
            json!({ "note": 1, KEY: { "why": "w", "at": "t" } })
        );
        for kept in [json!({}), json!({ KEY: "a string" }), json!(null)] {
            assert_eq!(without_pull_refusal(&kept), kept);
        }
    }

    #[test]
    fn a_pull_refused_step_is_passed_over_for_its_window_and_no_longer() {
        let now: chrono::DateTime<chrono::Utc> = "2026-12-04T12:00:00Z".parse().unwrap();
        let released = |at: &str, refused: Value| {
            json!({ KEY: { "why": "w", "by": "agent-x", "at": at, FROM: "agent-x",
                           PULL_REFUSED: refused } })
        };
        let fresh = released("2026-12-04T11:50:00Z", json!(true));
        assert_eq!(
            passed_over_until(None, &fresh, now),
            Some("2026-12-04T17:50:00Z".parse().unwrap())
        );
        // A nomination re-admits it; a blank holder is nobody's.
        assert_eq!(passed_over_until(Some("agent-x"), &fresh, now), None);
        assert!(passed_over_until(Some(" "), &fresh, now).is_some());
        // The window's end is exclusive, and a release older than it is
        // offered again.
        let ended = released("2026-12-04T06:00:00Z", json!(true));
        assert_eq!(passed_over_until(None, &ended, now), None);
        let last_second = released("2026-12-04T06:00:01Z", json!(true));
        assert!(passed_over_until(None, &last_second, now).is_some());
        // Any other release, or one this record cannot date, narrows nothing.
        for metadata in [
            json!({}),
            released("2026-12-04T11:50:00Z", json!(false)),
            released("2026-12-04T11:50:00Z", json!("true")),
            json!({ KEY: { "why": "w", "at": "2026-12-04T11:50:00Z" } }),
            released("yesterday", json!(true)),
            released("2026-12-04T12:00:01Z", json!(true)),
        ] {
            assert_eq!(passed_over_until(None, &metadata, now), None, "{metadata}");
        }
    }

    /// A nomination stands until a LATER hand release retires it; one
    /// naming nobody is no intent, and one that cannot be ordered
    /// against its release stands.
    #[test]
    fn a_nomination_stands_until_a_later_release_retires_it() {
        let nominated = |at: Value, released: Option<&str>| {
            let mut md = json!({ NOMINATION: { "assignee_id": "agent-codex", "at": at } });
            if let Some(r) = released {
                md[KEY] = json!({ "at": r, FROM: "agent-codex" });
            }
            md
        };
        let at = json!("2026-12-03T04:32:00Z");
        assert_eq!(
            standing_nomination(&nominated(at.clone(), None), NOMINATION),
            Some("agent-codex")
        );
        // The release came first: the nomination is the newer word.
        assert_eq!(
            standing_nomination(
                &nominated(at.clone(), Some("2026-12-02T19:54:33Z")),
                NOMINATION
            ),
            Some("agent-codex")
        );
        assert_eq!(
            standing_nomination(
                &nominated(at.clone(), Some("2026-12-03T04:32:00Z")),
                NOMINATION
            ),
            Some("agent-codex"),
            "a release at the same instant does not retire it"
        );
        assert_eq!(
            standing_nomination(&nominated(at, Some("2026-12-03T05:00:00Z")), NOMINATION),
            None,
            "a later release retires it"
        );
        assert_eq!(
            standing_nomination(
                &nominated(Value::Null, Some("2026-12-03T05:00:00Z")),
                NOMINATION
            ),
            Some("agent-codex"),
            "an undated nomination cannot be ordered, so it stands"
        );
        assert_eq!(
            standing_nomination(&json!({ NOMINATION: { "assignee_id": " " } }), NOMINATION),
            None
        );
        assert_eq!(
            standing_nomination(&json!({ NOMINATION: null }), NOMINATION),
            None
        );
        assert_eq!(standing_nomination(&json!({}), NOMINATION), None);
        // The record is read under the key the caller names, and only
        // there: the same record under another key is no nomination.
        assert_eq!(
            standing_nomination(&nominated(json!("2026-12-03T04:32:00Z"), None), "other"),
            None
        );
    }
    /// Each writer's record in the shape it writes, and whether it uses
    /// the nomination before it (backlogs 36ff8331, 6b33e3d6): only one
    /// that names the claim it released does.
    #[test]
    fn a_record_uses_a_nomination_only_when_it_names_the_claim_it_ended() {
        let at = "2026-12-14T09:00:00+00:00";
        for (key, record, used) in [
            (
                RELEASED_ON_RUN_CLOSE,
                json!({"from_run": "r", "at": at}),
                true,
            ),
            (RECLAIMED, json!({"from_run": "r", "at": at}), true),
            (RETURNED_REFUSED, json!({"from_run": "r", "at": at}), true),
            (
                RELEASED_UNRUN,
                json!({"from_assignee": "agent-codex", "from_run": "r", "at": at}),
                true,
            ),
            (
                RELEASED_UNRUN,
                json!({"from_assignee": "agent-codex", "from_run": null, "at": at}),
                true,
            ),
            (RELEASED_UNRUN, json!({"at": at}), false),
            (
                RELEASED_UNRUN,
                json!({"from_assignee": "agent-codex"}),
                false,
            ),
            (
                "returned_for_red",
                json!({"released": "agent-codex", "at": at}),
                true,
            ),
            (
                "returned_for_red",
                json!({"released": null, "at": at}),
                false,
            ),
            (
                "returned_for_red",
                json!({"released": null, "at": at, CLAIM_ENDED_AT: at}),
                true,
            ),
            (
                "returned_for_changes",
                json!({"released": "agent-codex", "at": at}),
                true,
            ),
            (
                "returned_for_changes",
                json!({"released": null, "at": at}),
                false,
            ),
            (
                EXECUTOR_REFUSED,
                json!({"status_was": "active", "from_run": null, "at": at}),
                true,
            ),
            // A hold nobody claimed; its run edge is an older run's.
            (
                EXECUTOR_REFUSED,
                json!({"status_was": "ready", "from_run": "r", "at": at}),
                false,
            ),
            // Not a release of the step's claim at all.
            ("lapsed", json!({"from_run": "r", "at": at}), false),
        ] {
            let on = |nominated: &str| {
                json!({ NOMINATION: {"assignee_id": "agent-codex", "at": nominated},
                        key: record })
            };
            let before = on("2026-12-13T09:00:00Z");
            assert_eq!(
                standing_nomination(&before, NOMINATION).is_none(),
                used,
                "{before}"
            );
            // The same instant is the return's own nomination beside its
            // note; a later one is a fresh intent. Both stand.
            for since in [at, "2026-12-14T09:00:01Z"] {
                let fresh = on(since);
                assert_eq!(
                    standing_nomination(&fresh, NOMINATION),
                    Some("agent-codex"),
                    "{fresh}"
                );
            }
        }
    }

    /// The two nominations the end of a claim does not use: the one the
    /// release handed the step back to (74515a2c), and an ask of a person
    /// an agent's run did not answer (c8dd1293). A claim that ended some
    /// other way since, and a hand release, still end them.
    #[test]
    fn a_nomination_honoured_or_asked_of_a_person_outlives_an_ended_claim() {
        let asked = "2026-12-13T21:20:12Z";
        let closed =
            |to: Value| json!({"from_run": "r", "at": "2026-12-14T15:03:09Z", RETURNED_TO: to});
        let on = |who: &str, ask: Value, record: Value| {
            json!({ NOMINATION: {"assignee_id": who, "at": asked},
                    "human_presentation": ask, RELEASED_ON_RUN_CLOSE: record })
        };
        let kept = on("agent-codex", Value::Null, closed(json!("agent-codex")));
        assert_eq!(standing_nomination(&kept, NOMINATION), Some("agent-codex"));
        let mut then_unrun = kept.clone();
        then_unrun[RELEASED_UNRUN] =
            json!({"from_assignee": "agent-codex", "at": "2026-12-14T23:00:00Z"});
        assert_eq!(standing_nomination(&then_unrun, NOMINATION), None);
        let elsewhere = on("agent-codex", Value::Null, closed(json!("agent-claude")));
        assert_eq!(standing_nomination(&elsewhere, NOMINATION), None);

        let ask = json!({"action": "Open the step", "ask": "Generate the key pair"});
        let person = on("emp-owner", ask.clone(), closed(Value::Null));
        assert_eq!(standing_nomination(&person, NOMINATION), Some("emp-owner"));
        // No ask: a routing. An ask naming an agent: the agent's own.
        let routed = on("emp-owner", Value::Null, closed(Value::Null));
        assert_eq!(standing_nomination(&routed, NOMINATION), None);
        let agent = on("agent-codex", ask, closed(Value::Null));
        assert_eq!(standing_nomination(&agent, NOMINATION), None);
        let mut released = person.clone();
        released[KEY] = json!({"at": "2026-12-14T16:00:00Z"});
        assert_eq!(standing_nomination(&released, NOMINATION), None);
    }
}
